using System.IO;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Interop;
using MegaSyncUnlocked.Core;
using Microsoft.Web.WebView2.Core;
using Newtonsoft.Json.Linq;

namespace MegaSyncUnlocked.Frontend;

public partial class MainWindow : Window
{
    private readonly SyncEngine _engine;
    private readonly StateStore _db;
    private readonly MegaStore _mega;
    private readonly AppSettings _settings;
    private BridgeService? _bridge;
    private MouseXButtonHook? _mouseXHook;
    private IntPtr _windowHandle;
    private bool _ready;
    private bool _allowClose;
    private bool _settingsDirty;

    public MainWindow(StateStore db, MegaStore mega, SyncEngine engine, AppSettings settings)
    {
        _db = db; _mega = mega; _engine = engine; _settings = settings;
        InitializeComponent();
        IsVisibleChanged += (_, e) =>
        {
            if (e.NewValue is true) QueueWebRepaint();
        };
        StateChanged += (_, _) =>
        {
            if (WindowState is WindowState.Normal or WindowState.Maximized) QueueWebRepaint();
        };
        Loaded += (_, _) => QueueWebRepaint();
    }

    private void QueueWebRepaint()
        => Dispatcher.BeginInvoke(new Action(ForceWebRepaint), System.Windows.Threading.DispatcherPriority.ContextIdle);

    private void ForceWebRepaint()
    {
        if (!IsVisible || WindowState == WindowState.Minimized) return;
        try
        {
            Web.Visibility = Visibility.Hidden;
            Web.UpdateLayout();
            Web.Visibility = Visibility.Visible;

            var width = Web.ActualWidth;
            if (width > 100)
            {
                Web.Width = width - 1;
                Web.UpdateLayout();
                Web.Width = double.NaN;
                Web.UpdateLayout();
            }

            Web.InvalidateVisual();
        }
        catch (Exception ex) { Logger.Debug("ForceWebRepaint failed: " + ex.Message); }
    }

    public void AllowClose() { _allowClose = true; }

    private async void Window_Loaded(object sender, RoutedEventArgs e)
    {
        if (_ready) return;
        _ready = true;
        try
        {
            try
            {
                var iconPath = System.IO.Path.Combine(AppContext.BaseDirectory, "Assets", "app.ico");
                if (System.IO.File.Exists(iconPath))
                    Icon = System.Windows.Media.Imaging.BitmapFrame.Create(new Uri(iconPath, UriKind.Absolute), System.Windows.Media.Imaging.BitmapCreateOptions.None, System.Windows.Media.Imaging.BitmapCacheOption.OnLoad);
            }
            catch (Exception ex) { Logger.Warn("Failed to load window icon: " + ex.Message); }
            string? version = null;
            try { version = CoreWebView2Environment.GetAvailableBrowserVersionString(); } catch { version = null; }
            if (string.IsNullOrWhiteSpace(version))
            {
                Logger.Warn("WebView2 Runtime not available; waiting for install prompt");
                return;
            }

            _bridge = new BridgeService(Web, HandleBridgeAsync);
            await _bridge.InitializeAsync("index.html");
            _engine.StatusChanged += () => _bridge?.SendEvent("status", _engine.GetStatus());
            _bridge.SendEvent("status", _engine.GetStatus());
            PostWindowState();
            Logger.Info("MainWindow WebView initialized");
        }
        catch (Exception ex)
        {
            Logger.Error("MainWindow init failed", ex);
            MessageBox.Show("Failed to initialize UI: " + ex.Message, "MegaSyncUnlocked", MessageBoxButton.OK, MessageBoxImage.Error);
        }
    }

    public async void ShowWebView2MissingDialog()
    {
        Window? host = null;
        try
        {
            Web.Visibility = Visibility.Collapsed;

            var presenter = new System.Windows.Controls.ContentPresenter();
            host = new Window
            {
                Title = "WebView2 Runtime required",
                Width = 520,
                Height = 260,
                WindowStartupLocation = WindowStartupLocation.CenterScreen,
                ResizeMode = ResizeMode.NoResize,
                WindowStyle = WindowStyle.SingleBorderWindow,
                ShowInTaskbar = true,
                Background = new System.Windows.Media.SolidColorBrush(
                    (System.Windows.Media.Color)System.Windows.Media.ColorConverter.ConvertFromString("#101318")),
                Content = presenter,
                Owner = IsVisible ? this : null
            };
            host.Show();

            var dialog = new Wpf.Ui.Controls.ContentDialog(presenter)
            {
                Title = "WebView2 Runtime required",
                Content = "MegaSyncUnlocked needs the Microsoft Edge WebView2 Runtime to render its interface.\n\nInstall it, then start MegaSyncUnlocked again.",
                PrimaryButtonText = "Download WebView2",
                CloseButtonText = "Exit",
                DialogWidth = 460
            };

            var result = await dialog.ShowAsync(System.Threading.CancellationToken.None);
            if (result == Wpf.Ui.Controls.ContentDialogResult.Primary)
            {
                try
                {
                    System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo(
                        "https://developer.microsoft.com/microsoft-edge/webview2/")
                    { UseShellExecute = true });
                }
                catch (Exception ex) { Logger.Warn("Failed to open WebView2 download page: " + ex.Message); }
            }
        }
        catch (Exception ex)
        {
            Logger.Error("WebView2 install prompt failed", ex);
            MessageBox.Show(
                "MegaSyncUnlocked needs the Microsoft Edge WebView2 Runtime to display its interface.",
                "WebView2 Runtime required", MessageBoxButton.OK, MessageBoxImage.Warning);
        }
        finally
        {
            try { host?.Close(); } catch { }
            Application.Current.Shutdown();
        }
    }

    private async Task<object?> HandleBridgeAsync(JObject msg)
    {
        try { return await HandleBridgeCoreAsync(msg); }
        catch (Exception ex) when (MegaStore.IsSessionError(ex))
        {
            _engine.OnSessionLost(ex.Message);
            throw new InvalidOperationException("Your MEGA session ended. Please sign in again.");
        }
    }

    private async Task<object?> HandleBridgeCoreAsync(JObject msg)
    {
        var type = (string?)msg["type"] ?? "";
        switch (type)
        {
            case "window.minimize":
                Dispatcher.Invoke(() => WindowState = WindowState.Minimized);
                return null;
            case "window.maximize":
                Dispatcher.Invoke(ToggleMaximize);
                return null;
            case "window.close":
                Dispatcher.Invoke(() => Close());
                return null;
            case "window.drag":
                Dispatcher.Invoke(BeginWindowDrag);
                return null;
            case "app.getStatus":
                return _engine.GetStatus();
            case "app.pickFolder":
                return PickFolder();
            case "app.addFolder":
                {
                    var path = (string?)msg["path"];
                    if (string.IsNullOrWhiteSpace(path)) throw new InvalidOperationException("No folder selected.");
                    _engine.AddFolder(path!);
                    return _engine.GetStatus();
                }
            case "app.removeFolder":
                _engine.RemoveFolder((long)msg["id"]!);
                return _engine.GetStatus();
            case "app.pause":
                _engine.Pause(true); return _engine.GetStatus();
            case "app.resume":
                _engine.Pause(false); return _engine.GetStatus();
            case "app.scanNow":
                _ = Task.Run(async () => { try { await _engine.ScanNowAsync(); } catch (Exception ex) { Logger.Warn("Scan failed: " + ex.Message); } });
                await Task.Delay(60);
                return _engine.GetStatus();
            case "app.scanFolder":
                {
                    var scanId = (long)msg["folderId"]!;
                    _ = Task.Run(async () => { try { await _engine.ScanFolderAsync(scanId); } catch (Exception ex) { Logger.Warn("Folder scan failed: " + ex.Message); } });
                    await Task.Delay(60);
                    return _engine.GetStatus();
                }
            case "app.setSettingsDirty":
                Dispatcher.Invoke(() => _settingsDirty = (bool?)msg["dirty"] ?? false);
                return null;
            case "app.confirmClose":
                Dispatcher.Invoke(() => { Hide(); });
                return null;
            case "app.login":
                return await DoLoginAsync(msg);
            case "app.loginSession":
                return await DoLoginSessionAsync(msg);
            case "app.logout":
                _mega.Logout();
                _db.ClearAuth();
                _db.AddActivity("info", "Signed out of MEGA");
                return _engine.GetStatus();
            case "app.checkUpdate":
                {
                    try
                    {
                        var force = (bool?)msg["force"] ?? false;
                        var up = await UpdateService.CheckAsync(force, _settings, _db);
                        return UpdateState(up);
                    }
                    catch (Exception ex)
                    {
                        return UpdateState(null, ex.Message);
                    }
                }
            case "app.applyUpdate":
                {
                    var up = UpdateService.Latest ?? UpdateService.Cached(_settings)
                        ?? await UpdateService.CheckAsync(true, _settings, _db);
                    if (up != null) await UpdateService.ApplyAsync(up);
                    return null;
                }
            case "app.openUrl":
                {
                    var uri = new Uri((string)msg["url"]!);
                    if (uri.Scheme != "https" || !(uri.Host == "mega.io" || uri.Host == "github.com")) throw new InvalidOperationException("Blocked URL.");
                    System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo(uri.ToString()) { UseShellExecute = true });
                    return null;
                }
            case "app.bin":
                {
                    var roots = _db.GetFolders().ToDictionary(f => f.Id, f => f.LocalPath);
                    var deleted = _db.ListAllFiles().Where(f => f.State == FileState.DeletedLocal)
                        .Select(f => new
                        {
                            id = f.Id,
                            path = f.RelPath,
                            name = Path.GetFileName(f.RelPath),
                            root = roots.TryGetValue(f.FolderId, out var rp) ? rp : "",
                            size = f.Size,
                            at = f.DeletedLocalUtc
                        }).ToArray();
                    return new { days = _settings.RecycleDays, files = deleted };
                }
            case "app.binDays":
                _settings.RecycleDays = (int)msg["days"]!; _db.SaveSettings(_settings); return null;
            case "app.binRestore":
            case "app.binPurge":
                Need();
                var ids = msg["ids"]!.Select(x => (long)x).ToArray();
                var restore = (string?)msg["type"] == "app.binRestore";
                var vs = new VersionService(_db, _mega, _settings);
                await Task.Run(() => { foreach (var i in ids) if (restore) vs.RestoreDeleted(i); else vs.Purge(i); });
                return null;
            case "app.listFiles":
                return ListFiles((long)msg["folderId"]!);
            case "app.listVersions":
                return ListVersions((long)msg["fileId"]!);
            case "app.folderVersions":
                return ListFolderVersions((long)msg["folderId"]!, (string?)msg["prefix"]);
            case "app.listEntries":
                return ListEntries((long)msg["folderId"]!, (string?)msg["prefix"]);
            case "app.folderDetails":
                return FolderDetails((long)msg["folderId"]!, (string?)msg["prefix"]);
            case "app.searchEntries":
                return SearchEntries((string?)msg["query"]);
            case "app.restoreFileAt":
                Need(); return await RestoreFileAtAsync(msg);
            case "app.restoreVersion":
                Need(); return await RestoreVersionAsync(msg);
            case "app.rewindToDate":
                Need(); return await RewindToDateAsync(msg);
            case "app.snapshotNow":
                Need(); await _engine.SnapshotNowAsync((long)msg["fileId"]!);
                return _engine.GetStatus();
            case "app.saveSettings":
                return SaveSettings(msg);
            case "app.exportDb":
                return await ExportDbAsync();
            case "app.importDb":
                return await ImportDbAsync();
            case "app.importNotice":
                {
                    var raw = _db.GetKv(DbTransfer.NoticeKey);
                    if (string.IsNullOrWhiteSpace(raw)) return null;
                    _db.DeleteKv(DbTransfer.NoticeKey);
                    return JObject.Parse(raw);
                }
            case "app.relocateFolder":
                return await RelocateFolderAsync((long)msg["id"]!);
            case "app.openPath":
                OpenPath((string?)msg["path"]);
                return null;
            case "app.getLogPath":
                return AppConfig.LogPath;
            case "app.log":
                Logger.Debug("UI: " + ((string?)msg["message"] ?? ""));
                return null;
            default:
                throw new InvalidOperationException($"Unknown command: {type}");
        }
    }

    private void Need() { if (!_mega.IsLoggedIn) throw new InvalidOperationException("Sign in to MEGA first."); }

    private async Task<object> ExportDbAsync()
    {
        string? picked = null;
        Dispatcher.Invoke(() =>
        {
            var dlg = new Microsoft.Win32.SaveFileDialog
            {
                Title = "Export MegaSyncUnlocked database",
                Filter = "MegaSyncUnlocked database (*.db)|*.db",
                DefaultExt = ".db",
                FileName = $"MegaSyncUnlocked-{DateTime.Now:yyyyMMdd-HHmm}.db",
                OverwritePrompt = true
            };
            if (dlg.ShowDialog(this) == true) picked = dlg.FileName;
        });
        if (string.IsNullOrWhiteSpace(picked)) return new { cancelled = true };

        var summary = await Task.Run(() => DbTransfer.Export(_db, picked!));
        _db.AddActivity("info", "Database exported", picked);
        Logger.Info($"Database exported to '{picked}'");
        return new { ok = true, path = picked, folders = summary.Folders, files = summary.Files, versions = summary.Versions };
    }

    private async Task<object> ImportDbAsync()
    {
        string? picked = null;
        Dispatcher.Invoke(() =>
        {
            var dlg = new Microsoft.Win32.OpenFileDialog
            {
                Title = "Import MegaSyncUnlocked database",
                Filter = "MegaSyncUnlocked database (*.db)|*.db|All files (*.*)|*.*",
                CheckFileExists = true
            };
            if (dlg.ShowDialog(this) == true) picked = dlg.FileName;
        });
        if (string.IsNullOrWhiteSpace(picked)) return new { cancelled = true };

        var summary = await Task.Run(() => DbTransfer.StageImport(picked!));

        var origin = string.IsNullOrWhiteSpace(summary.SourceMachine) ? "" : $" exported from {summary.SourceMachine}";
        var text =
            $"Import the database{origin}?\n\n" +
            $"It contains {summary.Folders} folder(s), {summary.Files} file(s) and {summary.Versions} version(s)." +
            (string.IsNullOrWhiteSpace(summary.Email) ? "" : $"\nMEGA account: {summary.Email}") +
            "\n\nThis REPLACES the backup list and history on this PC. A copy of the current database is saved first. " +
            "You will need to sign in to MEGA again, and MegaSyncUnlocked will restart now.";
        var answer = MessageBoxResult.No;
        Dispatcher.Invoke(() => answer = MessageBox.Show(this, text, "Import database", MessageBoxButton.YesNo, MessageBoxImage.Warning));
        if (answer != MessageBoxResult.Yes)
        {
            DbTransfer.CancelPending();
            return new { cancelled = true };
        }

        Logger.Info($"Database import staged from '{picked}'; restarting");
        _ = Dispatcher.BeginInvoke(new Action(() =>
        {
            if (Application.Current is App app) app.RestartApp();
        }), System.Windows.Threading.DispatcherPriority.Background);
        return new { ok = true, restarting = true };
    }

    private async Task<object?> RelocateFolderAsync(long id)
    {
        var folder = _db.GetFolder(id) ?? throw new InvalidOperationException("Folder not found.");
        var counts = _db.FolderCounts(id);

        string? picked = null;
        Dispatcher.Invoke(() =>
        {
            var dlg = new Microsoft.Win32.OpenFolderDialog { Title = $"Select the folder on this PC for \"{folder.LocalPath}\"" };
            if (dlg.ShowDialog(this) == true) picked = dlg.FolderName;
        });
        if (string.IsNullOrWhiteSpace(picked)) return new { cancelled = true };

        bool hasContent;
        try { hasContent = Directory.Exists(picked) && Directory.EnumerateFileSystemEntries(picked!).Any(); }
        catch { hasContent = false; }

        var download = false;
        if (!hasContent && counts.files > 0)
        {
            Need();
            var answer = MessageBoxResult.No;
            Dispatcher.Invoke(() => answer = MessageBox.Show(this,
                $"\"{picked}\" is empty.\n\nDownload the {counts.files} backed-up file(s) from MEGA into it, then start backing it up?\n\n" +
                "Large backups can take a long time. Progress appears in the Activity list.",
                "Relocate folder", MessageBoxButton.YesNo, MessageBoxImage.Question));
            if (answer != MessageBoxResult.Yes) return new { cancelled = true };
            download = true;
        }
        else if (hasContent && counts.files > 0)
        {
            var answer = MessageBoxResult.No;
            Dispatcher.Invoke(() => answer = MessageBox.Show(this,
                $"Link this backup to \"{picked}\"?\n\nFiles that exist in the backup but not in this folder are treated as deleted locally " +
                $"and kept in MEGA for {_settings.RecycleDays} day(s) before they are removed (see Recycle bin).",
                "Relocate folder", MessageBoxButton.YesNo, MessageBoxImage.Warning));
            if (answer != MessageBoxResult.Yes) return new { cancelled = true };
        }

        var target = picked!;
        if (download)
        {
            _ = Task.Run(async () =>
            {
                try
                {
                    await _engine.RelocateFolderAsync(id, target, true);
                    _bridge?.SendEvent("toast", new { message = "Download finished. Folder linked and backing up.", kind = "success" });
                }
                catch (Exception ex)
                {
                    Logger.Error("Relocate (download) failed", ex);
                    _db.AddActivity("error", "Relocate failed: " + ex.Message, target);
                    _bridge?.SendEvent("toast", new { message = ex.Message, kind = "error" });
                }
            });
            return new { ok = true, started = true, status = _engine.GetStatus() };
        }

        await _engine.RelocateFolderAsync(id, target, false);
        return new { ok = true, started = false, status = _engine.GetStatus() };
    }

    private object? PickFolder()
    {
        string? selected = null;
        Dispatcher.Invoke(() =>
        {
            var dlg = new Microsoft.Win32.OpenFolderDialog { Title = "Select a folder to back up" };
            if (dlg.ShowDialog(this) == true) selected = dlg.FolderName;
        });
        return selected;
    }

    private async Task<object> DoLoginAsync(JObject msg)
    {
        var email = ((string?)msg["email"] ?? "").Trim();
        var password = (string?)msg["password"] ?? "";
        if (string.IsNullOrWhiteSpace(email) || string.IsNullOrWhiteSpace(password)) throw new InvalidOperationException("Email and password are required.");
        Logger.Info("MEGA login attempt");
        _db.AddActivity("info", "Signing in to MEGA...");
        await Task.Run(() =>
        {
            var session = _mega.LoginAndGetSession(email, password);
            _db.SaveAuth(email, password, session);
        });
        try { _mega.RefreshQuota(); } catch { }
        _engine.NotifySignedIn();
        _db.AddActivity("info", "Signed in to MEGA");
        Logger.Info("MEGA login OK");
        return _engine.GetStatus();
    }

    private async Task<object> DoLoginSessionAsync(JObject msg)
    {
        var session = ((string?)msg["session"] ?? "").Trim();
        var email = ((string?)msg["email"] ?? "").Trim();
        if (string.IsNullOrWhiteSpace(session)) throw new InvalidOperationException("Session token is required.");
        Logger.Info("MEGA session login attempt");
        await Task.Run(() => _mega.LoginWithSession(session, string.IsNullOrWhiteSpace(email) ? null : email));
        _db.SaveAuth(string.IsNullOrWhiteSpace(email) ? null : email, null, session);
        _engine.NotifySignedIn();
        _db.AddActivity("info", "Signed in to MEGA (session)");
        return _engine.GetStatus();
    }

    private object ListFiles(long folderId)
    {
        var files = _db.ListFiles(folderId, 2000);
        return files.Select(f => new FileDto
        {
            Id = f.Id,
            RelPath = f.RelPath,
            State = f.State.ToString(),
            Size = f.Size,
            LastSnapshotUtc = f.LastSnapshotUtc?.ToString("o"),
            VersionCount = _db.CountVersions(f.Id),
            DeletedLocal = f.DeletedLocalUtc != null
        }).ToList();
    }

    private object ListVersions(long fileId)
    {
        return _db.ListVersions(fileId, 500).Select(v => new VersionDto
        {
            Id = v.Id,
            FileId = v.FileId,
            CreatedUtc = v.CreatedUtc.ToString("o"),
            Hash = v.Hash,
            Size = v.Size,
            Reason = v.Reason,
            IsDailyCheckpoint = v.IsDailyCheckpoint,
            RemotePath = v.RemotePath
        }).ToList();
    }

    private object FolderDetails(long folderId, string? prefix)
    {
        var d = _db.FolderDetails(folderId, prefix);
        return new { folders = d.folders, files = d.files, totalSize = d.totalSize };
    }

    private object ListEntries(long folderId, string? prefix)
    {
        var scope = VersionService.NormalizePrefix(prefix);
        var root = _db.GetFolders().FirstOrDefault(f => f.Id == folderId)?.LocalPath ?? "";
        var files = _db.ListFiles(folderId, 100000);
        var dirs = new Dictionary<string, (int Count, long Size, DateTime? Latest)>(StringComparer.OrdinalIgnoreCase);
        var direct = new List<FileRecord>();
        foreach (var f in files)
        {
            if (f.State == FileState.DeletedLocal || f.State == FileState.Ignored) continue;
            if (root.Length > 0 && SyncEngine.IsSelfPath(Path.Combine(root, f.RelPath))) continue;
            var rel = f.RelPath.Replace('\\', '/');
            if (scope.Length > 0)
            {
                if (!rel.StartsWith(scope + "/", StringComparison.OrdinalIgnoreCase)) continue;
                rel = rel[(scope.Length + 1)..];
            }
            var slash = rel.IndexOf('/');
            if (slash < 0)
            {
                if (rel.Length > 0) direct.Add(f);
                continue;
            }
            if (slash == 0) continue;
            var name = rel[..slash];
            dirs.TryGetValue(name, out var agg);
            var latest = f.LastSnapshotUtc;
            if (latest != null && (agg.Latest == null || latest > agg.Latest)) agg.Latest = latest;
            dirs[name] = (agg.Count + 1, agg.Size + f.Size, agg.Latest);
        }

        var folders = dirs
            .OrderBy(k => k.Key, StringComparer.OrdinalIgnoreCase)
            .Select(k => new
            {
                name = k.Key,
                prefix = (scope.Length > 0 ? scope + "/" : "") + k.Key,
                fileCount = k.Value.Count,
                size = k.Value.Size,
                lastSnapshotUtc = k.Value.Latest?.ToString("o")
            })
            .ToList();

        const int maxFiles = 1000;
        var fileRows = direct
            .OrderBy(f => f.RelPath, StringComparer.OrdinalIgnoreCase)
            .Take(maxFiles)
            .Select(f => new
            {
                fileId = f.Id,
                name = Path.GetFileName(f.RelPath),
                relPath = f.RelPath,
                prefix = scope,
                size = f.Size,
                state = f.State.ToString(),
                versionCount = _db.CountVersions(f.Id),
                lastSnapshotUtc = f.LastSnapshotUtc?.ToString("o")
            })
            .ToList();

        return new { folders, files = fileRows, fileTotal = direct.Count };
    }

    private object SearchEntries(string? query)
    {
        var q = (query ?? "").Trim().Replace('\\', '/');
        if (q.Length < 1) return new { folders = Array.Empty<object>(), files = Array.Empty<object>(), truncated = false };

        const int maxFolders = 160, maxFiles = 140;
        var allFolders = _db.GetFolders();
        var folderMap = new Dictionary<(long FolderId, string Prefix), (int Count, long Size)>();
        var fileHits = new List<(long FolderId, FileRecord File)>();
        var fileOverflow = false;

        foreach (var folder in allFolders)
        {
            var root = folder.LocalPath.Replace('\\', '/').TrimEnd('/');
            var folderFiles = _db.ListFiles(folder.Id, 100000)
                .Where(f => f.State != FileState.DeletedLocal)
                .ToList();

            if (root.IndexOf(q, StringComparison.OrdinalIgnoreCase) >= 0)
                folderMap[(folder.Id, "")] = (folderFiles.Count, folderFiles.Sum(f => f.Size));

            foreach (var file in folderFiles)
            {
                var rel = file.RelPath.Replace('\\', '/');
                var full = root.Length == 0 ? rel : $"{root}/{rel}";
                if (rel.IndexOf(q, StringComparison.OrdinalIgnoreCase) < 0
                    && full.IndexOf(q, StringComparison.OrdinalIgnoreCase) < 0) continue;

                if (fileHits.Count < maxFiles) fileHits.Add((folder.Id, file));
                else fileOverflow = true;

                var slash = rel.LastIndexOf('/');
                var dir = slash > 0 ? rel[..slash] : "";
                if (dir.Length > 0)
                {
                    var segs = dir.Split('/');
                    var acc = "";
                    for (var i = 0; i < segs.Length; i++)
                    {
                        acc = acc.Length == 0 ? segs[i] : acc + "/" + segs[i];
                        var hit = segs[i].Contains(q, StringComparison.OrdinalIgnoreCase)
                               || (root.Length > 0 && ($"{root}/{acc}").Contains(q, StringComparison.OrdinalIgnoreCase));
                        if (!hit) continue;
                        var key = (folder.Id, acc);
                        folderMap.TryGetValue(key, out var agg);
                        folderMap[key] = (agg.Count + 1, agg.Size + file.Size);
                    }
                }
            }
        }

        var folders = folderMap
            .Select(kv =>
            {
                var folder = allFolders.FirstOrDefault(f => f.Id == kv.Key.FolderId);
                var root = folder == null ? "" : folder.LocalPath.Replace('\\', '/').TrimEnd('/');
                return new
                {
                    kind = "folder",
                    folderId = kv.Key.FolderId,
                    prefix = kv.Key.Prefix,
                    name = kv.Key.Prefix.Length == 0
                        ? (folder?.LocalPath.TrimEnd('\\', '/') ?? root)
                        : kv.Key.Prefix.Split('/').Last(),
                    relPath = kv.Key.Prefix.Length == 0
                        ? (folder?.LocalPath.TrimEnd('\\', '/') ?? root)
                        : $"{root.Replace('/', '\\')}\\{kv.Key.Prefix.Replace('/', '\\')}",
                    folderPath = folder?.LocalPath ?? "",
                    fileCount = kv.Value.Count,
                    size = kv.Value.Size
                };
            })
            .OrderBy(x => x.relPath, StringComparer.OrdinalIgnoreCase)
            .Take(maxFolders)
            .ToList();

        var files = fileHits
            .OrderBy(x => x.File.RelPath, StringComparer.OrdinalIgnoreCase)
            .Take(maxFiles)
            .Select(x =>
            {
                var folder = allFolders.FirstOrDefault(f => f.Id == x.FolderId);
                var rel = x.File.RelPath.Replace('\\', '/');
                var slash = rel.LastIndexOf('/');
                return new
                {
                    kind = "file",
                    folderId = x.FolderId,
                    fileId = x.File.Id,
                    prefix = slash > 0 ? rel[..slash] : "",
                    name = slash >= 0 ? rel[(slash + 1)..] : rel,
                    relPath = folder == null ? rel : $"{folder.LocalPath.TrimEnd('\\', '/')}\\{rel.Replace('/', '\\')}",
                    folderPath = folder?.LocalPath ?? "",
                    size = x.File.Size,
                    versionCount = _db.CountVersions(x.File.Id),
                    lastSnapshotUtc = x.File.LastSnapshotUtc?.ToString("o")
                };
            })
            .ToList();

        var truncated = fileOverflow || folderMap.Count > folders.Count;
        return new { folders, files, truncated };
    }

    private async Task<object> RestoreFileAtAsync(JObject msg)
    {
        var fileId = (long)msg["fileId"]!;
        var file = _db.GetFileById(fileId) ?? throw new InvalidOperationException("File not found.");
        var dateStr = (string?)msg["targetUtc"];
        if (!DateTime.TryParse(dateStr, null, System.Globalization.DateTimeStyles.RoundtripKind, out var target))
            if (!DateTime.TryParse(dateStr, out target)) throw new InvalidOperationException("Invalid date/time.");
        target = DateTime.SpecifyKind(target, DateTimeKind.Utc);

        var version = _db.GetLatestVersionOnOrBefore(fileId, target)
            ?? throw new InvalidOperationException("No version exists on or before that date.");

        string? picked = null;
        Dispatcher.Invoke(() =>
        {
            var dlg = new Microsoft.Win32.SaveFileDialog
            {
                FileName = Path.GetFileName(file.RelPath),
                Title = $"Restore {Path.GetFileName(file.RelPath)} as..."
            };
            if (dlg.ShowDialog(this) == true) picked = dlg.FileName;
        });
        if (string.IsNullOrWhiteSpace(picked)) return new { cancelled = true };

        var svc = new VersionService(_db, _mega, _settings);
        await Task.Run(() => svc.RestoreVersion(version.Id, picked!));
        return new { ok = true, path = picked, versionId = version.Id };
    }

    private object ListFolderVersions(long folderId, string? prefix)
    {
        var scope = VersionService.NormalizePrefix(prefix);
        var files = _db.ListFiles(folderId, 100000);
        var result = new List<VersionDto>();
        foreach (var file in files)
        {
            var rel = file.RelPath.Replace('\\', '/');
            if (scope.Length > 0
                && !rel.Equals(scope, StringComparison.OrdinalIgnoreCase)
                && !rel.StartsWith(scope + "/", StringComparison.OrdinalIgnoreCase))
                continue;
            foreach (var v in _db.ListVersions(file.Id, 500))
                result.Add(new VersionDto
                {
                    Id = v.Id,
                    FileId = file.Id,
                    RelPath = file.RelPath,
                    CreatedUtc = v.CreatedUtc.ToString("o"),
                    Hash = v.Hash,
                    Size = v.Size,
                    Reason = v.Reason,
                    IsDailyCheckpoint = v.IsDailyCheckpoint,
                    RemotePath = v.RemotePath
                });
        }
        return result.OrderByDescending(v => v.CreatedUtc).Take(2000).ToList();
    }

    private async Task<object> RestoreVersionAsync(JObject msg)
    {
        var versionId = (long)msg["versionId"]!;
        var dest = (string?)msg["destinationPath"];
        if (string.IsNullOrWhiteSpace(dest))
        {
            string? picked = null;
            Dispatcher.Invoke(() =>
            {
                var v = _db.GetVersionById(versionId);
                var name = v == null ? "restored-file" : Path.GetFileName(v.RemotePath);
                var dlg = new Microsoft.Win32.SaveFileDialog { FileName = name, Title = "Restore version as..." };
                if (dlg.ShowDialog(this) == true) picked = dlg.FileName;
            });
            if (string.IsNullOrWhiteSpace(picked)) return new { cancelled = true };
            dest = picked;
        }
        var svc = new VersionService(_db, _mega, _settings);
        await Task.Run(() => svc.RestoreVersion(versionId, dest!));
        return new { ok = true, path = dest };
    }

    private async Task<object> RewindToDateAsync(JObject msg)
    {
        var folderId = (long)msg["folderId"]!;
        var dateStr = (string?)msg["targetUtc"];
        if (!DateTime.TryParse(dateStr, null, System.Globalization.DateTimeStyles.RoundtripKind, out var target))
            if (!DateTime.TryParse(dateStr, out target)) throw new InvalidOperationException("Invalid date/time.");
        target = DateTime.SpecifyKind(target, DateTimeKind.Utc);

        string? restoreRoot = (string?)msg["restoreRoot"];
        if (string.IsNullOrWhiteSpace(restoreRoot))
        {
            string? picked = null;
            Dispatcher.Invoke(() =>
            {
                var dlg = new Microsoft.Win32.OpenFolderDialog { Title = "Select folder to restore files into (safe copy)" };
                if (dlg.ShowDialog(this) == true) picked = dlg.FolderName;
            });
            if (string.IsNullOrWhiteSpace(picked)) return new { cancelled = true };
            restoreRoot = picked;
        }

        var folder = _db.GetFolders().Find(f => f.Id == folderId) ?? throw new InvalidOperationException("Folder not found.");
        var svc = new VersionService(_db, _mega, _settings);
        var prefix = VersionService.NormalizePrefix((string?)msg["prefix"]);
        int count = 0;
        await Task.Run(() => count = svc.RewindFolderToDate(folder, target, restoreRoot!, prefix));
        return new { ok = true, restored = count, restoreRoot };
    }

    private object SaveSettings(JObject msg)
    {
        var s = msg["settings"]?.ToObject<AppSettings>() ?? _settings;
        s.ExcludeFolders ??= AppSettings.DefaultExcludeFolders;
        s.ExcludePatterns ??= AppSettings.DefaultExcludePatterns;
        _settings.StartWithWindows = s.StartWithWindows;
        _settings.StartMinimized = s.StartMinimized;
        _settings.DebounceSeconds = Math.Clamp(s.DebounceSeconds, 5, 3600);
        _settings.SnapshotCooldownMinutes = Math.Clamp(s.SnapshotCooldownMinutes, 1, 1440);
        _settings.RecentVersionsPerDay = Math.Clamp(s.RecentVersionsPerDay, 1, 500);
        _settings.DailyRetentionDays = Math.Clamp(s.DailyRetentionDays, 1, 3650);
        _settings.MaxConcurrentUploads = Math.Clamp(s.MaxConcurrentUploads, 1, 16);
        _settings.KeepCurrentCopy = s.KeepCurrentCopy;
        _settings.RemoteRoot = string.IsNullOrWhiteSpace(s.RemoteRoot) ? "/Apps/MegaSyncUnlocked" : s.RemoteRoot.Trim();
        _settings.ExcludeFolders = s.ExcludeFolders;
        _settings.ExcludePatterns = s.ExcludePatterns;
        _settings.BackupExeDll = s.BackupExeDll;
        _settings.Paused = s.Paused;
        _db.SaveSettings(_settings);
        AppConfig.SaveSettings(_settings);
        _engine.SetMaxConcurrentUploads(_settings.MaxConcurrentUploads);
        _db.AddActivity("info", "Settings saved");
        Logger.Info("Settings saved");
        return _engine.GetStatus();
    }

    private void OpenPath(string? path)
    {
        if (string.IsNullOrWhiteSpace(path)) return;
        try { System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo { FileName = path, UseShellExecute = true }); } catch (Exception ex) { Logger.Warn("OpenPath failed: " + ex.Message); }
    }

    private void ToggleMaximize()
    {
        WindowState = WindowState == WindowState.Maximized ? WindowState.Normal : WindowState.Maximized;
        PostWindowState();
    }

    private void PostWindowState() => _bridge?.SendEvent("window.state", new { maximized = WindowState == WindowState.Maximized });

    private object UpdateState(UpdateInfo? up, string? error = null) => new
    {
        available = up != null,
        version = up?.Version,
        current = UpdateService.CurrentVersion,
        releaseUrl = up?.ReleaseUrl,
        installed = UpdateService.IsInstalled(),
        portable = !UpdateService.IsInstalled(),
        configured = UpdateService.IsConfigured,
        error
    };

    public void PostUpdate(UpdateInfo? up, string? error = null)
        => _bridge?.SendEvent("update", UpdateState(up, error));

    private void Window_StateChanged(object? sender, EventArgs e) => PostWindowState();

    private void Window_Closing(object? sender, System.ComponentModel.CancelEventArgs e)
    {
        if (_allowClose) return;
        e.Cancel = true;
        if (_settingsDirty && _ready && Web.CoreWebView2 != null)
        {
            try
            {
                _ = Web.CoreWebView2.ExecuteScriptAsync("window.__confirmUnsavedClose && window.__confirmUnsavedClose();");
                Logger.Debug("MainWindow close held for unsaved settings");
            }
            catch (Exception ex) { Logger.Debug("Close prompt failed: " + ex.Message); }
            return;
        }
        Hide();
        Logger.Debug("MainWindow hidden to tray");
    }

    public void ShowFromTray(string? page = null, string? action = null)
    {
        Show();
        if (WindowState == WindowState.Minimized) WindowState = WindowState.Normal;
        Activate();
        Topmost = true; Topmost = false; Focus();
        QueueWebRepaint();
        PostWindowState();
        if (!string.IsNullOrEmpty(page) || !string.IsNullOrEmpty(action))
            _bridge?.SendEvent("navigate", new { page, action });
    }

    private void BeginWindowDrag()
    {
        try
        {
            var handle = new WindowInteropHelper(this).Handle;
            ReleaseCapture();
            SendMessage(handle, WM_NCLBUTTONDOWN, (IntPtr)HTCAPTION, IntPtr.Zero);
        }
        catch (Exception ex) { Logger.Debug("BeginWindowDrag failed: " + ex.Message); }
    }

    protected override void OnSourceInitialized(EventArgs e)
    {
        base.OnSourceInitialized(e);
        var handle = new WindowInteropHelper(this).Handle;
        _windowHandle = handle;
        HwndSource.FromHwnd(handle)?.AddHook(WndProc);
        ApplyDwmFrame(handle);
        try
        {
            _mouseXHook = new MouseXButtonHook(
                hwnd => hwnd == _windowHandle || IsChild(_windowHandle, hwnd),
                dir => Dispatcher.BeginInvoke(() => OnMouseXButton(dir)));
        }
        catch (Exception ex) { Logger.Warn("Side-button hook unavailable: " + ex.Message); }
    }

    protected override void OnClosed(EventArgs e)
    {
        _mouseXHook?.Dispose();
        _mouseXHook = null;
        base.OnClosed(e);
    }

    private void OnMouseXButton(int dir)
    {
        if (!_ready || Web.CoreWebView2 == null) return;
        _bridge?.SendEvent("nav.history", new { dir });
    }

    private static void ApplyDwmFrame(IntPtr handle)
    {
        try
        {
            var dark = 1;
            DwmSetWindowAttribute(handle, 20, ref dark, sizeof(int));
            var round = 2;
            DwmSetWindowAttribute(handle, 33, ref round, sizeof(int));
            var border = AccentColorRef();
            DwmSetWindowAttribute(handle, 34, ref border, sizeof(int));
        }
        catch (Exception ex) { Logger.Debug("DWM frame setup failed: " + ex.Message); }
    }

    private static int AccentColorRef()
    {
        try
        {
            if (DwmGetColorizationColor(out var argb, out _) == 0 && (argb & 0x00FFFFFF) != 0)
                return (int)(((argb & 0x000000FF) << 16) | (argb & 0x0000FF00) | ((argb >> 16) & 0x000000FF));
        }
        catch { }
        return unchecked((int)0x004D47F2);
    }

    private static IntPtr WndProc(IntPtr hwnd, int msg, IntPtr wParam, IntPtr lParam, ref bool handled)
    {
        if (msg == WM_DWMCOLORIZATIONCOLORCHANGED)
        {
            ApplyDwmFrame(hwnd);
            return IntPtr.Zero;
        }
        if (msg == WM_GETMINMAXINFO)
        {
            var mmi = Marshal.PtrToStructure<MINMAXINFO>(lParam);
            var monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            if (monitor != IntPtr.Zero)
            {
                var monitorInfo = new MONITORINFO { cbSize = Marshal.SizeOf<MONITORINFO>() };
                if (GetMonitorInfo(monitor, ref monitorInfo))
                {
                    var work = monitorInfo.rcWork;
                    var monitorArea = monitorInfo.rcMonitor;
                    mmi.ptMaxPosition.x = Math.Abs(work.left - monitorArea.left);
                    mmi.ptMaxPosition.y = Math.Abs(work.top - monitorArea.top);
                    mmi.ptMaxSize.x = Math.Abs(work.right - work.left);
                    mmi.ptMaxSize.y = Math.Abs(work.bottom - work.top);
                }
            }
            Marshal.StructureToPtr(mmi, lParam, true);
            handled = true;
            return IntPtr.Zero;
        }
        return IntPtr.Zero;
    }

    private const int WM_NCLBUTTONDOWN = 0xA1;
    private const int HTCAPTION = 0x2;
    private const int WM_GETMINMAXINFO = 0x24;
    private const int WM_DWMCOLORIZATIONCOLORCHANGED = 0x0320;
    private const uint MONITOR_DEFAULTTONEAREST = 2;
    [DllImport("user32.dll")] private static extern bool ReleaseCapture();
    [DllImport("user32.dll")] private static extern IntPtr SendMessage(IntPtr hWnd, int msg, IntPtr wParam, IntPtr lParam);
    [DllImport("user32.dll")][return: MarshalAs(UnmanagedType.Bool)] private static extern bool IsChild(IntPtr hWndParent, IntPtr hWnd);
    [DllImport("user32.dll")] private static extern IntPtr MonitorFromWindow(IntPtr hwnd, uint dwFlags);
    [DllImport("user32.dll")] private static extern bool GetMonitorInfo(IntPtr hMonitor, ref MONITORINFO lpmi);
    [DllImport("dwmapi.dll")] private static extern int DwmSetWindowAttribute(IntPtr hwnd, int attr, ref int attrValue, int attrSize);
    [DllImport("dwmapi.dll")] private static extern int DwmGetColorizationColor(out uint colorization, out bool opaque);

    [StructLayout(LayoutKind.Sequential)] private struct POINT { public int x; public int y; }
    [StructLayout(LayoutKind.Sequential)] private struct MINMAXINFO { public POINT ptReserved; public POINT ptMaxSize; public POINT ptMaxPosition; public POINT ptMinTrackSize; public POINT ptMaxTrackSize; }
    [StructLayout(LayoutKind.Sequential)] private struct RECT { public int left; public int top; public int right; public int bottom; }
    [StructLayout(LayoutKind.Sequential)] private struct MONITORINFO { public int cbSize; public RECT rcMonitor; public RECT rcWork; public uint dwFlags; }
}