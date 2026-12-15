using System;
using System.Threading.Tasks;
using System.Windows;
using MegaSyncUnlocked.Core;
using Newtonsoft.Json.Linq;

namespace MegaSyncUnlocked.Frontend;

public partial class TrayPopupWindow : Window
{
    private readonly SyncEngine _engine;
    private readonly StateStore _db;
    private readonly MegaStore _mega;
    private readonly AppSettings _settings;
    private readonly Action<string?, string?> _openMain;
    private BridgeService? _bridge;
    private bool _ready;
    private readonly TaskCompletionSource<bool> _initialized = new(TaskCreationOptions.RunContinuationsAsynchronously);

    public TrayPopupWindow(StateStore db, MegaStore mega, SyncEngine engine, AppSettings settings, Action<string?, string?> openMain)
    {
        _db = db; _mega = mega; _engine = engine; _settings = settings; _openMain = openMain;
        InitializeComponent();
        SourceInitialized += (_, _) => { int round = 2; DwmSetWindowAttribute(new System.Windows.Interop.WindowInteropHelper(this).Handle, 33, ref round, 4); };
    }

    [System.Runtime.InteropServices.DllImport("dwmapi.dll")] private static extern int DwmSetWindowAttribute(IntPtr h, int a, ref int v, int s);

    private async void Window_Loaded(object sender, RoutedEventArgs e)
    {
        if (_ready) return;
        _ready = true;
        try
        {
            _bridge = new BridgeService(Web, HandleBridgeAsync);
            await _bridge.InitializeAsync("popup.html");
            Web.DefaultBackgroundColor = System.Drawing.Color.FromArgb(0x15, 0x16, 0x16);
            _engine.StatusChanged += () => _bridge?.SendEvent("status", PopupStatus());
            _bridge.SendEvent("status", PopupStatus());
            Logger.Info("TrayPopup WebView initialized");
        }
        catch (Exception ex)
        {
            Logger.Error("TrayPopup init failed", ex);
        }
        finally
        {
            _initialized.TrySetResult(true);
        }
    }

    /// <summary>
    /// Initializes the popup's WebView2 while it is parked off-screen. The window is hidden again
    /// as soon as the page is live, so the first real tray click paints immediately.
    /// </summary>
    public async Task WarmUpAsync()
    {
        if (_ready) { await _initialized.Task; return; }
        var oldLeft = Left;
        var oldTop = Top;
        var oldActivated = ShowActivated;
        try
        {
            ShowActivated = false;
            Left = SystemParameters.VirtualScreenLeft - Width - 200;
            Top = SystemParameters.VirtualScreenTop - Height - 200;
            Show();
            await Task.WhenAny(_initialized.Task, Task.Delay(15000));
        }
        catch (Exception ex)
        {
            Logger.Debug("TrayPopup warm-up failed: " + ex.Message);
        }
        finally
        {
            try { Hide(); } catch { }
            Left = oldLeft;
            Top = oldTop;
            ShowActivated = oldActivated;
        }
    }

    public void PositionNearTray()
    {
        var work = SystemParameters.WorkArea;
        Left = work.Right - Width - 10;
        Top = work.Bottom - Height - 10;
    }

    public void ShowPopup()
    {
        PositionNearTray();
        Show();
        Activate();
        _bridge?.SendEvent("status", PopupStatus());
    }

    // The tray surface never receives the account address; it is only shown in the main window.
    private StatusDto PopupStatus()
    {
        var status = _engine.GetStatus();
        status.AccountEmail = null;
        return status;
    }

    private void Window_Deactivated(object? sender, EventArgs e)
    {
        try { Hide(); } catch { }
    }

    private async Task<object?> HandleBridgeAsync(JObject msg)
    {
        var type = (string?)msg["type"] ?? "";
        switch (type)
        {
            case "app.getStatus": return PopupStatus();
            case "app.pause": _engine.Pause(true); return PopupStatus();
            case "app.resume": _engine.Pause(false); return PopupStatus();
            case "app.openMain":
                Dispatcher.Invoke(() => { Hide(); _openMain(null, null); });
                return null;
            case "app.openTransfers":
                Dispatcher.Invoke(() => { Hide(); _openMain("transfers", null); });
                return null;
            case "app.addBackup":
                Dispatcher.Invoke(() => { Hide(); _openMain("files", "addFolder"); });
                return null;
            case "app.quit":
                Dispatcher.Invoke(() => ((App)Application.Current).Quit());
                return null;
            case "app.openPath":
                var p = (string?)msg["path"];
                if (!string.IsNullOrWhiteSpace(p)) try { System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo { FileName = p, UseShellExecute = true }); } catch { }
                return null;
            case "app.log":
                Logger.Debug("Popup UI: " + ((string?)msg["message"] ?? ""));
                return null;
            default:
                throw new InvalidOperationException($"Unknown command: {type}");
        }
    }
}
