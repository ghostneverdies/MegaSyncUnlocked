using System;
using System.IO;
using System.Threading;
using System.Windows;
using System.Windows.Media.Imaging;
using H.NotifyIcon;
using MegaSyncVault.Core;
using MegaSyncVault.Frontend;

namespace MegaSyncVault;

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

    protected override void OnStartup(StartupEventArgs e)
    {
        base.OnStartup(e);
        bool createdNew;
        _mutex = new Mutex(true, "MegaSyncVault.SingleInstance", out createdNew);
        if (!createdNew)
        {
            MessageBox.Show("MegaSync Vault is already running.", "MegaSync Vault");
            Shutdown();
            return;
        }

        DispatcherUnhandledException += (_, ex) => { Logger.Error("UI dispatcher exception", ex.Exception); ex.Handled = true; };
        AppDomain.CurrentDomain.UnhandledException += (_, ex) => Logger.Error("Unhandled exception", ex.ExceptionObject as Exception);

        try
        {
            AppConfig.EnsureDirs();
            Logger.Info("App starting");
            _settings = AppConfig.LoadSettings();
            _db = new StateStore(AppConfig.DbPath);
            var dbSettings = _db.LoadSettings();
            if (dbSettings != null) _settings = dbSettings;
            _mega = new MegaStore();
            _engine = new SyncEngine(_db, _mega, _settings);

            _ = System.Threading.Tasks.Task.Run(() =>
            {
                try
                {
                    var auth = _db.LoadAuth();
                    if (!string.IsNullOrWhiteSpace(auth.session))
                    {
                        Logger.Info("Restoring MEGA session");
                        _mega.LoginWithSession(auth.session!, auth.email);
                        _db.AddActivity("info", "MEGA session restored", auth.email);
                        Logger.Info("MEGA session restored");
                    }
                }
                catch (Exception ex)
                {
                    Logger.Warn("Session restore failed: " + ex.Message);
                    _db.AddActivity("warn", "MEGA session restore failed: " + ex.Message);
                }
            });

            BridgeService.Prewarm();
            _main = new MainWindow(_db, _mega, _engine, _settings);
            _popup = new TrayPopupWindow(_db, _mega, _engine, _settings, () => _main.ShowFromTray());

            SetupTray();
            _engine.Start();

            if (!_settings.StartMinimized)
            {
                _main.ShowFromTray();
            }
            else
            {
                _main.Show();
                _main.Hide();
            }

            Logger.Info("App started");
        }
        catch (Exception ex)
        {
            Logger.Error("Startup failed", ex);
            MessageBox.Show("Startup failed: " + ex.Message, "MegaSync Vault", MessageBoxButton.OK, MessageBoxImage.Error);
            Shutdown();
        }
    }

    private void SetupTray()
    {
        _tray = new TaskbarIcon();
        _tray.ToolTipText = "MegaSync Vault";
        _tray.IconSource = LoadIcon("tray-idle.ico");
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
            string icon = status.Status == SyncStatus.Error ? "tray-error.ico" : full ? "tray-warning.ico" : Quota.LoggingIn ? "tray-sync.ico" : status.Status switch
            {
                SyncStatus.Error => "tray-error.ico",
                SyncStatus.Paused => "tray-paused.ico",
                SyncStatus.Syncing => "tray-sync.ico",
                _ => "tray-idle.ico"
            };
            _tray.IconSource = LoadIcon(icon);
            _tray.ToolTipText = $"MegaSync Vault - {status.StatusText}";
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

        menu.Items.Add(Mk("Open MegaSync Vault", "\uE8A7", "TrayMenuMuted", () => _main?.ShowFromTray()));
        menu.Items.Add(Mk("Pause / Resume sync", "\uE769", "TrayMenuMuted", () => { if (_settings != null && _engine != null) _engine.Pause(!_settings.Paused); }));
        menu.Items.Add(Mk("Open logs", "\uE9F9", "TrayMenuMuted", () => { try { System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo { FileName = AppConfig.LogDir, UseShellExecute = true }); } catch { } }));
        menu.Items.Add(new System.Windows.Controls.Separator { Style = (Style)Resources["TraySeparatorStyle"] });
        menu.Items.Add(Mk("Quit", "\uE711", "TrayMenuMuted", Quit));
        return menu;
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
        try { _engine?.Dispose(); } catch { }
        try { _tray?.Dispose(); } catch { }
        try { _main?.AllowClose(); _main?.Close(); } catch { }
        try { _popup?.Close(); } catch { }
        try { _mutex?.ReleaseMutex(); } catch { }
        Shutdown();
    }

    protected override void OnExit(ExitEventArgs e)
    {
        try { _engine?.Dispose(); } catch { }
        try { _tray?.Dispose(); } catch { }
        base.OnExit(e);
    }
}
