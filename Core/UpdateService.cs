using System.Diagnostics;
using System.IO;
using System.IO.Compression;
using System.Net.Http;
using System.Text.Json;
using System.Threading;

namespace MegaSyncUnlocked.Core;

public record UpdateInfo(string Version, string ReleaseUrl, string? InstallerUrl, string? PortableUrl);

public static class UpdateService
{
    /// <summary>Public repository whose GitHub release tags are the version source of truth.</summary>
    public const string RepoUrl = "https://github.com/ghostneverdies/MegaSyncUnlocked";

    public static readonly TimeSpan CheckInterval = TimeSpan.FromHours(12);
    private static readonly SemaphoreSlim _checkGate = new(1, 1);

    public static UpdateInfo? Latest { get; private set; }

    public static bool IsConfigured => TryGetRepoSlug(out _);

    public static string ReleasesUrl => IsConfigured
        ? RepoUrl.TrimEnd('/') + "/releases/latest"
        : RepoUrl;

    /// <summary>The running build version, normalized the same way as release tags (v1.0.0 -> 1.0.0).</summary>
    public static string CurrentVersion => NormalizeTag(
        typeof(UpdateService).Assembly.GetName().Version?.ToString(3) ?? "0.0.0");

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

    private static string NormalizeTag(string? tag)
    {
        var t = (tag ?? "").Trim();
        if (t.StartsWith("v", StringComparison.OrdinalIgnoreCase)) t = t[1..].Trim();
        return t;
    }

    private static System.Version? ParseVersion(string? text)
        => System.Version.TryParse(NormalizeTag(text), out var v) ? v : null;

    public static bool IsDue(DateTime? lastCheckUtc)
    {
        if (lastCheckUtc == null) return true;
        var last = lastCheckUtc.Value.Kind == DateTimeKind.Unspecified
            ? DateTime.SpecifyKind(lastCheckUtc.Value, DateTimeKind.Utc)
            : lastCheckUtc.Value.ToUniversalTime();
        var elapsed = DateTime.UtcNow - last;
        // A clock change or a future timestamp should not suppress checks indefinitely.
        return elapsed < TimeSpan.Zero || elapsed >= CheckInterval;
    }

    /// <summary>Rebuilds the last detected update from persisted settings without hitting the network.</summary>
    public static UpdateInfo? Cached(AppSettings? settings)
    {
        if (settings == null || string.IsNullOrWhiteSpace(settings.UpdateVersion)) return null;
        var cached = ParseVersion(settings.UpdateVersion);
        if (cached == null || cached <= ParseVersion(CurrentVersion)) return null;
        var info = new UpdateInfo(
            NormalizeTag(settings.UpdateVersion),
            string.IsNullOrWhiteSpace(settings.UpdateReleaseUrl) ? ReleasesUrl : settings.UpdateReleaseUrl!,
            settings.UpdateInstallerUrl,
            settings.UpdatePortableUrl);
        return Latest = info;
    }

    private static void Persist(AppSettings? settings, StateStore? db, UpdateInfo? info, bool markChecked)
    {
        if (settings == null) return;
        if (markChecked) settings.LastUpdateCheckUtc = DateTime.UtcNow;
        settings.UpdateVersion = info?.Version;
        settings.UpdateReleaseUrl = info?.ReleaseUrl;
        settings.UpdateInstallerUrl = info?.InstallerUrl;
        settings.UpdatePortableUrl = info?.PortableUrl;
        try { db?.SaveSettings(settings); } catch { }
        try { AppConfig.SaveSettings(settings); } catch { }
    }

    private static string? FindAsset(JsonElement release, Func<string, bool> nameMatches)
    {
        if (!release.TryGetProperty("assets", out var assets)) return null;
        foreach (var a in assets.EnumerateArray())
        {
            var name = a.TryGetProperty("name", out var n) ? (n.GetString() ?? "") : "";
            if (!nameMatches(name)) continue;
            if (a.TryGetProperty("browser_download_url", out var u)) return u.GetString();
        }
        return null;
    }

    /// <summary>
    /// Checks the latest GitHub release tag (e.g. v1.0.0) and returns update info only when it is newer
    /// than the running build. Automatic checks honour the persisted 12-hour interval; manual checks
    /// always hit GitHub.
    /// </summary>
    public static async Task<UpdateInfo?> CheckAsync(
        bool force = false, AppSettings? settings = null, StateStore? db = null)
    {
        await _checkGate.WaitAsync();
        try
        {
            if (!TryGetRepoSlug(out var repo))
                throw new InvalidOperationException("The update URL is not configured yet.");

            if (!force && settings != null && !IsDue(settings.LastUpdateCheckUtc))
                return Cached(settings);

            using var http = Http();
            using var doc = JsonDocument.Parse(
                await http.GetStringAsync($"https://api.github.com/repos/{repo}/releases/latest"));
            var r = doc.RootElement;

            var tag = NormalizeTag(r.TryGetProperty("tag_name", out var tagEl) ? tagEl.GetString() : null);
            var latest = ParseVersion(tag);
            var current = ParseVersion(CurrentVersion);
            if (latest == null || (current != null && latest <= current))
            {
                Latest = null;
                Persist(settings, db, null, markChecked: true);
                return null;
            }

            var releaseUrl = r.TryGetProperty("html_url", out var html) ? (html.GetString() ?? "") : "";
            if (string.IsNullOrWhiteSpace(releaseUrl)) releaseUrl = ReleasesUrl;

            var installer =
                FindAsset(r, n => n.EndsWith(".exe", StringComparison.OrdinalIgnoreCase)
                                  && (n.Contains("setup", StringComparison.OrdinalIgnoreCase)
                                      || n.Contains("installer", StringComparison.OrdinalIgnoreCase)));
            installer ??= FindAsset(r, n => n.EndsWith(".exe", StringComparison.OrdinalIgnoreCase)
                                            && n.StartsWith("MegaSyncUnlocked", StringComparison.OrdinalIgnoreCase));
            installer ??= FindAsset(r, n => n.EndsWith(".exe", StringComparison.OrdinalIgnoreCase));

            var portable =
                FindAsset(r, n => n.EndsWith(".zip", StringComparison.OrdinalIgnoreCase)
                                  && (n.Contains("portable", StringComparison.OrdinalIgnoreCase)
                                      || n.StartsWith("MegaSyncUnlocked", StringComparison.OrdinalIgnoreCase)));
            portable ??= FindAsset(r, n => n.EndsWith(".zip", StringComparison.OrdinalIgnoreCase));

            var info = new UpdateInfo(tag, releaseUrl, installer, portable);
            Persist(settings, db, info, markChecked: true);
            return Latest = info;
        }
        finally
        {
            _checkGate.Release();
        }
    }

    private static void OpenRelease(string url)
    {
        if (!Uri.TryCreate(url, UriKind.Absolute, out var release))
            throw new InvalidOperationException("The release URL is not configured yet.");
        Process.Start(new ProcessStartInfo(release.ToString()) { UseShellExecute = true });
    }

    private static string ScriptPath(string name)
    {
        var path = Path.Combine(AppContext.BaseDirectory, "Assets", name);
        if (File.Exists(path)) return path;
        return Path.Combine(AppContext.BaseDirectory, name);
    }

    /// <summary>
    /// Installed builds run the Inno Setup helper. Portable builds download the release ZIP, stage it
    /// in temp, and use a detached helper to copy the new files over the running copy after it exits.
    /// </summary>
    public static async Task ApplyAsync(UpdateInfo info)
    {
        if (IsInstalled()) await ApplyInstalledAsync(info);
        else await ApplyPortableAsync(info);
    }

    private static async Task ApplyInstalledAsync(UpdateInfo info)
    {
        if (string.IsNullOrWhiteSpace(info.InstallerUrl))
        {
            OpenRelease(info.ReleaseUrl);
            return;
        }

        var installerPath = Path.Combine(Path.GetTempPath(), "MegaSyncUnlocked-Setup-" + info.Version + ".exe");
        using (var http = Http())
        using (var fs = File.Create(installerPath))
        {
            await (await http.GetStreamAsync(info.InstallerUrl)).CopyToAsync(fs);
        }

        var script = ScriptPath("update.ps1");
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
        Shutdown();
    }

    private static async Task ApplyPortableAsync(UpdateInfo info)
    {
        if (string.IsNullOrWhiteSpace(info.PortableUrl))
        {
            OpenRelease(info.ReleaseUrl);
            return;
        }

        var root = Path.Combine(Path.GetTempPath(), "MegaSyncUnlocked-portable-" + info.Version);
        if (Directory.Exists(root)) Directory.Delete(root, recursive: true);
        Directory.CreateDirectory(root);
        var zipPath = Path.Combine(root, "portable.zip");

        using (var http = Http())
        using (var response = await http.GetAsync(info.PortableUrl))
        {
            response.EnsureSuccessStatusCode();
            using var fs = File.Create(zipPath);
            await response.Content.CopyToAsync(fs);
        }

        var unpacked = Path.Combine(root, "files");
        ZipFile.ExtractToDirectory(zipPath, unpacked, overwriteFiles: true);
        var source = Directory
            .EnumerateFiles(unpacked, "MegaSyncUnlocked.exe", SearchOption.AllDirectories)
            .OrderBy(p => p.Count(c => c == Path.DirectorySeparatorChar))
            .Select(Path.GetDirectoryName)
            .FirstOrDefault();
        if (string.IsNullOrWhiteSpace(source))
            throw new InvalidOperationException("The portable release does not contain MegaSyncUnlocked.exe.");

        var appPath = Environment.ProcessPath ?? Process.GetCurrentProcess().MainModule?.FileName ?? "";
        var destination = string.IsNullOrWhiteSpace(appPath)
            ? AppContext.BaseDirectory
            : Path.GetDirectoryName(appPath) ?? AppContext.BaseDirectory;
        var script = ScriptPath("update-portable.ps1");
        if (!File.Exists(script))
            throw new FileNotFoundException("The portable update helper script was not found.", script);

        var psi = new ProcessStartInfo("powershell.exe")
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            WindowStyle = ProcessWindowStyle.Hidden,
            Arguments = $"-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"{script}\" " +
                        $"-ProcessId {Environment.ProcessId} -Source \"{source}\" " +
                        $"-Destination \"{destination}\" -AppPath \"{Path.Combine(destination, "MegaSyncUnlocked.exe")}\" " +
                        $"-Cleanup \"{root}\""
        };
        Process.Start(psi);
        Shutdown();
    }

    private static void Shutdown()
    {
        var app = System.Windows.Application.Current;
        if (app == null) return;
        app.Dispatcher.Invoke(app.Shutdown);
    }
}
