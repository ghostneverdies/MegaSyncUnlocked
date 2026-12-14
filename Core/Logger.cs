using System;
using System.IO;
using System.Text;

namespace MegaSyncUnlocked.Core;

public static class Logger
{
    private static readonly object _lock = new();
    private static string DebugPath => Path.Combine(Path.GetTempPath(), "megasyncunlocked_debug.txt");

    public static void Info(string msg) => Write("INFO", msg);
    public static void Warn(string msg) => Write("WARN", msg);
    public static void Error(string msg, Exception? ex = null) => Write("ERROR", msg + (ex == null ? "" : " :: " + ex));
    public static void Debug(string msg) => Write("DEBUG", msg);

    private static void Write(string level, string msg)
    {
        var line = $"{DateTime.Now:yyyy-MM-dd HH:mm:ss.fff} [{level}] {msg}{Environment.NewLine}";
        try
        {
            AppConfig.EnsureDirs();
            lock (_lock)
            {
                File.AppendAllText(AppConfig.LogPath, line, Encoding.UTF8);
                try
                {
                    File.AppendAllText(DebugPath, line, Encoding.UTF8);
                    TrimIfLarge(AppConfig.LogPath, 2_000_000);
                    TrimIfLarge(DebugPath, 5_000_000);
                }
                catch { }
            }
        }
        catch
        {
            try { lock (_lock) File.AppendAllText(DebugPath, line, Encoding.UTF8); } catch { }
        }
    }

    private static void TrimIfLarge(string path, long max)
    {
        try
        {
            var fi = new FileInfo(path);
            if (fi.Exists && fi.Length > max)
            {
                var bak = path + ".1";
                if (File.Exists(bak)) File.Delete(bak);
                File.Move(path, bak);
            }
        }
        catch { }
    }
}
