using System.IO;

namespace MegaSyncUnlocked.Core;

public sealed class FileChangedDuringUploadException : IOException
{
    public FileChangedDuringUploadException(string rel) : base($"'{rel}' changed while it was being uploaded.") { }
}

public sealed class VersionService
{
    private readonly StateStore _db;
    private readonly MegaStore _mega;
    private readonly AppSettings _settings;

    public VersionService(StateStore db, MegaStore mega, AppSettings settings)
    {
        _db = db; _mega = mega; _settings = settings;
    }

    public static string SanitizeName(string name)
    {
        var invalid = Path.GetInvalidFileNameChars();
        var cleaned = new string(name.Select(ch => invalid.Contains(ch) ? '_' : ch).ToArray());
        return string.IsNullOrWhiteSpace(cleaned) ? "file" : cleaned;
    }

    public static string RemoteCurrentDir(string remoteRoot, string relPath)
    {
        var dir = Path.GetDirectoryName(relPath)?.Replace('\\', '/') ?? "";
        return string.IsNullOrEmpty(dir) ? $"{remoteRoot.TrimEnd('/')}/Current" : $"{remoteRoot.TrimEnd('/')}/Current/{dir}";
    }

    public static string RemoteHistoryDir(string remoteRoot, string relPath)
    {
        var rel = relPath.Replace('\\', '/');
        return $"{remoteRoot.TrimEnd('/')}/History/{rel}";
    }

    public static string MakeVersionName(DateTime utc, string hash, string originalName)
    {
        var safe = SanitizeName(originalName);
        return $"{utc:yyyy-MM-ddTHH-mm-ssZ}__{HashUtil.ShortHash(hash)}__{safe}";
    }

    public VersionRecord CreateSnapshot(WatchedFolder folder, FileRecord file, string localFullPath, string reason, string? knownHash = null, long knownLen = 0, DateTime knownWriteUtc = default)
    {
        Logger.Debug($"CreateSnapshot start rel='{file.RelPath}' reason={reason}");
        if (!_mega.IsLoggedIn) throw new InvalidOperationException("Not signed in to MEGA.");

        var before = new FileInfo(localFullPath);
        var lenBefore = before.Length;
        var writeBefore = before.LastWriteTimeUtc;
        // Reuse the hash the caller already computed if the file is provably unchanged since then.
        var hash = (knownHash != null && knownLen == lenBefore && knownWriteUtc == writeBefore) ? knownHash : HashUtil.Sha256File(localFullPath);
        var now = DateTime.UtcNow;

        bool isDaily = reason == "daily";
        if (!isDaily && file.Id != 0)
        {
            var versions = _db.ListVersions(file.Id, 200);
            if (!versions.Any(v => v.CreatedUtc.Date == now.Date)) isDaily = true;
        }
        else if (!isDaily) isDaily = true;

        var historyDir = RemoteHistoryDir(folder.RemoteRoot, file.RelPath);
        var versionName = MakeVersionName(now, hash, Path.GetFileName(file.RelPath));
        Logger.Debug($"Uploading history version to '{historyDir}' as '{versionName}'");
        var historyNode = _mega.UploadFile(localFullPath, historyDir, versionName, replaceExisting: false);

        // If the file was written to while it uploaded, what is in MEGA may not match the hash we
        // computed. Throw the upload away and let the caller retry once the file settles.
        var after = new FileInfo(localFullPath);
        if (!after.Exists || after.Length != lenBefore || after.LastWriteTimeUtc != writeBefore)
        {
            try { _mega.DeleteNode(historyNode.Id, true); } catch (Exception ex) { Logger.Warn("Cleanup of changed upload failed: " + ex.Message); }
            throw new FileChangedDuringUploadException(file.RelPath);
        }

        string? currentNodeId = null;
        if (_settings.KeepCurrentCopy)
        {
            var currentDir = RemoteCurrentDir(folder.RemoteRoot, file.RelPath);
            var currentName = SanitizeName(Path.GetFileName(file.RelPath));
            Logger.Debug($"Uploading current copy to '{currentDir}' as '{currentName}'");
            currentNodeId = _mega.UploadFile(localFullPath, currentDir, currentName).Id;
        }

        var v = new VersionRecord
        {
            FileId = file.Id,
            CreatedUtc = now,
            Hash = hash,
            Size = lenBefore,
            RemoteNodeId = historyNode.Id,
            RemotePath = historyDir + "/" + versionName,
            Reason = reason,
            IsDailyCheckpoint = isDaily
        };

        file.LastHash = hash;
        file.LastSnapshotHash = hash;
        file.LastSnapshotUtc = now;
        file.NextSnapshotAllowedUtc = now.AddMinutes(_settings.SnapshotCooldownMinutes);
        file.PendingSnapshot = false;
        file.Size = lenBefore;
        file.LastWriteUtcTicks = writeBefore.Ticks;
        file.State = FileState.Synced;
        file.RemoteCurrentNodeId = currentNodeId ?? file.RemoteCurrentNodeId;
        file.DeletedLocalUtc = null;

        var saved = _db.RecordSnapshot(v, file);
        file.Id = saved.Id;
        v.FileId = saved.Id;
        _db.AddActivity("info", $"Snapshot saved ({reason})", file.RelPath);
        Logger.Info($"Snapshot OK '{file.RelPath}' hash={HashUtil.ShortHash(hash)} reason={reason}");
        return v;
    }

    public void RestoreVersion(long versionId, string destinationPath)
    {
        Logger.Debug($"RestoreVersion versionId={versionId} dest='{destinationPath}'");
        var v = _db.GetVersionById(versionId) ?? throw new InvalidOperationException("Version not found.");
        Directory.CreateDirectory(Path.GetDirectoryName(destinationPath)!);
        _mega.DownloadFile(v.RemoteNodeId, destinationPath);
        _db.AddActivity("info", "Restored version", destinationPath);
        Logger.Info($"Restored version {versionId} to '{destinationPath}'");
    }

    public int RewindFolderToDate(WatchedFolder folder, DateTime targetUtc, string restoreRoot, string? prefix = null)
    {
        Logger.Debug($"RewindFolderToDate folder='{folder.LocalPath}' targetUtc={targetUtc:o} restoreRoot='{restoreRoot}' prefix='{prefix}'");
        var files = _db.ListFiles(folder.Id, 100000);
        var scope = NormalizePrefix(prefix);
        if (scope.Length > 0)
            files = files.Where(f =>
            {
                var rel = f.RelPath.Replace('\\', '/');
                return rel.Equals(scope, StringComparison.OrdinalIgnoreCase)
                    || rel.StartsWith(scope + "/", StringComparison.OrdinalIgnoreCase);
            }).ToList();
        int restored = 0;
        foreach (var file in files)
        {
            var v = _db.GetLatestVersionOnOrBefore(file.Id, targetUtc);
            if (v == null) continue;
            var dest = Path.Combine(restoreRoot, file.RelPath.Replace('/', Path.DirectorySeparatorChar));
            Directory.CreateDirectory(Path.GetDirectoryName(dest)!);
            _mega.DownloadFile(v.RemoteNodeId, dest);
            restored++;
        }
        _db.AddActivity("info", $"Rewind restored {restored} file(s) to {targetUtc:u}", folder.LocalPath);
        Logger.Info($"Rewind completed restored={restored}");
        return restored;
    }

    public static string NormalizePrefix(string? prefix)
        => (prefix ?? "").Replace('\\', '/').Trim('/');

    private string LocalPathOf(FileRecord f) => Path.Combine((_db.GetFolders().FirstOrDefault(x => x.Id == f.FolderId) ?? throw new InvalidOperationException("The sync folder for this file was removed.")).LocalPath, f.RelPath);

    private bool SafeExists(FileRecord f) { try { return File.Exists(LocalPathOf(f)); } catch { return false; } }

    public void RestoreDeleted(long id)
    {
        var f = _db.GetFileById(id) ?? throw new InvalidOperationException("File not found.");
        var path = LocalPathOf(f);
        if (!File.Exists(path)) RestoreVersion(_db.ListVersions(id, 10000).OrderByDescending(v => v.CreatedUtc).First().Id, path);
        f.State = FileState.Synced; f.DeletedLocalUtc = null;
        _db.UpsertFile(f);
    }

    public void Purge(long id)
    {
        var f = _db.GetFileById(id);
        if (f == null || f.State != FileState.DeletedLocal || SafeExists(f)) return;
        if (!_mega.IsLoggedIn) throw new InvalidOperationException("Not signed in to MEGA.");
        foreach (var v in _db.ListVersions(id, 10000)) _mega.DeleteNode(v.RemoteNodeId, false);
        if (f.RemoteCurrentNodeId != null) _mega.DeleteNode(f.RemoteCurrentNodeId, false);
        _db.DeleteFile(id);
    }

    public void PurgeExpired()
    {
        if (_settings.RecycleDays <= 0 || !_mega.IsLoggedIn) return;
        var cutoff = DateTime.UtcNow.AddDays(-_settings.RecycleDays);
        var online = _db.GetFolders().Where(x => Directory.Exists(x.LocalPath)).Select(x => x.Id).ToHashSet();
        foreach (var f in _db.ListAllFiles().Where(f => f.State == FileState.DeletedLocal && online.Contains(f.FolderId) && f.DeletedLocalUtc?.ToUniversalTime() < cutoff))
            Purge(f.Id);
    }

    public void Prune(FileRecord file)
    {
        var settings = _settings;
        var versions = _db.ListVersions(file.Id, 10000).OrderByDescending(v => v.CreatedUtc).ToList();
        if (versions.Count == 0) return;
        var keep = new HashSet<long>();
        keep.Add(versions[0].Id);

        var cutoffDaily = DateTime.UtcNow.Date.AddDays(-settings.DailyRetentionDays);
        var dailyByDay = versions.Where(v => v.IsDailyCheckpoint).GroupBy(v => v.CreatedUtc.Date);
        foreach (var g in dailyByDay)
        {
            var best = g.OrderByDescending(v => v.CreatedUtc).First();
            if (best.CreatedUtc.Date >= cutoffDaily) keep.Add(best.Id);
        }

        var recentCutoff = DateTime.UtcNow.AddDays(-1);
        var recent = versions.Where(v => v.CreatedUtc >= recentCutoff).Take(settings.RecentVersionsPerDay);
        foreach (var v in recent) keep.Add(v.Id);

        foreach (var v in versions)
        {
            if (keep.Contains(v.Id)) continue;
            try
            {
                if (!string.IsNullOrWhiteSpace(v.RemoteNodeId))
                {
                    Logger.Debug($"Pruning version {v.Id} {v.RemotePath}");
                    _mega.DeleteNode(v.RemoteNodeId);
                }
            }
            catch (Exception ex)
            {
                Logger.Warn($"Prune delete failed for version {v.Id}: {ex.Message}");
                continue;
            }
            DeleteVersionRow(v.Id);
        }
    }

    private void DeleteVersionRow(long versionId)
    {
        _db.DeleteVersion(versionId);
    }
}