using System;
using System.IO;
using Microsoft.Win32;
using Newtonsoft.Json;

namespace MegaSyncUnlocked.Core;

public static class AppConfig
{
    // The pre-rebrand profile folder. Local settings, the backup index and the MEGA
    // session live here, so the first run of the renamed app copies them across once.
    private const string LegacyAppName = "MegaSyncVault";
    private static bool _migrationTried;

    public static string AppName => "MegaSyncUnlocked";
    public static string DataDir => Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), AppName);
    public static string DbPath => Path.Combine(DataDir, "state.db");
    public static string LogDir => Path.Combine(DataDir, "logs");
    public static string LogPath => Path.Combine(LogDir, "app.log");
    public static string SettingsPath => Path.Combine(DataDir, "settings.json");
    public static string UiDir => Path.Combine(AppContext.BaseDirectory, "ui");
    // WebView2 keeps profiles, caches and crash dumps here. %TEMP% is always writable even when
    // the app itself lives under Program Files and must not request elevated permissions.
    public static string WebView2Dir => Path.Combine(Path.GetTempPath(), AppName, "WebView2");

    public static void EnsureDirs()
    {
        MigrateLegacyProfile();
        Directory.CreateDirectory(DataDir);
        Directory.CreateDirectory(LogDir);
        Directory.CreateDirectory(WebView2Dir);
    }

    private static void MigrateLegacyProfile()
    {
        if (_migrationTried) return;
        _migrationTried = true;
        MigrateStartupEntry();
        try
        {
            var legacyDir = Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), LegacyAppName);
            var legacyDb = Path.Combine(legacyDir, "state.db");
            // Only run when there is real legacy data and no index in the new profile yet.
            if (!File.Exists(legacyDb) || File.Exists(DbPath)) return;

            // Legacy WebView2 caches lived in the profile folder; they are disposable and can be
            // hundreds of MB, so the migration carries settings/index/logs but never that cache.
            static bool Skip(string relative)
            {
                var first = relative.Split(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar)[0];
                return first.Equals("WebView2", StringComparison.OrdinalIgnoreCase);
            }

            foreach (var dir in Directory.GetDirectories(legacyDir, "*", SearchOption.AllDirectories))
            {
                var rel = Path.GetRelativePath(legacyDir, dir);
                if (Skip(rel)) continue;
                Directory.CreateDirectory(Path.Combine(DataDir, rel));
            }

            foreach (var file in Directory.GetFiles(legacyDir, "*", SearchOption.AllDirectories))
            {
                var rel = Path.GetRelativePath(legacyDir, file);
                if (Skip(rel)) continue;
                var dest = Path.Combine(DataDir, rel);
                Directory.CreateDirectory(Path.GetDirectoryName(dest)!);
                if (!File.Exists(dest)) File.Copy(file, dest);
            }
        }
        catch
        {
            // Best effort: a partial or locked legacy profile must never block startup.
        }
    }

    public static AppSettings LoadSettings()
    {
        try
        {
            if (File.Exists(SettingsPath))
                return JsonConvert.DeserializeObject<AppSettings>(File.ReadAllText(SettingsPath)) ?? new AppSettings();
        }
        catch { }
        return new AppSettings();
    }

    public static void SaveSettings(AppSettings settings)
    {
        EnsureDirs();
        var tmp = SettingsPath + ".tmp";
        File.WriteAllText(tmp, JsonConvert.SerializeObject(settings, Formatting.Indented));
        if (File.Exists(SettingsPath)) File.Replace(tmp, SettingsPath, null);
        else File.Move(tmp, SettingsPath);
        try { ApplyStartupSetting(settings.StartWithWindows); } catch (Exception ex) { Logger.Warn("Failed to apply startup setting: " + ex.Message); }
    }

    // Windows starts the old build with the old Run value. Carry that intent over to the
    // renamed executable so users who launched at login keep doing so after the rebrand.
    private static void MigrateStartupEntry()
    {
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(
                @"Software\Microsoft\Windows\CurrentVersion\Run", writable: true);
            if (key == null) return;
            if (key.GetValue(LegacyAppName) == null) return;
            key.DeleteValue(LegacyAppName, false);
            if (key.GetValue(AppName) != null) return;
            var exe = Environment.ProcessPath;
            if (!string.IsNullOrWhiteSpace(exe)) key.SetValue(AppName, "\"" + exe + "\"");
        }
        catch
        {
            // Registry access can be denied; a stale Run value must never block startup.
        }
    }

    /// <summary>True when a Run entry for this app exists (for example one created by the installer).</summary>
    public static bool IsStartupRegistered()
    {
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(@"Software\Microsoft\Windows\CurrentVersion\Run", writable: false);
            return key?.GetValue(AppName) != null;
        }
        catch { return false; }
    }

    public static void ApplyStartupSetting(bool enable)
    {
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(@"Software\Microsoft\Windows\CurrentVersion\Run", writable: true);
            if (key == null) return;
            if (enable)
            {
                var exe = Environment.ProcessPath ?? System.Diagnostics.Process.GetCurrentProcess().MainModule?.FileName;
                if (!string.IsNullOrWhiteSpace(exe))
                    key.SetValue(AppName, "\"" + exe + "\"");
            }
            else
            {
                key.DeleteValue(AppName, false);
            }
        }
        catch (Exception ex)
        {
            Logger.Warn("ApplyStartupSetting failed: " + ex.Message);
        }
    }
}
