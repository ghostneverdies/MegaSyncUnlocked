using System;
using System.Threading.Tasks;
using System.Windows;
using MegaSyncVault.Core;
using Newtonsoft.Json.Linq;

namespace MegaSyncVault.Frontend;

public partial class TrayPopupWindow : Window
{
    private readonly SyncEngine _engine;
    private readonly StateStore _db;
    private readonly MegaStore _mega;
    private readonly AppSettings _settings;
    private readonly Action _openMain;
    private BridgeService? _bridge;
    private bool _ready;

    public TrayPopupWindow(StateStore db, MegaStore mega, SyncEngine engine, AppSettings settings, Action openMain)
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
            _engine.StatusChanged += () => _bridge?.SendEvent("status", _engine.GetStatus());
            _bridge.SendEvent("status", _engine.GetStatus());
            Logger.Info("TrayPopup WebView initialized");
        }
        catch (Exception ex)
        {
            Logger.Error("TrayPopup init failed", ex);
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
        _bridge?.SendEvent("status", _engine.GetStatus());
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
            case "app.getStatus": return _engine.GetStatus();
            case "app.pause": _engine.Pause(true); return _engine.GetStatus();
            case "app.resume": _engine.Pause(false); return _engine.GetStatus();
            case "app.openMain":
                Dispatcher.Invoke(() => { Hide(); _openMain(); });
                return null;
            case "app.quit":
                Dispatcher.Invoke(() => ((App)Application.Current).Quit());
                return null;
            case "app.openPath":
                var p = (string?)msg["path"];
                if (!string.IsNullOrWhiteSpace(p)) try { System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo { FileName = p, UseShellExecute = true }); } catch { }
                return null;
            default:
                throw new InvalidOperationException($"Unknown command: {type}");
        }
    }
}
