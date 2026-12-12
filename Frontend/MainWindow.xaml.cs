using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Interop;
using MegaSyncVault.Core;
using Microsoft.Web.WebView2.Core;
using Newtonsoft.Json.Linq;

namespace MegaSyncVault.Frontend;

public partial class MainWindow : Window
{
    private readonly SyncEngine _engine;
    private readonly StateStore _db;
    private readonly MegaStore _mega;
    private readonly AppSettings _settings;
    private BridgeService? _bridge;
    private bool _ready;
    private bool _allowClose;

    public MainWindow(StateStore db, MegaStore mega, SyncEngine engine, AppSettings settings)
    {
        _db = db; _mega = mega; _engine = engine; _settings = settings;
        InitializeComponent();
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
                var res = MessageBox.Show(
                    "MegaSync Vault needs the Microsoft Edge WebView2 Runtime to display its interface.\n\nOpen the download page now?",
                    "WebView2 Runtime required",
                    MessageBoxButton.YesNo,
                    MessageBoxImage.Warning);
                if (res == MessageBoxResult.Yes)
                {
                    try { System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo { FileName = "https://developer.microsoft.com/microsoft-edge/webview2/", UseShellExecute = true }); } catch { }
                }
                App.Current.Shutdown();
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
            MessageBox.Show("Failed to initialize UI: " + ex.Message, "MegaSync Vault", MessageBoxButton.OK, MessageBoxImage.Error);
        }
    }

    private async Task<object?> HandleBridgeAsync(JObject msg)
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
                await _engine.ScanNowAsync();
                return _engine.GetStatus();
            case "app.login":
                return await DoLoginAsync(msg);
            case "app.loginSession":
                return await DoLoginSessionAsync(msg);
            case "app.logout":
                _mega.Logout();
                _db.ClearAuth();
                _db.AddActivity("info", "Signed out of MEGA");
                return _engine.GetStatus();
            case "app.bin":
                return new { days = _settings.RecycleDays, files = _db.ListAllFiles().Where(f => f.State == FileState.DeletedLocal).Select(f => new { id = f.Id, path = f.RelPath, at = f.DeletedLocalUtc }).ToArray() };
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
            case "app.restoreVersion":
                Need(); return await RestoreVersionAsync(msg);
            case "app.rewindToDate":
                Need(); return await RewindToDateAsync(msg);
            case "app.snapshotNow":
                Need(); await _engine.SnapshotNowAsync((long)msg["fileId"]!);
                return _engine.GetStatus();
            case "app.saveSettings":
                return SaveSettings(msg);
            case "app.openPath":
                OpenPath((string?)msg["path"]);
                return null;
            case "app.getLogPath":
                return AppConfig.LogPath;
            default:
                throw new InvalidOperationException($"Unknown command: {type}");
        }
    }

    private void Need() { if (!_mega.IsLoggedIn) throw new InvalidOperationException("Sign in to MEGA first."); }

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
        Logger.Info($"MEGA login attempt for {email}");
        _db.AddActivity("info", "Signing in to MEGA...");
        await Task.Run(() =>
        {
            var session = _mega.LoginAndGetSession(email, password);
            _db.SaveAuth(email, password, session);
        });
        try { _mega.RefreshQuota(); } catch { }
        _db.AddActivity("info", "Signed in to MEGA", email);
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
        _db.AddActivity("info", "Signed in to MEGA (session)", email);
        return _engine.GetStatus();
    }

    private object ListFiles(long folderId)
    {
        var files = _db.ListFiles(folderId, 2000);
        return files.Select(f => new FileDto {
            Id = f.Id, RelPath = f.RelPath, State = f.State.ToString(), Size = f.Size,
            LastSnapshotUtc = f.LastSnapshotUtc?.ToString("o"), VersionCount = _db.CountVersions(f.Id), DeletedLocal = f.DeletedLocalUtc != null
        }).ToList();
    }

    private object ListVersions(long fileId)
    {
        return _db.ListVersions(fileId, 500).Select(v => new VersionDto {
            Id=v.Id, CreatedUtc=v.CreatedUtc.ToString("o"), Hash=v.Hash, Size=v.Size, Reason=v.Reason, IsDailyCheckpoint=v.IsDailyCheckpoint, RemotePath=v.RemotePath
        }).ToList();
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
        int count = 0;
        await Task.Run(() => count = svc.RewindFolderToDate(folder, target, restoreRoot!));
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
        _settings.MaxConcurrentUploads = Math.Clamp(s.MaxConcurrentUploads, 1, 8);
        _settings.RemoteRoot = string.IsNullOrWhiteSpace(s.RemoteRoot) ? "/Apps/MegaSyncVault" : s.RemoteRoot.Trim();
        _settings.ExcludeFolders = s.ExcludeFolders;
        _settings.ExcludePatterns = s.ExcludePatterns;
        _settings.BackupExeDll = s.BackupExeDll;
        _settings.Paused = s.Paused;
        _db.SaveSettings(_settings);
        AppConfig.SaveSettings(_settings);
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

    private void Window_StateChanged(object? sender, EventArgs e) => PostWindowState();

    private void Window_Closing(object? sender, System.ComponentModel.CancelEventArgs e)
    {
        if (_allowClose) return;
        e.Cancel = true;
        Hide();
        Logger.Debug("MainWindow hidden to tray");
    }

    public void ShowFromTray()
    {
        Show();
        if (WindowState == WindowState.Minimized) WindowState = WindowState.Normal;
        Activate();
        Topmost = true; Topmost = false; Focus();
        PostWindowState();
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
        HwndSource.FromHwnd(handle)?.AddHook(WndProc);
        var dark = 1;
        DwmSetWindowAttribute(handle, 20, ref dark, sizeof(int));
    }

    private static IntPtr WndProc(IntPtr hwnd, int msg, IntPtr wParam, IntPtr lParam, ref bool handled)
    {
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
    private const uint MONITOR_DEFAULTTONEAREST = 2;
    [DllImport("user32.dll")] private static extern bool ReleaseCapture();
    [DllImport("user32.dll")] private static extern IntPtr SendMessage(IntPtr hWnd, int msg, IntPtr wParam, IntPtr lParam);
    [DllImport("user32.dll")] private static extern IntPtr MonitorFromWindow(IntPtr hwnd, uint dwFlags);
    [DllImport("user32.dll")] private static extern bool GetMonitorInfo(IntPtr hMonitor, ref MONITORINFO lpmi);
    [DllImport("dwmapi.dll")] private static extern int DwmSetWindowAttribute(IntPtr hwnd, int attr, ref int attrValue, int attrSize);

    [StructLayout(LayoutKind.Sequential)] private struct POINT { public int x; public int y; }
    [StructLayout(LayoutKind.Sequential)] private struct MINMAXINFO { public POINT ptReserved; public POINT ptMaxSize; public POINT ptMaxPosition; public POINT ptMinTrackSize; public POINT ptMaxTrackSize; }
    [StructLayout(LayoutKind.Sequential)] private struct RECT { public int left; public int top; public int right; public int bottom; }
    [StructLayout(LayoutKind.Sequential)] private struct MONITORINFO { public int cbSize; public RECT rcMonitor; public RECT rcWork; public uint dwFlags; }
}
