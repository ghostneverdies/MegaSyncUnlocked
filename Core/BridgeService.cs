using System;
using System.IO;
using System.Threading.Tasks;
using System.Windows;
using Microsoft.Web.WebView2.Core;
using Microsoft.Web.WebView2.Wpf;
using Newtonsoft.Json;
using Newtonsoft.Json.Linq;

namespace MegaSyncUnlocked.Core;

public sealed class BridgeService
{
    private readonly WebView2 _web;
    private readonly Func<JObject, Task<object?>> _handler;
    public BridgeService(WebView2 web, Func<JObject, Task<object?>> handler)
    {
        _web = web; _handler = handler;
    }

    private static Task<CoreWebView2Environment>? _envTask;
    public static Task<CoreWebView2Environment> SharedEnv() =>
        _envTask ??= CoreWebView2Environment.CreateAsync(null, AppConfig.WebView2Dir);
    public static void Prewarm() { try { _ = SharedEnv(); } catch { } }

    public async Task InitializeAsync(string pageName)
    {
        var env = await SharedEnv();
        await _web.EnsureCoreWebView2Async(env);
        _web.DefaultBackgroundColor = System.Drawing.Color.FromArgb(15, 17, 21);
        var core = _web.CoreWebView2;
        core.Settings.IsStatusBarEnabled = false;
        core.Settings.AreDefaultContextMenusEnabled = false;
        // Behave like a native app window, not a browser.
        core.Settings.AreDevToolsEnabled = false;
        core.Settings.AreBrowserAcceleratorKeysEnabled = false; // F5, Ctrl+R, F12, Ctrl+Shift+I, Ctrl+P, Alt+Left ...
        core.Settings.IsZoomControlEnabled = false;
        core.Settings.IsPinchZoomEnabled = false;
        core.Settings.IsSwipeNavigationEnabled = false;
        core.Settings.IsPasswordAutosaveEnabled = false;
        core.Settings.IsGeneralAutofillEnabled = false;
        core.Settings.IsBuiltInErrorPageEnabled = false;
        core.Settings.AreHostObjectsAllowed = false;
        core.PermissionRequested += (_, a) => a.State = CoreWebView2PermissionState.Deny;
        core.DownloadStarting += (_, a) => a.Cancel = true;
        var uiDir = AppConfig.UiDir;
        Directory.CreateDirectory(uiDir);
        core.SetVirtualHostNameToFolderMapping("app.local", uiDir, CoreWebView2HostResourceAccessKind.Allow);
        core.WebMessageReceived += Core_WebMessageReceived;
        // WebView2 can stay black until its host window is re-composed; nudge the layout once content is ready.
        core.NavigationCompleted += (_, _) => _web.Dispatcher.BeginInvoke(new Action(() =>
        {
            var w = _web.ActualWidth;
            if (w > 100)
            {
                _web.Width = w - 1;
                _web.UpdateLayout();
                _web.Width = double.NaN;
                _web.UpdateLayout();
            }
            var m = _web.Margin;
            _web.Margin = new System.Windows.Thickness(0, 0, 1, 0);
            _web.UpdateLayout();
            _web.Margin = m;
            _web.UpdateLayout();
        }), System.Windows.Threading.DispatcherPriority.Loaded);
        core.NavigationStarting += (_, args) =>
        {
            if (!args.Uri.StartsWith("https://app.local/", StringComparison.OrdinalIgnoreCase) && !args.Uri.Equals("about:blank", StringComparison.OrdinalIgnoreCase))
                args.Cancel = true;
        };
        core.NewWindowRequested += (_, args) => args.Handled = true;
        core.Navigate($"https://app.local/{pageName}");
        Logger.Debug($"WebView2 initialized for {pageName}");
    }

    private async void Core_WebMessageReceived(object? sender, CoreWebView2WebMessageReceivedEventArgs e)
    {
        string? id = null;
        string type = "";
        try
        {
            var json = e.WebMessageAsJson;
            var msg = JObject.Parse(json);
            id = (string?)msg["id"];
            type = (string?)msg["type"] ?? "";
            Logger.Debug($"Bridge recv type={type} id={id}");
            var result = await _handler(msg);
            if (id != null)
            {
                Post(new { id, ok = true, result });
            }
            else
            {
                // no id = fire-and-forget command; optionally still ack
            }
        }
        catch (Exception ex)
        {
            Logger.Error($"Bridge handler error type={type}", ex);
            if (id != null) Post(new { id, ok = false, error = ex.Message });
        }
    }

    public void Post(object payload)
    {
        try
        {
            var json = JsonConvert.SerializeObject(payload, new JsonSerializerSettings { ContractResolver = new Newtonsoft.Json.Serialization.CamelCasePropertyNamesContractResolver() });
            _web.Dispatcher.BeginInvoke(() => { if (_web.CoreWebView2 != null) _web.CoreWebView2.PostWebMessageAsJson(json); });
        }
        catch (Exception ex) { Logger.Warn("Bridge post failed: " + ex.Message); }
    }

    public void SendEvent(string type, object data)
    {
        Post(new { kind = "event", type, data });
    }
}
