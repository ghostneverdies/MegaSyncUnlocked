using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;

namespace MegaSyncUnlocked.Core;

public sealed class SyncEngine : IDisposable
{
    private readonly StateStore _db;
    private readonly MegaStore _mega;
    private readonly AppSettings _settings;
    private readonly VersionService _versions;
    private readonly ConcurrentDictionary<string, DateTime> _lastEvent = new();
    private readonly ConcurrentDictionary<string, Timer> _debounceTimers = new();
    private readonly List<FileSystemWatcher> _watchers = new();
    private readonly SemaphoreSlim _uploadSem;
    private readonly CancellationTokenSource _cts = new();
    private readonly object _statusLock = new();
    private bool _paused;
    private string? _lastError;
    private DateTime? _lastSyncUtc;
    private bool _syncing;

    public event Action? StatusChanged;

    public SyncEngine(StateStore db, MegaStore mega, AppSettings settings)
    {
        _db = db; _mega = mega; _settings = settings;
        _versions = new VersionService(db, mega, settings);
        _uploadSem = new SemaphoreSlim(Math.Max(1, settings.MaxConcurrentUploads));
        _paused = settings.Paused;
    }

    public StatusDto GetStatus()
    {
        lock (_statusLock)
        {
            var folders = _db.GetFolders();
            foreach (var folder in folders)
            {
                try
                {
                    var counts = _db.FolderCounts(folder.Id);
                    folder.FileCount = counts.files;
                    folder.VersionCount = counts.versions;
                }
                catch { }
            }
            int pending = 0;
            try { pending = _db.ListAllFiles().Count(f => f.PendingSnapshot || f.State == FileState.Pending || f.State == FileState.Error); } catch { }
            return new StatusDto
            {
                Status = _paused ? SyncStatus.Paused : (_lastError != null ? SyncStatus.Error : (_syncing ? SyncStatus.Syncing : SyncStatus.Idle)),
                StatusText = _paused ? "Paused" : (_lastError != null ? $"Error: {_lastError}" : (_syncing ? "Syncing..." : "Up to date")),
                AccountEmail = _mega.Email,
                SignedIn = _mega.IsLoggedIn,
                PendingCount = pending,
                LastSyncUtc = _lastSyncUtc?.ToString("o"),
                LastError = _lastError,
                Folders = folders.ToArray(),
                Settings = _settings,
                Recent = _db.RecentActivity(60).ToArray()
            };
        }
    }

    public void Start()
    {
        Logger.Info("SyncEngine starting");
        foreach (var folder in _db.GetFolders().Where(f => f.Enabled)) AttachWatcher(folder);
        _ = Task.Run(LoopAsync);
    }

    public void Pause(bool paused)
    {
        _paused = paused;
        _settings.Paused = paused;
        _db.SaveSettings(_settings);
        _db.AddActivity("info", paused ? "Sync paused" : "Sync resumed");
        Logger.Info(paused ? "Paused" : "Resumed");
        StatusChanged?.Invoke();
    }

    public void AddFolder(string localPath)
    {
        var full = Path.GetFullPath(localPath);
        var root = Path.GetPathRoot(full);
        if (root != null && string.Equals(root.TrimEnd('\\'), full.TrimEnd('\\'), StringComparison.OrdinalIgnoreCase) && Quota.Total > 0)
        {
            var d = new DriveInfo(root);
            long used = d.TotalSize - d.TotalFreeSpace, free = Quota.Total - Quota.Used;
            if (used > free)
                throw new InvalidOperationException($"Your MEGA account does not have enough space for this disk ({used / 1073741824.0:0.#} GB used, {Math.Max(0, free) / 1073741824.0:0.#} GB free). Upgrade your plan, back up only specific folders, or delete some data from the disk.");
        }
        var folder = _db.AddFolder(full, _settings.RemoteRoot);
        AttachWatcher(folder);
        _db.AddActivity("info", "Added folder", full);
        Logger.Info($"Added backed up folder '{full}'");
        StatusChanged?.Invoke();
        _ = Task.Run(() => InitialScan(folder));
    }

    public void RemoveFolder(long id)
    {
        var f = _db.GetFolders().FirstOrDefault(x => x.Id == id);
        _db.RemoveFolder(id);
        if (f != null)
        {
            _db.AddActivity("info", "Removed folder from backup", f.LocalPath);
            foreach (var w in _watchers.ToList().Where(w => string.Equals(w.Path.TrimEnd('\\'), f.LocalPath.TrimEnd('\\'), StringComparison.OrdinalIgnoreCase)))
            {
                try { w.EnableRaisingEvents = false; w.Dispose(); } catch { }
                _watchers.Remove(w);
            }
        }
        StatusChanged?.Invoke();
    }

    public async Task ScanNowAsync()
    {
        Logger.Info("Manual scan requested");
        _db.AddActivity("info", "Manual scan started");
        lock (_statusLock) { _syncing = true; _lastError = null; }
        StatusChanged?.Invoke();
        try
        {
            foreach (var folder in _db.GetFolders().Where(f => f.Enabled).ToList())
            {
                await Task.Run(() => InitialScan(folder));
            }
            await ProcessPendingDueAsync(force: true);
            lock (_statusLock) { _lastSyncUtc = DateTime.UtcNow; _lastError = null; }
            _db.AddActivity("info", "Manual scan completed");
        }
        catch (Exception ex)
        {
            Logger.Error("Manual scan failed", ex);
            lock (_statusLock) _lastError = ex.Message;
            _db.AddActivity("error", "Manual scan failed: " + ex.Message);
        }
        finally
        {
            lock (_statusLock) { _syncing = false; }
            StatusChanged?.Invoke();
        }
    }

    public async Task ScanFolderAsync(long folderId)
    {
        var folder = _db.GetFolders().FirstOrDefault(f => f.Id == folderId)
            ?? throw new InvalidOperationException("Folder not found.");
        Logger.Info($"Folder scan requested '{folder.LocalPath}'");
        _db.AddActivity("info", "Folder scan started", folder.LocalPath);
        lock (_statusLock) { _syncing = true; _lastError = null; }
        StatusChanged?.Invoke();
        try
        {
            await Task.Run(() => InitialScan(folder));
            await ProcessPendingDueAsync(force: true);
            lock (_statusLock) { _lastSyncUtc = DateTime.UtcNow; _lastError = null; }
            _db.AddActivity("info", "Folder scan completed", folder.LocalPath);
        }
        catch (Exception ex)
        {
            Logger.Error("Folder scan failed", ex);
            lock (_statusLock) _lastError = ex.Message;
            _db.AddActivity("error", "Folder scan failed: " + ex.Message, folder.LocalPath);
        }
        finally
        {
            lock (_statusLock) _syncing = false;
            StatusChanged?.Invoke();
        }
    }

    private void AttachWatcher(WatchedFolder folder)
    {
        try
        {
            if (!Directory.Exists(folder.LocalPath)) Directory.CreateDirectory(folder.LocalPath);
            var fsw = new FileSystemWatcher(folder.LocalPath) { IncludeSubdirectories = true, NotifyFilter = NotifyFilters.FileName | NotifyFilters.LastWrite | NotifyFilters.Size | NotifyFilters.CreationTime };
            FileSystemEventHandler handler = (_, e) => OnFsEvent(folder, e.FullPath, e.ChangeType.ToString());
            RenamedEventHandler ren = (_, e) => { OnFsEvent(folder, e.FullPath, "Renamed"); if (!string.IsNullOrEmpty(e.OldFullPath)) OnFsDelete(folder, e.OldFullPath); };
            fsw.Changed += handler; fsw.Created += handler; fsw.Renamed += ren; fsw.Deleted += (_, e) => OnFsDelete(folder, e.FullPath);
            fsw.EnableRaisingEvents = true;
            _watchers.Add(fsw);
            Logger.Debug($"Watcher attached '{folder.LocalPath}'");
        }
        catch (Exception ex)
        {
            Logger.Error($"Watcher attach failed for '{folder.LocalPath}'", ex);
            lock (_statusLock) _lastError = ex.Message;
        }
    }

    private void OnFsDelete(WatchedFolder folder, string fullPath)
    {
        if (_paused) return;
        if (!TryGetRel(folder, fullPath, out var rel)) return;
        if (IsExcluded(rel)) return;
        try
        {
            var rec = _db.GetFile(folder.Id, rel);
            if (rec != null)
            {
                _db.MarkDeleted(rec.Id);
                _db.AddActivity("info", "Local delete detected (kept in MEGA)", rel);
                Logger.Info($"Local delete marked (no remote delete): {rel}");
            }
        }
        catch (Exception ex) { Logger.Error($"OnFsDelete error '{rel}'", ex); }
    }

    private void OnFsEvent(WatchedFolder folder, string fullPath, string kind)
    {
        if (_paused) return;
        if (!TryGetRel(folder, fullPath, out var rel)) return;
        if (IsExcluded(rel)) return;
        var key = folder.Id + "|" + rel.ToLowerInvariant();
        _lastEvent[key] = DateTime.UtcNow;
        var timer = _debounceTimers.AddOrUpdate(key,
            _ => new Timer(_ => DebounceFire(folder, fullPath, rel, key), null, TimeSpan.FromSeconds(_settings.DebounceSeconds), Timeout.InfiniteTimeSpan),
            (_, existing) => { try { existing.Change(TimeSpan.FromSeconds(_settings.DebounceSeconds), Timeout.InfiniteTimeSpan); } catch { } return existing; });
        Logger.Debug($"FS event {kind} '{rel}' (debounced)");
    }

    private void DebounceFire(WatchedFolder folder, string fullPath, string rel, string key)
    {
        _ = Task.Run(async () =>
        {
            try
            {
                await _uploadSem.WaitAsync(_cts.Token);
                try { await ProcessFileAsync(folder, fullPath, rel, "change", false); }
                finally { _uploadSem.Release(); }
            }
            catch (Exception ex) { Logger.Error($"DebounceFire failed '{rel}'", ex); lock (_statusLock) _lastError = ex.Message; StatusChanged?.Invoke(); }
        });
    }

    private bool TryGetRel(WatchedFolder folder, string fullPath, out string rel)
    {
        rel = "";
        try
        {
            var full = Path.GetFullPath(fullPath);
            var root = Path.GetFullPath(folder.LocalPath).TrimEnd(Path.DirectorySeparatorChar) + Path.DirectorySeparatorChar;
            if (!full.StartsWith(root, StringComparison.OrdinalIgnoreCase)) return false;
            rel = full.Substring(root.Length).Replace('/', Path.DirectorySeparatorChar);
            return !string.IsNullOrWhiteSpace(rel);
        }
        catch { return false; }
    }

    private bool IsExcluded(string relPath)
    {
        var parts = relPath.Split(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar);
        foreach (var p in parts)
        {
            foreach (var ex in _settings.ExcludeFolders)
            {
                if (string.Equals(p, ex, StringComparison.OrdinalIgnoreCase)) return true;
            }
        }
        var name = Path.GetFileName(relPath);
        foreach (var pat in _settings.ExcludePatterns)
        {
            if (WildcardMatch(name, pat)) return true;
        }
        if (!_settings.BackupExeDll)
        {
            var ext = Path.GetExtension(name).ToLowerInvariant();
            if (ext == ".exe" || ext == ".dll") return true;
        }
        if (name.StartsWith("~$")) return true;
        return false;
    }

    private static bool WildcardMatch(string input, string pattern)
    {
        try
        {
            var regex = "^" + System.Text.RegularExpressions.Regex.Escape(pattern).Replace("\\*", ".*").Replace("\\?", ".") + "$";
            return System.Text.RegularExpressions.Regex.IsMatch(input, regex, System.Text.RegularExpressions.RegexOptions.IgnoreCase);
        }
        catch { return false; }
    }

    private async Task ProcessFileAsync(WatchedFolder folder, string fullPath, string rel, string reason, bool force = false)
    {
        if (_paused && !force) return;
        if (!File.Exists(fullPath)) return;
        if (IsExcluded(rel)) return;
        if (!WaitForStableFile(fullPath)) { Logger.Debug($"File not stable yet: {rel}"); return; }

        var fi = new FileInfo(fullPath);
        string hash;
        try { hash = HashUtil.Sha256File(fullPath); }
        catch (Exception ex) { Logger.Warn($"Hash failed '{rel}': {ex.Message}"); return; }

        var rec = _db.GetFile(folder.Id, rel) ?? new FileRecord { FolderId = folder.Id, RelPath = rel, State = FileState.New };
        var now = DateTime.UtcNow;
        var changed = !string.Equals(rec.LastSnapshotHash, hash, StringComparison.OrdinalIgnoreCase);
        if (!changed)
        {
            rec.LastHash = hash;
            rec.LastWriteUtcTicks = fi.LastWriteTimeUtc.Ticks;
            rec.Size = fi.Length;
            rec.State = FileState.Synced;
            rec.DeletedLocalUtc = null;
            rec.PendingSnapshot = false;
            _db.UpsertFile(rec);
            return;
        }

        bool cooldownActive = rec.NextSnapshotAllowedUtc.HasValue && rec.NextSnapshotAllowedUtc.Value > now && rec.LastSnapshotHash != null;
        if (cooldownActive && reason != "manual" && reason != "initial")
        {
            rec.PendingSnapshot = true;
            rec.LastHash = hash;
            rec.LastWriteUtcTicks = fi.LastWriteTimeUtc.Ticks;
            rec.Size = fi.Length;
            rec.State = FileState.Pending;
            _db.UpsertFile(rec);
            _db.AddActivity("info", "Change detected; waiting for snapshot cooldown", rel);
            Logger.Info($"Pending (cooldown) '{rel}' next={rec.NextSnapshotAllowedUtc:o}");
            StatusChanged?.Invoke();
            return;
        }

        await DoSnapshotAsync(folder, rec, fullPath, reason == "initial" ? "initial" : (reason == "manual" ? "manual" : "change"));
    }

    private async Task DoSnapshotAsync(WatchedFolder folder, FileRecord rec, string fullPath, string reason)
    {
        lock (_statusLock) { _syncing = true; _lastError = null; }
        StatusChanged?.Invoke();
        try
        {
            if (!_mega.IsLoggedIn)
            {
                var auth = _db.LoadAuth();
                if (!string.IsNullOrWhiteSpace(auth.session))
                {
                    Logger.Debug("Auto-login using stored session");
                    _mega.LoginWithSession(auth.session!, auth.email);
                }
                else if (!string.IsNullOrWhiteSpace(auth.email) && !string.IsNullOrWhiteSpace(auth.password))
                {
                    Logger.Debug("Auto-login using stored email/password");
                    var session = _mega.LoginAndGetSession(auth.email!, auth.password!);
                    _db.SaveAuth(auth.email, auth.password, session);
                }
                else
                {
                    throw new InvalidOperationException("MEGA not signed in.");
                }
            }

            await Task.Run(() => _versions.CreateSnapshot(folder, rec, fullPath, reason));
            lock (_statusLock) { _lastSyncUtc = DateTime.UtcNow; _lastError = null; }
        }
        catch (Exception ex)
        {
            Logger.Error($"Snapshot failed '{rec.RelPath}'", ex);
            rec.State = FileState.Error;
            rec.PendingSnapshot = true;
            _db.UpsertFile(rec);
            _db.AddActivity("error", "Snapshot failed: " + ex.Message, rec.RelPath);
            lock (_statusLock) _lastError = ex.Message;
        }
        finally
        {
            lock (_statusLock) _syncing = false;
            StatusChanged?.Invoke();
        }
    }

    private bool WaitForStableFile(string fullPath)
    {
        try
        {
            const int checks = 3;
            long lastLen = -1;
            DateTime lastWrite = DateTime.MinValue;
            for (int i = 0; i < checks; i++)
            {
                if (!File.Exists(fullPath)) return false;
                var fi = new FileInfo(fullPath);
                if (fi.Length == lastLen && fi.LastWriteTimeUtc == lastWrite)
                {
                    try { using var fs = new FileStream(fullPath, FileMode.Open, FileAccess.Read, FileShare.Read); }
                    catch { Thread.Sleep(1000); continue; }
                    if (i >= 1) return true;
                }
                lastLen = fi.Length; lastWrite = fi.LastWriteTimeUtc;
                Thread.Sleep(1500);
            }
            using (var fs = new FileStream(fullPath, FileMode.Open, FileAccess.Read, FileShare.Read)) { }
            return true;
        }
        catch { return false; }
    }

    private async Task LoopAsync()
    {
        foreach (var folder in _db.GetFolders().Where(f => f.Enabled))
        {
            try { await Task.Run(() => InitialScan(folder)); } catch (Exception ex) { Logger.Error("Initial scan failed", ex); }
        }

        while (!_cts.IsCancellationRequested)
        {
            try
            {
                await Task.Delay(15000, _cts.Token);
                if (_paused) continue;
                try { _mega.RefreshQuota(); _versions.PurgeExpired(); } catch (Exception ex) { Logger.Warn("Quota/recycle maintenance: " + ex.Message); }
                await ProcessPendingDueAsync(force: false);
                foreach (var file in _db.ListAllFiles().Where(f => f.State != FileState.Ignored).Take(20))
                {
                    try { _versions.Prune(file); } catch (Exception ex) { Logger.Warn($"Prune error {file.RelPath}: {ex.Message}"); }
                }
            }
            catch (TaskCanceledException) { break; }
            catch (Exception ex) { Logger.Error("Loop error", ex); lock (_statusLock) _lastError = ex.Message; StatusChanged?.Invoke(); }
        }
    }

    private async Task ProcessPendingDueAsync(bool force)
    {
        var due = _db.ListPendingDueFiles(DateTime.UtcNow);
        foreach (var file in due)
        {
            if (_paused && !force) return;
            var folder = _db.GetFolders().FirstOrDefault(f => f.Id == file.FolderId);
            if (folder == null || !folder.Enabled) continue;
            var full = Path.Combine(folder.LocalPath, file.RelPath);
            if (!File.Exists(full)) { _db.MarkDeleted(file.Id); continue; }
            await _uploadSem.WaitAsync(_cts.Token);
            try { await DoSnapshotAsync(folder, file, full, "change"); }
            finally { _uploadSem.Release(); }
        }
    }

    public void InitialScan(WatchedFolder folder)
    {
        if (!Directory.Exists(folder.LocalPath)) return;
        Logger.Info($"Initial scan '{folder.LocalPath}'");
        _db.AddActivity("info", "Scanning folder", folder.LocalPath);
        try
        {
            foreach (var path in Directory.EnumerateFiles(folder.LocalPath, "*", SearchOption.AllDirectories))
            {
                if (_cts.IsCancellationRequested) break;
                if (!TryGetRel(folder, path, out var rel)) continue;
                if (IsExcluded(rel)) continue;
                try
                {
                    var fi = new FileInfo(path);
                    var rec = _db.GetFile(folder.Id, rel);
                    if (rec == null)
                    {
                        rec = new FileRecord { FolderId = folder.Id, RelPath = rel, State = FileState.New, Size = fi.Length, LastWriteUtcTicks = fi.LastWriteTimeUtc.Ticks, PendingSnapshot = true };
                        _db.UpsertFile(rec);
                    }
                    if (rec.LastSnapshotHash == null || rec.PendingSnapshot || rec.State == FileState.DeletedLocal)
                    {
                        _ = Task.Run(async () => { await _uploadSem.WaitAsync(_cts.Token); try { await ProcessFileAsync(folder, path, rel, rec.LastSnapshotHash == null ? "initial" : "change", false); } finally { _uploadSem.Release(); } });
                    }
                    else if (fi.LastWriteTimeUtc.Ticks != rec.LastWriteUtcTicks || fi.Length != rec.Size)
                    {
                        _ = Task.Run(async () => { await _uploadSem.WaitAsync(_cts.Token); try { await ProcessFileAsync(folder, path, rel, "change", false); } finally { _uploadSem.Release(); } });
                    }
                }
                catch (Exception ex) { Logger.Warn($"Scan file error '{rel}': {ex.Message}"); }
            }

            foreach (var rec in _db.ListFiles(folder.Id, 100000))
            {
                var full = Path.Combine(folder.LocalPath, rec.RelPath);
                if (!File.Exists(full) && rec.State != FileState.DeletedLocal)
                {
                    _db.MarkDeleted(rec.Id);
                    _db.AddActivity("info", "Local file missing (kept in MEGA)", rec.RelPath);
                    Logger.Info($"Marked missing as deleted-local (kept): {rec.RelPath}");
                }
            }
        }
        catch (Exception ex) { Logger.Error("Scan failed", ex); }
    }

    public async Task SnapshotNowAsync(long fileId)
    {
        var file = _db.GetFileById(fileId) ?? throw new InvalidOperationException("File not found");
        var folder = _db.GetFolders().FirstOrDefault(f => f.Id == file.FolderId) ?? throw new InvalidOperationException("Folder not found");
        var full = Path.Combine(folder.LocalPath, file.RelPath);
        await _uploadSem.WaitAsync(_cts.Token);
        try { await ProcessFileAsync(folder, full, file.RelPath, "manual", true); }
        finally { _uploadSem.Release(); }
    }

    public void Dispose()
    {
        try { _cts.Cancel(); } catch { }
        foreach (var w in _watchers) { try { w.Dispose(); } catch { } }
        foreach (var t in _debounceTimers.Values) { try { t.Dispose(); } catch { } }
        _uploadSem.Dispose();
        _cts.Dispose();
    }
}
