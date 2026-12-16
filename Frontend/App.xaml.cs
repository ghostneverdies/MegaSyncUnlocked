using System.IO;
using System.Windows;
using System.Windows.Media.Imaging;
using System.Windows.Threading;
using H.NotifyIcon;
using MegaSyncUnlocked.Core;
using MegaSyncUnlocked.Frontend;

namespace MegaSyncUnlocked;

public partial class App : Application
{
    private Mutex? _mutex;
    private TaskbarIcon? _tray;
    private MainWindow? _main;
    private TrayPopupWindow? _popup;
    private StateStore? _db;
    private MegaStore? _mega;
    private SyncEngine? _engine;
    private AppSettings? _settings;
    private Wpf.Ui.Controls.SymbolIcon? _trayStatusIcon;
    private System.Windows.Controls.TextBlock? _trayStatusText;
    private DispatcherTimer? _updateTimer;
    private bool _startupDone;
    private bool _sessionShowPending;

    protected override void OnStartup(StartupEventArgs e)
    {
        base.OnStartup(e);
        WaitForPreviousInstance(e.Args);
        bool createdNew;
        _mutex = new Mutex(true, "MegaSyncUnlocked.SingleInstance", out createdNew);
        if (!createdNew)
        {
            MessageBox.Show("MegaSyncUnlocked is already running.", "MegaSyncUnlocked");
            Shutdown();
            return;
        }

        DispatcherUnhandledException += (_, ex) => { Logger.Error("UI dispatcher exception", ex.Exception); ex.Handled = true; };
        AppDomain.CurrentDomain.UnhandledException += (_, ex) => Logger.Error("Unhandled exception", ex.ExceptionObject as Exception);

        try
        {
            AppConfig.EnsureDirs();
            Logger.Info("App starting");
            DbTransfer.ApplyPendingImport();
            _settings = AppConfig.LoadSettings();
            _db = new StateStore(AppConfig.DbPath);
            var importError = DbTransfer.TakeStartupError();
            if (importError != null)
            {
                _db.AddActivity("error", "Database import failed: " + importError);
                _db.SetKv(DbTransfer.NoticeKey, new Newtonsoft.Json.Linq.JObject { ["kind"] = "failed", ["message"] = importError }.ToString(Newtonsoft.Json.Formatting.None));
            }
            var dbSettings = _db.LoadSettings();
            if (dbSettings != null) _settings = dbSettings;
            if (!_settings.StartWithWindows && AppConfig.IsStartupRegistered())
            {
                _settings.StartWithWindows = true;
                try { _db.SaveSettings(_settings); AppConfig.SaveSettings(_settings); } catch { }
            }
            _mega = new MegaStore();
            _engine = new SyncEngine(_db, _mega, _settings);
            _engine.SessionExpired += () => Dispatcher.BeginInvoke(new Action(ShowSessionExpired));

            _ = System.Threading.Tasks.Task.Run(() =>
            {
                try
                {
                    var auth = _db.LoadAuth();
                    if (!string.IsNullOrWhiteSpace(auth.session))
                    {
                        Logger.Info("Restoring MEGA session");
                        _mega.LoginWithSession(auth.session!, auth.email);
                        _db.AddActivity("info", "MEGA session restored");
                        Logger.Info("MEGA session restored");
                    }
                }
                catch (Exception ex)
                {
                    Logger.Warn("Session restore failed: " + ex.Message);
                    if (MegaStore.IsSessionError(ex)) _engine.OnSessionLost(ex.Message);
                    else _db.AddActivity("warn", "MEGA session restore failed: " + ex.Message);
                }
            });

            BridgeService.Prewarm();
            _main = new MainWindow(_db, _mega, _engine, _settings);

            if (!IsWebView2Available())
            {
                Logger.Warn("WebView2 Runtime not available");
                _main.Show();
                _main.ShowWebView2MissingDialog();
                return;
            }

            _popup = new TrayPopupWindow(_db, _mega, _engine, _settings, (page, action) => _main.ShowFromTray(page, action));
            _ = _popup.WarmUpAsync();

            SetupTray();
            _engine.Start();
            StartUpdateChecks();

            if (!_settings.StartMinimized)
            {
                _main.ShowFromTray();
            }
            else
            {
                _main.Show();
                _main.Hide();
            }

            _startupDone = true;
            if (_sessionShowPending) ShowSessionExpired();

            Logger.Info("App started");
        }
        catch (Exception ex)
        {
            Logger.Error("Startup failed", ex);
            MessageBox.Show("Startup failed: " + ex.Message, "MegaSyncUnlocked", MessageBoxButton.OK, MessageBoxImage.Error);
            Shutdown();
        }
    }

    private static void WaitForPreviousInstance(string[] args)
    {
        try
        {
            foreach (var a in args)
            {
                if (!a.StartsWith("--wait-pid=", StringComparison.OrdinalIgnoreCase)) continue;
                if (!int.TryParse(a.Substring("--wait-pid=".Length), out var pid)) continue;
                using var proc = System.Diagnostics.Process.GetProcessById(pid);
                proc.WaitForExit(30000);
            }
        }
        catch { }
    }

    /// <summary>Starts a fresh instance (which waits for this one to exit) and quits.</summary>
    public void RestartApp()
    {
        try
        {
            var exe = Environment.ProcessPath;
            if (!string.IsNullOrWhiteSpace(exe))
            {
                System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo
                {
                    FileName = exe,
                    Arguments = $"--wait-pid={Environment.ProcessId}",
                    UseShellExecute = false
                });
            }
        }
        catch (Exception ex) { Logger.Error("Restart failed", ex); }
        Quit();
    }

    /// <summary>MEGA session is gone: bring the app up on the sign-in page so backups can resume.</summary>
    private void ShowSessionExpired()
    {
        if (!_startupDone || _main == null) { _sessionShowPending = true; return; }
        _sessionShowPending = false;
        try { _main.ShowFromTray("account", "sessionExpired"); }
        catch (Exception ex) { Logger.Warn("ShowSessionExpired failed: " + ex.Message); }
    }

    private static bool IsWebView2Available()
    {
        try { return !string.IsNullOrWhiteSpace(Microsoft.Web.WebView2.Core.CoreWebView2Environment.GetAvailableBrowserVersionString()); }
        catch { return false; }
    }

    private void SetupTray()
    {
        _tray = new TaskbarIcon();
        _tray.ToolTipText = "MegaSyncUnlocked";
        _tray.IconSource = LoadIcon("app.ico");
        _tray.TrayLeftMouseUp += (_, _) => TogglePopup();
        _tray.ContextMenu = BuildTrayMenu();
        _tray.ForceCreate();

        if (_engine != null)
        {
            _engine.StatusChanged += () => Dispatcher.BeginInvoke(UpdateTrayStatus);
        }
        UpdateTrayStatus();
    }

    private void UpdateTrayStatus()
    {
        try
        {
            if (_tray == null || _engine == null) return;
            var status = _engine.GetStatus();
            bool full = Quota.Total > 0 && Quota.Used >= Quota.Total;

            var (symbol, color, text) = status.Status switch
            {
                SyncStatus.Error => (Wpf.Ui.Controls.SymbolRegular.ErrorCircle24, "#FF9A9A", status.StatusText),
                SyncStatus.Paused => (Wpf.Ui.Controls.SymbolRegular.Pause24, "#A8B3BE", status.StatusText),
                SyncStatus.Syncing => (Wpf.Ui.Controls.SymbolRegular.ArrowSync24, "#FF6B70", status.StatusText),
                _ => full
                    ? (Wpf.Ui.Controls.SymbolRegular.Warning24, "#F2C46D", "Storage full")
                    : (Wpf.Ui.Controls.SymbolRegular.Cloud24, "#7BD88F", status.StatusText)
            };

            if (_trayStatusIcon != null)
            {
                _trayStatusIcon.Symbol = symbol;
                _trayStatusIcon.Foreground = new System.Windows.Media.SolidColorBrush(
                    (System.Windows.Media.Color)System.Windows.Media.ColorConverter.ConvertFromString(color));
            }
            if (_trayStatusText != null) _trayStatusText.Text = text;

            _tray.ToolTipText = $"MegaSyncUnlocked - {status.StatusText}";
        }
        catch (Exception ex)
        {
            Logger.Warn("UpdateTrayStatus failed: " + ex.Message);
        }
    }

    private static BitmapSource LoadIcon(string fileName)
    {
        var path = Path.Combine(AppContext.BaseDirectory, "Assets", fileName);
        if (!File.Exists(path))
            path = Path.Combine(AppContext.BaseDirectory, "Frontend", "Assets", fileName);
        return BitmapFrame.Create(new Uri(path, UriKind.Absolute), BitmapCreateOptions.None, BitmapCacheOption.OnLoad);
    }

    private System.Windows.Controls.ContextMenu BuildTrayMenu()
    {
        var menu = new System.Windows.Controls.ContextMenu { Style = (Style)Resources["TrayMenuStyle"] };

        System.Windows.Controls.MenuItem Mk(string header, string glyph, string? glyphBrushKey, Action onClick)
        {
            var item = new System.Windows.Controls.MenuItem { Header = header, Style = (Style)Resources["TrayMenuItemStyle"] };
            var tb = new System.Windows.Controls.TextBlock { Text = glyph, FontFamily = (System.Windows.Media.FontFamily)Resources["IconFont"], FontSize = 14, Foreground = (System.Windows.Media.Brush)Resources[glyphBrushKey ?? "TrayMenuMuted"] };
            item.Icon = tb;
            item.Click += (_, _) => onClick();
            return item;
        }

        menu.Items.Add(BuildTrayStatusHeader());
        menu.Items.Add(new System.Windows.Controls.Separator { Style = (Style)Resources["TraySeparatorStyle"] });

        menu.Items.Add(Mk("Open MegaSyncUnlocked", "\uE8A7", "TrayMenuMuted", () => _main?.ShowFromTray()));
        menu.Items.Add(Mk("Pause / Resume sync", "\uE769", "TrayMenuMuted", () => { if (_settings != null && _engine != null) _engine.Pause(!_settings.Paused); }));
        menu.Items.Add(Mk("Open logs", "\uE9F9", "TrayMenuMuted", () => { try { System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo { FileName = AppConfig.LogDir, UseShellExecute = true }); } catch { } }));
        menu.Items.Add(Mk("Check for updates", "\uE895", "TrayMenuMuted", () => _ = CheckUpdatesFromTray()));
        menu.Items.Add(new System.Windows.Controls.Separator { Style = (Style)Resources["TraySeparatorStyle"] });
        menu.Items.Add(Mk("Quit", "\uE711", "TrayMenuMuted", Quit));
        return menu;
    }

    private System.Windows.FrameworkElement BuildTrayStatusHeader()
    {
        var icon = new System.Windows.Controls.Image
        {
            Source = LoadIcon("app.ico"),
            Width = 22,
            Height = 22,
            Stretch = System.Windows.Media.Stretch.Uniform,
            SnapsToDevicePixels = true,
            VerticalAlignment = System.Windows.VerticalAlignment.Center
        };

        _trayStatusIcon = new Wpf.Ui.Controls.SymbolIcon
        {
            Symbol = Wpf.Ui.Controls.SymbolRegular.Cloud24,
            FontSize = 15,
            VerticalAlignment = System.Windows.VerticalAlignment.Center
        };

        _trayStatusText = new System.Windows.Controls.TextBlock
        {
            Text = "Idle",
            FontSize = 12,
            Margin = new System.Windows.Thickness(6, 0, 0, 0),
            VerticalAlignment = System.Windows.VerticalAlignment.Center,
            Foreground = (System.Windows.Media.Brush)Resources["TrayMenuMuted"],
            TextTrimming = System.Windows.TextTrimming.CharacterEllipsis,
            MaxWidth = 220
        };

        var statusRow = new System.Windows.Controls.StackPanel { Orientation = System.Windows.Controls.Orientation.Horizontal, Margin = new System.Windows.Thickness(0, 3, 0, 0) };
        statusRow.Children.Add(_trayStatusIcon);
        statusRow.Children.Add(_trayStatusText);

        var textColumn = new System.Windows.Controls.StackPanel { Margin = new System.Windows.Thickness(10, 0, 0, 0), VerticalAlignment = System.Windows.VerticalAlignment.Center };
        textColumn.Children.Add(new System.Windows.Controls.TextBlock
        {
            Text = "MegaSyncUnlocked",
            FontSize = 13,
            FontWeight = System.Windows.FontWeights.SemiBold,
            Foreground = (System.Windows.Media.Brush)Resources["TrayMenuFg"]
        });
        textColumn.Children.Add(statusRow);

        var row = new System.Windows.Controls.StackPanel { Orientation = System.Windows.Controls.Orientation.Horizontal, VerticalAlignment = System.Windows.VerticalAlignment.Center };
        row.Children.Add(icon);
        row.Children.Add(textColumn);

        return new System.Windows.Controls.Border
        {
            Padding = new System.Windows.Thickness(10, 8, 10, 8),
            Child = row
        };
    }

    private void StartUpdateChecks()
    {
        _updateTimer?.Stop();
        _updateTimer = new DispatcherTimer { Interval = UpdateService.CheckInterval };
        _updateTimer.Tick += async (_, _) => await CheckUpdatesFromAppAsync(false);
        _updateTimer.Start();
        _ = CheckUpdatesFromAppAsync(false);
    }

    private async Task CheckUpdatesFromAppAsync(bool force)
    {
        try
        {
            var up = await Task.Run(() => UpdateService.CheckAsync(force, _settings, _db));
            _main?.PostUpdate(up);
        }
        catch (Exception ex)
        {
            Logger.Warn("Background update check failed: " + ex.Message);
            _main?.PostUpdate(null, ex.Message);
        }
    }

    private async Task CheckUpdatesFromTray()
    {
        try
        {
            var up = await Task.Run(() => UpdateService.CheckAsync(true, _settings, _db));
            _main?.PostUpdate(up);
            if (up == null)
            {
                MessageBox.Show("MegaSyncUnlocked is up to date.", "Updates");
                return;
            }

            var answer = MessageBox.Show(
                $"Version {up.Version} is available (installed: {UpdateService.CurrentVersion}).\nInstall it now?",
                "Update available", MessageBoxButton.YesNo, MessageBoxImage.Question);
            if (answer == MessageBoxResult.Yes) await UpdateService.ApplyAsync(up);
        }
        catch (InvalidOperationException ex) { MessageBox.Show(ex.Message, "Updates"); }
        catch (Exception ex) { Logger.Error("Update check failed", ex); MessageBox.Show("Could not check for updates.", "Updates"); }
    }

    private void TogglePopup()
    {
        try
        {
            if (_popup == null) return;
            if (_popup.IsVisible) { _popup.Hide(); return; }
            _popup.ShowPopup();
        }
        catch (Exception ex) { Logger.Error("TogglePopup failed", ex); }
    }

    public void Quit()
    {
        Logger.Info("Quit requested");
        _updateTimer?.Stop();
        try { _engine?.Dispose(); } catch { }
        try { _tray?.Dispose(); } catch { }
        try { _main?.AllowClose(); _main?.Close(); } catch { }
        try { _popup?.Close(); } catch { }
        try { _mutex?.ReleaseMutex(); } catch { }
        try { Microsoft.Data.Sqlite.SqliteConnection.ClearAllPools(); } catch { }
        Shutdown();
    }

    protected override void OnExit(ExitEventArgs e)
    {
        _updateTimer?.Stop();
        try { _engine?.Dispose(); } catch { }
        try { _tray?.Dispose(); } catch { }
        base.OnExit(e);
    }
}
