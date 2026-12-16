using System.Collections.Concurrent;
using System.IO;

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
    private readonly object _limitLock = new();
    private int _uploadLimit;
    private readonly ConcurrentDictionary<string, byte> _pendingQueued = new();
    private readonly CancellationTokenSource _cts = new();
    private readonly object _statusLock = new();
    private bool _paused;
    private string? _lastError;
    private DateTime? _lastSyncUtc;
    private int _busy;
    private int _queued;
    private int _raisePending;
    private readonly TransferTracker _transfers = new();
    private readonly ConcurrentDictionary<string, byte> _inFlight = new();
    private volatile bool _sessionExpired;
    private int _sessionHandling;
    private readonly object _watchLock = new();
    private readonly ConcurrentDictionary<long, int> _failCounts = new();
    private readonly ConcurrentDictionary<long, Timer> _rescanTimers = new();
    private readonly ConcurrentDictionary<long, DateTime> _massWarned = new();
    private DateTime _lastReconcile = DateTime.UtcNow;
    private static readonly TimeSpan ReconcileEvery = TimeSpan.FromMinutes(20);

    /// <summary>Raised once when the MEGA session is lost and the user has to sign in again.</summary>
    public event Action? SessionExpired;

    private void MarkSessionExpired()
    {
        var was = _sessionExpired;
        _sessionExpired = true;
        if (!was) { try { SessionExpired?.Invoke(); } catch (Exception ex) { Logger.Warn("SessionExpired handler failed: " + ex.Message); } }
    }

    /// <summary>Call after a successful interactive sign-in so a later expiry is announced again.</summary>
    public void NotifySignedIn()
    {
        _sessionExpired = false;
        _failCounts.Clear();
        RaiseStatus();
    }

    private sealed class StorageFullException : IOException
    {
        public StorageFullException() : base("MEGA storage is full. Free up space or upgrade your plan; uploads will retry automatically.") { }
    }

    private static TimeSpan Backoff(int failures)
        => TimeSpan.FromSeconds(Math.Min(1800, 30 * Math.Pow(2, Math.Clamp(failures, 1, 7) - 1)));

    private static bool SamePath(string a, string b)
        => string.Equals(a.TrimEnd('\\', '/'), b.TrimEnd('\\', '/'), StringComparison.OrdinalIgnoreCase);

    public void OnSessionLost(string? reason = null)
    {
        if (Interlocked.Exchange(ref _sessionHandling, 1) == 1) return;
        try
        {
            Logger.Warn("MEGA session lost" + (reason != null ? ": " + reason : ""));
            var auth = _db.LoadAuth();
            _mega.ResetClient();
            if (!string.IsNullOrWhiteSpace(auth.email) && !string.IsNullOrWhiteSpace(auth.password))
            {
                try
                {
                    var session = _mega.LoginAndGetSession(auth.email!, auth.password!);
                    _db.SaveAuth(auth.email, auth.password, session);
                    _db.AddActivity("info", "MEGA session expired; signed in again automatically");
                    _sessionExpired = false;
                    return;
                }
                catch (Exception ex) { Logger.Warn("Automatic re-login failed: " + ex.Message); _mega.ResetClient(); }
            }
            _db.SaveAuth(auth.email, null, null);
            MarkSessionExpired();
            _db.AddActivity("warn", "MEGA session ended (signed out on another device?). Sign in again to resume backups.");
        }
        catch (Exception ex) { Logger.Error("OnSessionLost failed", ex); MarkSessionExpired(); }
        finally
        {
            Interlocked.Exchange(ref _sessionHandling, 0);
            RaiseStatus();
        }
    }

    private bool WaitingForSignIn => _sessionExpired && !_mega.IsLoggedIn;

    private const string CanonicalRemoteRoot = "/Apps/MegaSyncUnlocked";
    private static readonly System.Text.RegularExpressions.Regex LegacyRemoteRoot =
        new(@"^/Apps/MegaSync[ _-]?(Vault|Vaunt)/?$", System.Text.RegularExpressions.RegexOptions.IgnoreCase);
    private bool _rootMigrated;

    private void MigrateRemoteRoot()
    {
        if (_rootMigrated || !_mega.IsLoggedIn) return;
        try
        {
            var legacy = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            if (LegacyRemoteRoot.IsMatch(_settings.RemoteRoot ?? "")) legacy.Add(_settings.RemoteRoot!.TrimEnd('/'));
            foreach (var f in _db.GetFolders())
                if (LegacyRemoteRoot.IsMatch(f.RemoteRoot ?? "")) legacy.Add(f.RemoteRoot.TrimEnd('/'));
            if (legacy.Count == 0) { _rootMigrated = true; return; }

            var allDone = true;
            foreach (var old in legacy)
            {
                var res = _mega.RenameRemoteFolder(old, CanonicalRemoteRoot);
                switch (res)
                {
                    case MegaStore.RootRename.Renamed:
                        _db.AddActivity("info", $"Renamed MEGA folder {old} to {CanonicalRemoteRoot}");
                        _db.RenameRemoteRoot(old, CanonicalRemoteRoot);
                        break;
                    case MegaStore.RootRename.NoSource:
                        _db.RenameRemoteRoot(old, CanonicalRemoteRoot);
                        break;
                    default:
                        Logger.Warn($"Keeping MEGA root {old}: {CanonicalRemoteRoot} already exists");
                        allDone = false;
                        break;
                }
            }
            if (LegacyRemoteRoot.IsMatch(_settings.RemoteRoot ?? "") && allDone)
            {
                _settings.RemoteRoot = CanonicalRemoteRoot;
                _db.SaveSettings(_settings);
                AppConfig.SaveSettings(_settings);
            }
            _rootMigrated = true;
        }
        catch (Exception ex)
        {
            if (MegaStore.IsSessionError(ex)) OnSessionLost(ex.Message);
            else Logger.Warn("Remote root migration: " + ex.Message);
        }
    }

    public event Action? StatusChanged;
    public TransferTracker Transfers => _transfers;
    private bool IsSyncing => Volatile.Read(ref _busy) > 0 || Volatile.Read(ref _queued) > 0;

    private static readonly string[] SelfDirs = BuildSelfDirs();
    private static string[] BuildSelfDirs()
    {
        var list = new List<string>();
        void Add(string? p)
        {
            if (string.IsNullOrWhiteSpace(p)) return;
            try { list.Add(Path.GetFullPath(p).TrimEnd('\\', '/') + Path.DirectorySeparatorChar); } catch { }
        }
        Add(AppConfig.DataDir);
        Add(Path.Combine(Path.GetTempPath(), AppConfig.AppName));
        return list.ToArray();
    }

    public static bool IsSelfPath(string fullPath)
    {
        try
        {
            var f = Path.GetFullPath(fullPath);
            foreach (var d in SelfDirs)
                if (f.StartsWith(d, StringComparison.OrdinalIgnoreCase)) return true;
            return string.Equals(Path.GetFileName(f), "megasyncunlocked_debug.txt", StringComparison.OrdinalIgnoreCase);
        }
        catch { return false; }
    }

    private void BeginBusy() { Interlocked.Increment(ref _busy); RaiseStatus(); }
    private void EndBusy()
    {
        if (Interlocked.Decrement(ref _busy) < 0) Interlocked.Exchange(ref _busy, 0);
        if (!IsSyncing && !WaitingForSignIn)
        {
            lock (_statusLock) { if (_lastError == null) _lastSyncUtc = DateTime.UtcNow; }
        }
        RaiseStatus();
    }

    private void RaiseStatus()
    {
        if (Interlocked.Exchange(ref _raisePending, 1) == 1) return;
        _ = Task.Delay(250).ContinueWith(_ =>
        {
            Interlocked.Exchange(ref _raisePending, 0);
            try { StatusChanged?.Invoke(); } catch { }
        });
    }

    /// <summary>Applies a new "max concurrent uploads" value immediately (no restart needed).</summary>
    public void SetMaxConcurrentUploads(int n)
    {
        n = Math.Clamp(n, 1, 16);
        lock (_limitLock)
        {
            var delta = n - _uploadLimit;
            _uploadLimit = n;
            if (delta > 0) { try { _uploadSem.Release(delta); } catch (ObjectDisposedException) { } }
            else if (delta < 0)
            {
                // Take permits back as running uploads finish, without blocking the caller.
                for (var i = 0; i < -delta; i++)
                    _ = Task.Run(async () => { try { await _uploadSem.WaitAsync(_cts.Token); } catch { } });
            }
        }
        _mega.SetMaxParallel(n);
        Logger.Info($"Max concurrent uploads set to {n}");
    }

    private void EnqueueUpload(Func<Task> work)
    {
        Interlocked.Increment(ref _queued);
        _ = Task.Run(async () =>
        {
            try
            {
                await _uploadSem.WaitAsync(_cts.Token);
                try { await work(); }
                finally { _uploadSem.Release(); }
            }
            catch (OperationCanceledException) { }
            catch (Exception ex) { Logger.Error("Queued upload failed", ex); }
            finally
            {
                if (Interlocked.Decrement(ref _queued) < 0) Interlocked.Exchange(ref _queued, 0);
                RaiseStatus();
            }
        });
    }

    public SyncEngine(StateStore db, MegaStore mega, AppSettings settings)
    {
        _db = db; _mega = mega; _settings = settings;
        _versions = new VersionService(db, mega, settings);
        _uploadLimit = Math.Clamp(settings.MaxConcurrentUploads, 1, 16);
        _uploadSem = new SemaphoreSlim(_uploadLimit);
        _mega.SetMaxParallel(_uploadLimit);
        _paused = settings.Paused;
        _transfers.Changed += RaiseStatus;
        try { _lastSyncUtc = _db.LastSnapshotOverall(); } catch { }
    }

    public StatusDto GetStatus()
    {
        var folders = _db.GetFolders();
        foreach (var folder in folders)
        {
            try
            {
                var counts = _db.FolderCounts(folder.Id);
                folder.FileCount = counts.files;
                folder.VersionCount = counts.versions;
                folder.TotalSize = counts.totalSize;
                folder.LastSnapshotUtc = _db.FolderLastSnapshot(folder.Id);
            }
            catch { }
        }
        int pending = 0;
        try { pending = _db.CountPending(); } catch { }
        string? lastError; DateTime? lastSync;
        lock (_statusLock) { lastError = _lastError; lastSync = _lastSyncUtc; }
        var syncing = IsSyncing;
        var expired = WaitingForSignIn;
        return new StatusDto
        {
            Status = expired ? SyncStatus.Error : _paused ? SyncStatus.Paused : (lastError != null ? SyncStatus.Error : (syncing ? SyncStatus.Syncing : SyncStatus.Idle)),
            StatusText = expired ? "Session expired - sign in again" : _paused ? "Paused" : (lastError != null ? $"Error: {lastError}" : (syncing ? "Syncing..." : "Up to date")),
            SessionExpired = expired,
            AccountEmail = _mega.Email,
            SavedEmail = _mega.IsLoggedIn ? null : SafeSavedEmail(),
            SignedIn = _mega.IsLoggedIn,
            PendingCount = pending,
            LastSyncUtc = lastSync?.ToString("o"),
            LastError = lastError,
            Folders = folders.ToArray(),
            Settings = _settings,
            Recent = _db.RecentActivity(60).ToArray(),
            Transfers = _transfers.Snapshot(),
            ActiveTransfers = _transfers.ActiveCount
        };
    }

    private string? SafeSavedEmail() { try { return _db.LoadAuthEmail(); } catch { return null; } }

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
        RaiseStatus();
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
        RaiseStatus();
        _ = Task.Run(() => InitialScan(folder));
    }

    public void RemoveFolder(long id)
    {
        var f = _db.GetFolders().FirstOrDefault(x => x.Id == id);
        _db.RemoveFolder(id);
        if (f != null)
        {
            _db.AddActivity("info", "Removed folder from backup", f.LocalPath);
            DisposeWatchersFor(f.LocalPath);
        }
        RaiseStatus();
    }

    private void DisposeWatchersFor(string path)
    {
        List<FileSystemWatcher> hit;
        lock (_watchLock) { hit = _watchers.Where(w => SamePath(w.Path, path)).ToList(); foreach (var w in hit) _watchers.Remove(w); }
        foreach (var w in hit) { try { w.EnableRaisingEvents = false; w.Dispose(); } catch { } }
    }

    /// <summary>
    /// Points an existing backed-up folder (for example one carried over from another PC) at a folder on
    /// this PC. Optionally downloads the latest version of every file from MEGA first. If any download
    /// fails the folder is NOT linked, because the scan would treat the missing files as deleted.
    /// </summary>
    public async Task RelocateFolderAsync(long folderId, string newPath, bool downloadFirst)
    {
        var folder = _db.GetFolder(folderId) ?? throw new InvalidOperationException("Folder not found.");
        var full = Path.GetFullPath(newPath);
        if (IsSelfPath(full.TrimEnd('\\', '/') + Path.DirectorySeparatorChar))
            throw new InvalidOperationException("That folder is used by MegaSyncUnlocked itself. Pick another one.");
        var oldPath = folder.LocalPath;

        if (downloadFirst)
        {
            if (!_mega.IsLoggedIn) throw new InvalidOperationException("Sign in to MEGA first.");
            BeginBusy();
            try { await Task.Run(() => RestoreFolderTo(folder, full)); }
            finally { EndBusy(); }
        }
        else Directory.CreateDirectory(full);

        _db.RelinkFolder(folderId, full);
        DisposeWatchersFor(oldPath);
        _db.AddActivity("info", "Folder relocated", full);
        Logger.Info($"Folder {folderId} relocated '{oldPath}' -> '{full}'");

        var updated = _db.GetFolder(folderId)!;
        AttachWatcher(updated);
        RaiseStatus();
        _ = Task.Run(() => InitialScan(updated));
    }

    private void RestoreFolderTo(WatchedFolder folder, string destRoot)
    {
        var rootFull = Path.GetFullPath(destRoot).TrimEnd('\\', '/') + Path.DirectorySeparatorChar;
        var files = _db.ListFiles(folder.Id, 10_000_000)
            .Where(f => f.State != FileState.DeletedLocal && f.State != FileState.Ignored).ToList();
        Directory.CreateDirectory(destRoot);
        _db.AddActivity("info", $"Downloading {files.Count} file(s) from MEGA", destRoot);
        int done = 0, skipped = 0, failed = 0, handled = 0;

        foreach (var f in files)
        {
            _cts.Token.ThrowIfCancellationRequested();
            handled++;
            var v = _db.ListVersions(f.Id, 1).FirstOrDefault();
            if (v == null) continue;
            try
            {
                var dest = Path.GetFullPath(Path.Combine(destRoot, f.RelPath.Replace('/', Path.DirectorySeparatorChar)));
                if (!dest.StartsWith(rootFull, StringComparison.OrdinalIgnoreCase))
                    throw new InvalidOperationException("Path escapes the target folder.");
                if (File.Exists(dest) && new FileInfo(dest).Length == v.Size
                    && string.Equals(HashUtil.Sha256File(dest), v.Hash, StringComparison.OrdinalIgnoreCase))
                { skipped++; continue; }
                _mega.DownloadFile(v.RemoteNodeId, dest);
                done++;
            }
            catch (Exception ex)
            {
                if (MegaStore.IsSessionError(ex)) { OnSessionLost(ex.Message); throw; }
                failed++;
                Logger.Warn($"Download failed '{f.RelPath}': {ex.Message}");
            }
            if (handled % 25 == 0)
            {
                _db.AddActivity("info", $"Downloaded {handled} of {files.Count} file(s)...", destRoot);
                RaiseStatus();
            }
        }

        _db.AddActivity(failed == 0 ? "info" : "error",
            $"Download finished: {done} new, {skipped} already present, {failed} failed", destRoot);
        if (failed > 0)
            throw new InvalidOperationException($"{failed} file(s) could not be downloaded, so the folder was not linked. Run Relocate again to resume; files already downloaded are skipped.");
    }

    public async Task ScanNowAsync()
    {
        Logger.Info("Manual scan requested");
        _db.AddActivity("info", "Manual scan started");
        BeginBusy();
        lock (_statusLock) _lastError = null;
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
            EndBusy();
        }
    }

    public async Task ScanFolderAsync(long folderId)
    {
        var folder = _db.GetFolders().FirstOrDefault(f => f.Id == folderId)
            ?? throw new InvalidOperationException("Folder not found.");
        Logger.Info($"Folder scan requested '{folder.LocalPath}'");
        _db.AddActivity("info", "Folder scan started", folder.LocalPath);
        BeginBusy();
        lock (_statusLock) _lastError = null;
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
            EndBusy();
        }
    }

    private void AttachWatcher(WatchedFolder folder)
    {
        try
        {
            // Never create the folder: a missing folder usually means an unplugged drive or a PC move,
            // and creating it empty would make every tracked file look deleted.
            if (!Directory.Exists(folder.LocalPath)) { Logger.Warn($"Folder unavailable, not watching yet: '{folder.LocalPath}'"); return; }
            lock (_watchLock) { if (_watchers.Any(w => SamePath(w.Path, folder.LocalPath))) return; }
            var fsw = new FileSystemWatcher(folder.LocalPath)
            {
                IncludeSubdirectories = true,
                InternalBufferSize = 64 * 1024,
                NotifyFilter = NotifyFilters.FileName | NotifyFilters.DirectoryName | NotifyFilters.LastWrite | NotifyFilters.Size | NotifyFilters.CreationTime
            };
            FileSystemEventHandler handler = (_, e) => OnFsEvent(folder, e.FullPath, e.ChangeType.ToString());
            RenamedEventHandler ren = (_, e) => { OnFsEvent(folder, e.FullPath, "Renamed"); if (!string.IsNullOrEmpty(e.OldFullPath)) OnFsDelete(folder, e.OldFullPath); };
            fsw.Changed += handler; fsw.Created += handler; fsw.Renamed += ren; fsw.Deleted += (_, e) => OnFsDelete(folder, e.FullPath);
            fsw.Error += (_, e) => OnWatcherError(folder, fsw, e.GetException());
            fsw.EnableRaisingEvents = true;
            lock (_watchLock) _watchers.Add(fsw);
            Logger.Debug($"Watcher attached '{folder.LocalPath}'");
        }
        catch (Exception ex)
        {
            Logger.Error($"Watcher attach failed for '{folder.LocalPath}'", ex);
            lock (_statusLock) _lastError = ex.Message;
        }
    }

    private void OnWatcherError(WatchedFolder folder, FileSystemWatcher fsw, Exception? ex)
    {
        // Buffer overflow or the folder/drive went away: events were lost. Drop this watcher, let
        // EnsureWatchers re-create it, and rescan to catch up on whatever was missed.
        Logger.Warn($"Watcher error on '{folder.LocalPath}': {ex?.Message}");
        lock (_watchLock) _watchers.Remove(fsw);
        try { fsw.EnableRaisingEvents = false; fsw.Dispose(); } catch { }
        ScheduleFolderRescan(folder, 10);
    }

    private void EnsureWatchers()
    {
        foreach (var f in _db.GetFolders().Where(x => x.Enabled))
        {
            bool has;
            lock (_watchLock) has = _watchers.Any(w => SamePath(w.Path, f.LocalPath));
            if (has || !Directory.Exists(f.LocalPath)) continue;
            AttachWatcher(f);
            ScheduleFolderRescan(f, 5);
        }
    }

    private void ScheduleFolderRescan(WatchedFolder folder, int delaySeconds)
    {
        if (_cts.IsCancellationRequested) return;
        var due = TimeSpan.FromSeconds(delaySeconds);
        _rescanTimers.AddOrUpdate(folder.Id,
            _ => new Timer(_ => RunFolderRescan(folder.Id), null, due, Timeout.InfiniteTimeSpan),
            (_, t) => { try { t.Change(due, Timeout.InfiniteTimeSpan); } catch { } return t; });
    }

    private void RunFolderRescan(long folderId)
    {
        try
        {
            if (_paused || _cts.IsCancellationRequested) return;
            var f = _db.GetFolder(folderId);
            if (f == null || !f.Enabled) return;
            InitialScan(f);
        }
        catch (Exception ex) { Logger.Warn("Folder rescan failed: " + ex.Message); }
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
            else
            {
                // Not a tracked file: may be a directory that was deleted or renamed away.
                var n = _db.MarkDeletedByPrefix(folder.Id, rel);
                if (n > 0)
                {
                    _db.AddActivity("info", $"Folder removed locally; {n} file(s) kept in MEGA", rel);
                    Logger.Info($"Folder delete marked {n} file(s): {rel}");
                }
            }
        }
        catch (Exception ex) { Logger.Error($"OnFsDelete error '{rel}'", ex); }
    }

    private void OnFsEvent(WatchedFolder folder, string fullPath, string kind)
    {
        if (_paused) return;
        if (!TryGetRel(folder, fullPath, out var rel)) return;
        if (IsExcluded(rel)) return;
        bool isDir;
        try { isDir = Directory.Exists(fullPath); } catch { isDir = false; }
        if (isDir)
        {
            // Directory moved/created: no per-file events follow, so rescan the tree shortly.
            if (kind != "Changed") ScheduleFolderRescan(folder, 10);
            return;
        }
        var key = folder.Id + "|" + rel.ToLowerInvariant();
        _lastEvent[key] = DateTime.UtcNow;
        var timer = _debounceTimers.AddOrUpdate(key,
            _ => new Timer(_ => DebounceFire(folder, fullPath, rel, key), null, TimeSpan.FromSeconds(_settings.DebounceSeconds), Timeout.InfiniteTimeSpan),
            (_, existing) => { try { existing.Change(TimeSpan.FromSeconds(_settings.DebounceSeconds), Timeout.InfiniteTimeSpan); } catch { } return existing; });
        Logger.Debug($"FS event {kind} '{rel}' (debounced)");
    }

    private void DebounceFire(WatchedFolder folder, string fullPath, string rel, string key)
    {
        if (_debounceTimers.TryRemove(key, out var done)) { try { done.Dispose(); } catch { } }
        _lastEvent.TryRemove(key, out _);
        EnqueueUpload(async () =>
        {
            try { await ProcessFileAsync(folder, fullPath, rel, "change", false); }
            catch (Exception ex) { Logger.Error($"DebounceFire failed '{rel}'", ex); lock (_statusLock) _lastError = ex.Message; RaiseStatus(); }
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
            if (IsSelfPath(full)) return false;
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

        var rec = _db.GetFile(folder.Id, rel) ?? new FileRecord { FolderId = folder.Id, RelPath = rel, State = FileState.New, Size = fi.Length, LastWriteUtcTicks = fi.LastWriteTimeUtc.Ticks };
        if (rec.Id == 0) rec = _db.UpsertFile(rec);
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
            RaiseStatus();
            return;
        }

        await DoSnapshotAsync(folder, rec, fullPath, reason == "initial" ? "initial" : (reason == "manual" ? "manual" : "change"), hash, fi.Length, fi.LastWriteTimeUtc);
    }

    private async Task DoSnapshotAsync(WatchedFolder folder, FileRecord rec, string fullPath, string reason, string? knownHash = null, long knownLen = 0, DateTime knownWriteUtc = default)
    {
        if (WaitingForSignIn) return;
        if (_mega.IsLoggedIn) _sessionExpired = false;
        var flightKey = folder.Id + "|" + rec.RelPath.ToLowerInvariant();
        if (!_inFlight.TryAdd(flightKey, 0)) return;
        BeginBusy();
        lock (_statusLock) _lastError = null;
        long txId = 0;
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

            long len = 0;
            try { len = new FileInfo(fullPath).Length; } catch { }
            if (Quota.Total > 0 && Quota.Used + 2 * len > Quota.Total) throw new StorageFullException();
            txId = _transfers.Begin(rec.RelPath, len);
            var id = txId;

            await Task.Run(() =>
            {
                MegaStore.ProgressSink = n => _transfers.AddBytes(id, n);
                try { _versions.CreateSnapshot(folder, rec, fullPath, reason, knownHash, knownLen, knownWriteUtc); }
                finally { MegaStore.ProgressSink = null; }
            });
            _transfers.Complete(txId);
            _failCounts.TryRemove(rec.Id, out _);
            lock (_statusLock) { _lastSyncUtc = DateTime.UtcNow; _lastError = null; }
        }
        catch (FileChangedDuringUploadException ex)
        {
            // Still being written: not an error. Try again with a growing delay.
            if (txId != 0) _transfers.Fail(txId, "File changed during upload");
            var n = _failCounts.AddOrUpdate(rec.Id, 1, (_, c) => c + 1);
            rec.State = FileState.Pending;
            rec.PendingSnapshot = true;
            rec.NextSnapshotAllowedUtc = DateTime.UtcNow + Backoff(n);
            _db.UpsertFile(rec);
            Logger.Info(ex.Message + " Will retry.");
        }
        catch (Exception ex)
        {
            if (MegaStore.IsSessionError(ex))
            {
                if (txId != 0) _transfers.Fail(txId, "Session expired");
                rec.State = FileState.Pending;
                rec.PendingSnapshot = true;
                _db.UpsertFile(rec);
                OnSessionLost(ex.Message);
                return;
            }
            Logger.Error($"Snapshot failed '{rec.RelPath}'", ex);
            if (txId != 0) _transfers.Fail(txId, ex.Message);
            var failures = _failCounts.AddOrUpdate(rec.Id, 1, (_, c) => c + 1);
            rec.State = FileState.Error;
            rec.PendingSnapshot = true;
            rec.NextSnapshotAllowedUtc = DateTime.UtcNow + (ex is StorageFullException ? TimeSpan.FromMinutes(15) : Backoff(failures));
            _db.UpsertFile(rec);
            _db.AddActivity("error", "Snapshot failed: " + ex.Message, rec.RelPath);
            lock (_statusLock) _lastError = ex.Message;
        }
        finally
        {
            _inFlight.TryRemove(flightKey, out _);
            EndBusy();
        }
    }

    private bool WaitForStableFile(string fullPath)
    {
        try
        {
            // A file that hasn't been written for a while is already stable; don't sleep on it.
            var first = new FileInfo(fullPath);
            if (!first.Exists) return false;
            if (DateTime.UtcNow - first.LastWriteTimeUtc > TimeSpan.FromSeconds(10))
            {
                try { using var probe = new FileStream(fullPath, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete); return true; }
                catch (IOException) { /* locked right now: fall through to the slow check */ }
            }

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
                try { EnsureWatchers(); } catch (Exception ex) { Logger.Warn("EnsureWatchers: " + ex.Message); }
                if (_paused || WaitingForSignIn) continue;
                if (_mega.IsLoggedIn && DateTime.UtcNow - _lastReconcile > ReconcileEvery)
                {
                    // Safety net for missed file-system events (sleep/resume, overflow, network shares).
                    _lastReconcile = DateTime.UtcNow;
                    foreach (var f in _db.GetFolders().Where(x => x.Enabled && Directory.Exists(x.LocalPath)))
                    {
                        try { await Task.Run(() => InitialScan(f)); } catch (Exception ex) { Logger.Warn("Reconcile scan: " + ex.Message); }
                    }
                }
                MigrateRemoteRoot();
                try { _mega.RefreshQuota(); _versions.PurgeExpired(); }
                catch (Exception ex)
                {
                    if (MegaStore.IsSessionError(ex)) { OnSessionLost(ex.Message); continue; }
                    Logger.Warn("Quota/recycle maintenance: " + ex.Message);
                }
                await ProcessPendingDueAsync(force: false);
                foreach (var file in _db.ListAllFiles().Where(f => f.State != FileState.Ignored).Take(20))
                {
                    try { _versions.Prune(file); } catch (Exception ex) { Logger.Warn($"Prune error {file.RelPath}: {ex.Message}"); }
                }
            }
            catch (TaskCanceledException) { break; }
            catch (Exception ex) { Logger.Error("Loop error", ex); lock (_statusLock) _lastError = ex.Message; RaiseStatus(); }
        }
    }

    private Task ProcessPendingDueAsync(bool force)
    {
        var due = _db.ListPendingDueFiles(DateTime.UtcNow);
        if (due.Count == 0) return Task.CompletedTask;
        var folders = _db.GetFolders().ToDictionary(f => f.Id);
        foreach (var file in due)
        {
            if (_paused && !force) break;
            if (_cts.IsCancellationRequested) break;
            if (!folders.TryGetValue(file.FolderId, out var folder) || !folder.Enabled) continue;
            var full = Path.Combine(folder.LocalPath, file.RelPath);
            if (IsSelfPath(full))
            {
                file.State = FileState.Ignored; file.PendingSnapshot = false;
                _db.UpsertFile(file);
                continue;
            }
            // Folder root unreachable (unplugged drive, offline share): wait, don't treat files as deleted.
            if (!Directory.Exists(folder.LocalPath)) continue;
            if (!File.Exists(full)) { _db.MarkDeleted(file.Id); continue; }

            // Hand each file to the shared upload pool (so they run in parallel), once only.
            var key = file.FolderId + "|" + file.RelPath.ToLowerInvariant();
            if (!_pendingQueued.TryAdd(key, 0)) continue;
            var f = file; var fo = folder;
            EnqueueUpload(async () =>
            {
                try { await DoSnapshotAsync(fo, f, full, "change"); }
                finally { _pendingQueued.TryRemove(key, out _); }
            });
        }
        return Task.CompletedTask;
    }

    private sealed class ScanState { public bool Complete = true; }

    private bool IsExcludedDirName(string name)
    {
        foreach (var ex in _settings.ExcludeFolders)
            if (string.Equals(name, ex, StringComparison.OrdinalIgnoreCase)) return true;
        return false;
    }

    /// <summary>
    /// Walks a folder tree without aborting on the first unreadable directory, without following
    /// symlinks/junctions (no loops), and without descending into excluded folders such as node_modules.
    /// </summary>
    private IEnumerable<FileInfo> WalkFiles(string root, ScanState st)
    {
        var stack = new Stack<string>();
        stack.Push(root);
        while (stack.Count > 0)
        {
            if (_cts.IsCancellationRequested) { st.Complete = false; yield break; }
            var dir = stack.Pop();
            List<FileSystemInfo> entries;
            try { entries = new DirectoryInfo(dir).EnumerateFileSystemInfos().ToList(); }
            catch (UnauthorizedAccessException) { continue; }
            catch (Exception ex) { st.Complete = false; Logger.Debug($"Cannot read '{dir}': {ex.Message}"); continue; }
            foreach (var e in entries)
            {
                if (e is DirectoryInfo d)
                {
                    if ((d.Attributes & FileAttributes.ReparsePoint) != 0) continue;
                    if (IsExcludedDirName(d.Name)) continue;
                    if (IsSelfPath(d.FullName + Path.DirectorySeparatorChar)) continue;
                    stack.Push(d.FullName);
                }
                else if (e is FileInfo fi) yield return fi;
            }
        }
    }

    public void InitialScan(WatchedFolder folder)
    {
        if (!Directory.Exists(folder.LocalPath)) return;
        Logger.Info($"Initial scan '{folder.LocalPath}'");
        _db.AddActivity("info", "Scanning folder", folder.LocalPath);
        BeginBusy();
        try
        {
            // Pass 1: walk the tree and classify every file in memory (no per-file database round trips).
            var known = new Dictionary<string, FileRecord>(StringComparer.OrdinalIgnoreCase);
            foreach (var r in _db.ListFiles(folder.Id, int.MaxValue)) known[r.RelPath] = r;

            var st = new ScanState();
            var seen = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            var inserts = new List<FileRecord>();
            var work = new List<(string path, string rel, string reason)>();
            foreach (var fi in WalkFiles(folder.LocalPath, st))
            {
                if (_cts.IsCancellationRequested) break;
                if (!TryGetRel(folder, fi.FullName, out var rel)) continue;
                seen.Add(rel);
                if (IsExcluded(rel)) continue;
                try
                {
                    if (!known.TryGetValue(rel, out var rec))
                    {
                        inserts.Add(new FileRecord { FolderId = folder.Id, RelPath = rel, State = FileState.New, Size = fi.Length, LastWriteUtcTicks = fi.LastWriteTimeUtc.Ticks, PendingSnapshot = true });
                        work.Add((fi.FullName, rel, "initial"));
                    }
                    else if (rec.LastSnapshotHash == null || rec.PendingSnapshot || rec.State == FileState.DeletedLocal)
                        work.Add((fi.FullName, rel, rec.LastSnapshotHash == null ? "initial" : "change"));
                    else if (fi.LastWriteTimeUtc.Ticks != rec.LastWriteUtcTicks || fi.Length != rec.Size)
                        work.Add((fi.FullName, rel, "change"));
                }
                catch (Exception ex) { Logger.Warn($"Scan file error '{rel}': {ex.Message}"); }
            }

            // Pass 2: one transaction for all new rows, then hand the work to the upload pool.
            _db.UpsertFilesBatch(inserts);
            Logger.Info($"Scan '{folder.LocalPath}': {seen.Count} files, {inserts.Count} new, {work.Count} to process");
            foreach (var (path, rel, reason) in work)
            {
                var p = path; var r = rel; var why = reason;
                EnqueueUpload(() => ProcessFileAsync(folder, p, r, why, false));
            }

            if (!st.Complete || _cts.IsCancellationRequested)
            {
                Logger.Info($"Scan of '{folder.LocalPath}' was incomplete; not marking missing files as deleted");
                return;
            }

            var live = known.Values.Where(r => r.State != FileState.DeletedLocal && r.State != FileState.Ignored).ToList();
            var missing = live.Where(r => !seen.Contains(r.RelPath) && !File.Exists(Path.Combine(folder.LocalPath, r.RelPath))).ToList();

            // A sudden disappearance of most of a large folder looks like a wrong/empty mount or a
            // restore in progress, not 80% of files being deleted at once. Don't start the delete clock.
            if (missing.Count >= 25 && missing.Count >= live.Count * 0.8)
            {
                var warnedRecently = _massWarned.TryGetValue(folder.Id, out var lastWarn) && DateTime.UtcNow - lastWarn < TimeSpan.FromHours(1);
                if (!warnedRecently)
                {
                    _massWarned[folder.Id] = DateTime.UtcNow;
                    _db.AddActivity("warn", $"{missing.Count} of {live.Count} backed-up files are missing locally. Not treating them as deleted; check the drive or folder.", folder.LocalPath);
                }
                Logger.Warn($"Mass-missing guard tripped for '{folder.LocalPath}' ({missing.Count}/{live.Count})");
                return;
            }

            foreach (var rec in missing)
            {
                _db.MarkDeleted(rec.Id);
                _db.AddActivity("info", "Local file missing (kept in MEGA)", rec.RelPath);
                Logger.Info($"Marked missing as deleted-local (kept): {rec.RelPath}");
            }
        }
        catch (Exception ex) { Logger.Error("Scan failed", ex); }
        finally { EndBusy(); }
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
        lock (_watchLock) { foreach (var w in _watchers) { try { w.Dispose(); } catch { } } _watchers.Clear(); }
        foreach (var t in _debounceTimers.Values) { try { t.Dispose(); } catch { } }
        foreach (var t in _rescanTimers.Values) { try { t.Dispose(); } catch { } }
        _uploadSem.Dispose();
        _cts.Dispose();
    }
}