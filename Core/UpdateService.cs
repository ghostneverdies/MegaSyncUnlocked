using System.Diagnostics;
using System.IO;
using System.Net.Http;
using System.Text.Json;

namespace MegaSyncUnlocked.Core;

public record UpdateInfo(string Version, string ReleaseUrl, string? InstallerUrl);

public static class UpdateService
{
    /// <summary>
    /// GitHub repository URL. Replace this placeholder once the repository exists,
    /// for example: "https://github.com/owner/MegaSyncUnlocked".
    /// </summary>
    public const string RepoUrl = "enter url here";

    public static UpdateInfo? Latest { get; private set; }

    public static bool IsConfigured => TryGetRepoSlug(out _);

    public static string ReleasesUrl => IsConfigured
        ? RepoUrl.TrimEnd('/') + "/releases/latest"
        : RepoUrl;

    /// <summary>
    /// Installed copies contain an install.mutex file next to the executable.
    /// Portable copies do not ship it, so their presence tells us apart.
    /// </summary>
    public static bool IsInstalled()
        => File.Exists(Path.Combine(AppContext.BaseDirectory, "install.mutex"));

    private static bool TryGetRepoSlug(out string slug)
    {
        slug = "";
        if (!Uri.TryCreate(RepoUrl, UriKind.Absolute, out var uri)) return false;
        if (!uri.Host.Equals("github.com", StringComparison.OrdinalIgnoreCase) &&
            !uri.Host.Equals("www.github.com", StringComparison.OrdinalIgnoreCase)) return false;
        var parts = uri.AbsolutePath.Trim('/').Split('/', StringSplitOptions.RemoveEmptyEntries);
        if (parts.Length < 2) return false;
        slug = parts[0] + "/" + parts[1];
        return true;
    }

    private static HttpClient Http()
    {
        var c = new HttpClient { Timeout = TimeSpan.FromMinutes(5) };
        c.DefaultRequestHeaders.UserAgent.ParseAdd("MegaSyncUnlocked-Updater");
        return c;
    }

    public static async Task<UpdateInfo?> CheckAsync()
    {
        if (!TryGetRepoSlug(out var repo))
            throw new InvalidOperationException("The update URL is not configured yet.");

        using var http = Http();
        using var doc = JsonDocument.Parse(await http.GetStringAsync($"https://api.github.com/repos/{repo}/releases/latest"));
        var r = doc.RootElement;
        var tag = r.GetProperty("tag_name").GetString()!.TrimStart('v', 'V');
        var current = typeof(UpdateService).Assembly.GetName().Version ?? new Version(0, 0);
        if (!Version.TryParse(tag, out var latest) || latest <= current) { Latest = null; return null; }

        string? installer = null;
        foreach (var a in r.GetProperty("assets").EnumerateArray())
        {
            var n = a.GetProperty("name").GetString() ?? "";
            if (n.EndsWith(".exe", StringComparison.OrdinalIgnoreCase))
            {
                installer = a.GetProperty("browser_download_url").GetString();
                break;
            }
        }
        return Latest = new UpdateInfo(tag, ReleasesUrl, installer);
    }

    /// <summary>
    /// Installed copies update in place through the Inno Setup installer using a detached
    /// PowerShell helper (the helper waits for us to exit, runs setup, then relaunches).
    /// Portable copies simply open the releases page in the default browser.
    /// </summary>
    public static async Task ApplyAsync(UpdateInfo info)
    {
        if (!IsInstalled() || string.IsNullOrWhiteSpace(info.InstallerUrl))
        {
            if (!Uri.TryCreate(info.ReleaseUrl, UriKind.Absolute, out var release))
                throw new InvalidOperationException("The release URL is not configured yet.");
            Process.Start(new ProcessStartInfo(release.ToString()) { UseShellExecute = true });
            return;
        }

        var installerPath = Path.Combine(Path.GetTempPath(), "MegaSyncUnlocked-Setup-" + info.Version + ".exe");
        using (var http = Http())
        using (var fs = File.Create(installerPath))
        {
            await (await http.GetStreamAsync(info.InstallerUrl)).CopyToAsync(fs);
        }

        var script = Path.Combine(AppContext.BaseDirectory, "Assets", "update.ps1");
        if (!File.Exists(script)) script = Path.Combine(AppContext.BaseDirectory, "update.ps1");
        if (!File.Exists(script))
            throw new FileNotFoundException("The update helper script was not found.", script);

        var appPath = Environment.ProcessPath ?? Process.GetCurrentProcess().MainModule?.FileName ?? "";
        var psi = new ProcessStartInfo("powershell.exe")
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            WindowStyle = ProcessWindowStyle.Hidden,
            Arguments = $"-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"{script}\" " +
                        $"-ProcessId {Environment.ProcessId} -Installer \"{installerPath}\" -AppPath \"{appPath}\""
        };
        Process.Start(psi);

        System.Windows.Application.Current.Dispatcher.Invoke(() => System.Windows.Application.Current.Shutdown());
    }
}
