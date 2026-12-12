using System;
using System.IO;
using Microsoft.Win32;
using Newtonsoft.Json;

namespace MegaSyncVault.Core;

public static class AppConfig
{
    public static string AppName => "MegaSyncVault";
    public static string DataDir => Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), AppName);
    public static string DbPath => Path.Combine(DataDir, "state.db");
    public static string LogDir => Path.Combine(DataDir, "logs");
    public static string LogPath => Path.Combine(LogDir, "app.log");
    public static string SettingsPath => Path.Combine(DataDir, "settings.json");
    public static string UiDir => Path.Combine(AppContext.BaseDirectory, "ui");

    public static void EnsureDirs()
    {
        Directory.CreateDirectory(DataDir);
        Directory.CreateDirectory(LogDir);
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
