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
    // Syncing is derived from real work in flight. The old single bool was flipped by several
    // concurrent workers (and by files the app itself kept re-triggering), so it could stay "on".
    private int _busy;    // scans / uploads currently running
    private int _queued;  // uploads waiting for a free slot
    private int _raisePending;
    private readonly TransferTracker _transfers = new();
    private readonly ConcurrentDictionary<string, byte> _inFlight = new();
    private volatile bool _sessionExpired;
    private int _sessionHandling;

    /// <summary>
    /// Called when MEGA says our session is invalid (signed out elsewhere, session revoked...).
    /// Tries a silent re-login with the stored password; otherwise stops hammering the API with the
    /// dead session, keeps the queued files pending and tells the UI to ask for a new sign-in.
    /// </summary>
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
            _db.SaveAuth(auth.email, null, null); // forget the dead session so it is not retried forever
            _sessionExpired = true;
            _db.AddActivity("warn", "MEGA session ended (signed out on another device?). Sign in again to resume backups.");
        }
        catch (Exception ex) { Logger.Error("OnSessionLost failed", ex); _sessionExpired = true; }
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

    /// <summary>
    /// Older builds were called MegaSync Vault, so their backups live in /Apps/MegaSyncVault(t) on MEGA.
    /// Rename that folder in place (all history keeps working) and point the settings at the new name.
    /// </summary>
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
                        // Nothing was ever uploaded there, so just use the new name from now on.
                        _db.RenameRemoteRoot(old, CanonicalRemoteRoot);
                        break;
                    default:
                        // The new folder already exists too; do not merge two histories automatically.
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

    // The app's own profile (state.db, logs, WebView2 cache) must never be backed up. When a whole
    // disk is backed up, every log line / DB write used to re-trigger an upload of those same
    // files, which never ended and kept the status on "Syncing" forever.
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
        // Everything finished without an error: that is the moment we are "in sync".
        if (!IsSyncing && !WaitingForSignIn)
        {
            lock (_statusLock) { if (_lastError == null) _lastSyncUtc = DateTime.UtcNow; }
        }
        RaiseStatus();
    }

    /// <summary>Coalesces bursts of status changes into one event per ~250 ms (always delivers the last one).</summary>
    private void RaiseStatus()
    {
        if (Interlocked.Exchange(ref _raisePending, 1) == 1) return;
        _ = Task.Delay(250).ContinueWith(_ =>
        {
            Interlocked.Exchange(ref _raisePending, 0);
            try { StatusChanged?.Invoke(); } catch { }
        });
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
        _uploadSem = new SemaphoreSlim(Math.Max(1, settings.MaxConcurrentUploads));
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
            foreach (var w in _watchers.ToList().Where(w => string.Equals(w.Path.TrimEnd('\\'), f.LocalPath.TrimEnd('\\'), StringComparison.OrdinalIgnoreCase)))
            {
                try { w.EnableRaisingEvents = false; w.Dispose(); } catch { }
                _watchers.Remove(w);
            }
        }
        RaiseStatus();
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
            RaiseStatus();
            return;
        }

        await DoSnapshotAsync(folder, rec, fullPath, reason == "initial" ? "initial" : (reason == "manual" ? "manual" : "change"));
    }

    private async Task DoSnapshotAsync(WatchedFolder folder, FileRecord rec, string fullPath, string reason)
    {
        // A manual scan and the initial scan can both queue the same file; only upload it once.
        if (WaitingForSignIn) return; // stays pending until the user signs in again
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
            txId = _transfers.Begin(rec.RelPath, len);
            var id = txId;

            await Task.Run(() =>
            {
                MegaStore.ProgressSink = n => _transfers.AddBytes(id, n);
                try { _versions.CreateSnapshot(folder, rec, fullPath, reason); }
                finally { MegaStore.ProgressSink = null; }
            });
            _transfers.Complete(txId);
            lock (_statusLock) { _lastSyncUtc = DateTime.UtcNow; _lastError = null; }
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
            rec.State = FileState.Error;
            rec.PendingSnapshot = true;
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
                if (_paused || WaitingForSignIn) continue;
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

    private async Task ProcessPendingDueAsync(bool force)
    {
        var due = _db.ListPendingDueFiles(DateTime.UtcNow);
        foreach (var file in due)
        {
            if (_paused && !force) return;
            var folder = _db.GetFolders().FirstOrDefault(f => f.Id == file.FolderId);
            if (folder == null || !folder.Enabled) continue;
            var full = Path.Combine(folder.LocalPath, file.RelPath);
            if (IsSelfPath(full))
            {
                // Leftover from older versions that backed up their own logs/database.
                file.State = FileState.Ignored; file.PendingSnapshot = false;
                _db.UpsertFile(file);
                continue;
            }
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
        BeginBusy();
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
                        var reasonNow = rec.LastSnapshotHash == null ? "initial" : "change";
                        EnqueueUpload(() => ProcessFileAsync(folder, path, rel, reasonNow, false));
                    }
                    else if (fi.LastWriteTimeUtc.Ticks != rec.LastWriteUtcTicks || fi.Length != rec.Size)
                    {
                        EnqueueUpload(() => ProcessFileAsync(folder, path, rel, "change", false));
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
        foreach (var w in _watchers) { try { w.Dispose(); } catch { } }
        foreach (var t in _debounceTimers.Values) { try { t.Dispose(); } catch { } }
        _uploadSem.Dispose();
        _cts.Dispose();
    }
}
