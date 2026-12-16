using System.IO;
using Microsoft.Data.Sqlite;
using Newtonsoft.Json.Linq;

namespace MegaSyncUnlocked.Core;

public sealed class DbSummary
{
    public int Folders { get; set; }
    public int Files { get; set; }
    public int Versions { get; set; }
    public string? Email { get; set; }
    public string? ExportedUtc { get; set; }
    public string? SourceMachine { get; set; }
}

/// <summary>
/// Moves the backup database between PCs.
/// Export writes a sanitized single-file snapshot (no password / session token).
/// Import validates a file, stages it, and swaps it in on the next start
/// (before the live database is opened), so nothing is replaced while in use.
/// </summary>
public static class DbTransfer
{
    public const string NoticeKey = "import_notice";
    private static string? _startupError;

    public static string PendingPath => Path.Combine(AppConfig.DataDir, "import.pending.db");
    public static string BackupDir => Path.Combine(AppConfig.DataDir, "backups");

    public static string? TakeStartupError()
    {
        var e = _startupError;
        _startupError = null;
        return e;
    }

    private static readonly Dictionary<string, string[]> RequiredColumns = new()
    {
        ["watched_folders"] = new[] { "id", "local_path", "remote_root", "enabled", "mode" },
        ["files"] = new[] { "id", "folder_id", "rel_path", "state", "size", "last_write_utc", "last_hash", "last_snapshot_hash", "last_snapshot_utc", "next_snapshot_allowed_utc", "pending_snapshot", "remote_current_node_id", "deleted_local_utc", "updated_utc" },
        ["versions"] = new[] { "id", "file_id", "created_utc", "hash", "size", "remote_node_id", "remote_path", "reason", "is_daily_checkpoint" },
        ["settings_kv"] = new[] { "key", "value" },
        ["auth"] = new[] { "id", "email", "password_protected", "session_protected" },
    };

    private static SqliteConnection OpenFile(string path)
    {
        var cs = new SqliteConnectionStringBuilder
        {
            DataSource = path,
            Mode = SqliteOpenMode.ReadWrite,
            Pooling = false
        }.ToString();
        var c = new SqliteConnection(cs);
        c.Open();
        return c;
    }

    private static void Exec(SqliteConnection c, string sql, params (string, object?)[] args)
    {
        using var cmd = c.CreateCommand();
        cmd.CommandText = sql;
        foreach (var (k, v) in args) cmd.Parameters.AddWithValue(k, v ?? DBNull.Value);
        cmd.ExecuteNonQuery();
    }

    private static object? Scalar(SqliteConnection c, string sql)
    {
        using var cmd = c.CreateCommand();
        cmd.CommandText = sql;
        var v = cmd.ExecuteScalar();
        return v is DBNull ? null : v;
    }

    private static string Esc(string path) => path.Replace("'", "''");

    private static void DeleteIfExists(string path)
    {
        try { if (File.Exists(path)) File.Delete(path); } catch { }
    }

    private static void CleanupDb(string path)
    {
        DeleteIfExists(path);
        DeleteIfExists(path + "-wal");
        DeleteIfExists(path + "-shm");
        DeleteIfExists(path + "-journal");
    }

    private static DbSummary Summarize(SqliteConnection c)
    {
        var s = new DbSummary
        {
            Folders = Convert.ToInt32(Scalar(c, "SELECT COUNT(*) FROM watched_folders") ?? 0),
            Files = Convert.ToInt32(Scalar(c, "SELECT COUNT(*) FROM files") ?? 0),
            Versions = Convert.ToInt32(Scalar(c, "SELECT COUNT(*) FROM versions") ?? 0),
            Email = Scalar(c, "SELECT email FROM auth WHERE id=1") as string
        };
        if (Scalar(c, "SELECT name FROM sqlite_master WHERE type='table' AND name='transfer_meta'") != null)
        {
            s.ExportedUtc = Scalar(c, "SELECT value FROM transfer_meta WHERE key='exported_utc'") as string;
            s.SourceMachine = Scalar(c, "SELECT value FROM transfer_meta WHERE key='source_machine'") as string;
        }
        return s;
    }

    private static void ValidateSchema(SqliteConnection c)
    {
        foreach (var (table, cols) in RequiredColumns)
        {
            var have = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = $"PRAGMA table_info('{table}')";
                using var r = cmd.ExecuteReader();
                while (r.Read()) have.Add(r.GetString(1));
            }
            if (have.Count == 0 || cols.Any(col => !have.Contains(col)))
                throw new InvalidOperationException("This file is not a MegaSyncUnlocked database (missing table or column: " + table + ").");
        }
    }

    // ---------------------------------------------------------------- export

    public static DbSummary Export(StateStore db, string destPath)
    {
        var full = Path.GetFullPath(destPath);
        if (string.Equals(full, Path.GetFullPath(AppConfig.DbPath), StringComparison.OrdinalIgnoreCase))
            throw new InvalidOperationException("Choose a location other than the live database file.");
        Directory.CreateDirectory(Path.GetDirectoryName(full)!);

        var tmp = full + ".tmp";
        CleanupDb(tmp);
        try
        {
            db.ExportSnapshot(tmp);
            DbSummary summary;
            using (var c = OpenFile(tmp))
            {
                // Secrets are protected with Windows DPAPI for this user/PC only, so they can't be
                // used elsewhere. Drop them: the file is safe to move around and you sign in again.
                Exec(c, "UPDATE auth SET password_protected=NULL, session_protected=NULL");
                Exec(c, "DELETE FROM jobs");
                Exec(c, "CREATE TABLE IF NOT EXISTS transfer_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL)");
                void Meta(string k, string v) => Exec(c, "INSERT OR REPLACE INTO transfer_meta(key,value) VALUES(@k,@v)", ("@k", k), ("@v", v));
                Meta("format", "1");
                Meta("exported_utc", DateTime.UtcNow.ToString("o"));
                Meta("source_machine", Environment.MachineName);
                Meta("app_version", UpdateService.CurrentVersion ?? "");
                Exec(c, "PRAGMA journal_mode=DELETE");
                summary = Summarize(c);
            }
            CleanupDbSidecars(tmp);
            File.Move(tmp, full, true);
            return summary;
        }
        catch
        {
            CleanupDb(tmp);
            throw;
        }
    }

    private static void CleanupDbSidecars(string path)
    {
        DeleteIfExists(path + "-wal");
        DeleteIfExists(path + "-shm");
        DeleteIfExists(path + "-journal");
    }

    // ---------------------------------------------------------------- import (stage)

    /// <summary>Validates <paramref name="sourcePath"/> and stages a clean copy for the next start.</summary>
    public static DbSummary StageImport(string sourcePath)
    {
        var src = Path.GetFullPath(sourcePath);
        if (!File.Exists(src)) throw new FileNotFoundException("The selected file was not found.");
        var live = Path.GetFullPath(AppConfig.DbPath);
        if (string.Equals(src, live, StringComparison.OrdinalIgnoreCase))
            throw new InvalidOperationException("That is this PC's live database. Pick an exported file.");

        Directory.CreateDirectory(AppConfig.DataDir);
        var work = Path.Combine(AppConfig.DataDir, "import.work.db");
        CleanupDb(work);
        File.Copy(src, work, true);
        if (File.Exists(src + "-wal")) File.Copy(src + "-wal", work + "-wal", true);

        try
        {
            DbSummary summary;
            using (var c = OpenFile(work))
            {
                var check = Scalar(c, "PRAGMA integrity_check") as string;
                if (!string.Equals(check, "ok", StringComparison.OrdinalIgnoreCase))
                    throw new InvalidOperationException("The database file is damaged (integrity check failed).");
                ValidateSchema(c);
                summary = Summarize(c);
                CleanupDb(PendingPath);
                Exec(c, $"VACUUM INTO '{Esc(PendingPath)}'");
            }
            return summary;
        }
        catch (SqliteException ex)
        {
            CleanupDb(PendingPath);
            throw new InvalidOperationException("That file is not a valid MegaSyncUnlocked database. (" + ex.Message + ")");
        }
        catch
        {
            CleanupDb(PendingPath);
            throw;
        }
        finally
        {
            CleanupDb(work);
        }
    }

    public static void CancelPending() => CleanupDb(PendingPath);

    // ---------------------------------------------------------------- import (apply at startup)

    private static bool HasContent(string path)
    {
        try { return Directory.Exists(path) && Directory.EnumerateFileSystemEntries(path).Any(); }
        catch { return false; }
    }

    private static void WaitUnlocked(string path, int seconds)
    {
        if (!File.Exists(path)) return;
        var until = DateTime.UtcNow.AddSeconds(seconds);
        while (true)
        {
            try
            {
                using var fs = new FileStream(path, FileMode.Open, FileAccess.ReadWrite, FileShare.None);
                return;
            }
            catch (IOException) when (DateTime.UtcNow < until) { Thread.Sleep(250); }
        }
    }

    /// <summary>Call once at startup, after AppConfig.EnsureDirs() and before the StateStore is created.</summary>
    public static void ApplyPendingImport()
    {
        if (!File.Exists(PendingPath)) return;
        try
        {
            Logger.Info("Applying staged database import");
            Directory.CreateDirectory(BackupDir);

            string? backup = null;
            if (File.Exists(AppConfig.DbPath))
            {
                WaitUnlocked(AppConfig.DbPath, 20);
                backup = Path.Combine(BackupDir, $"state-before-import-{DateTime.Now:yyyyMMdd-HHmmss}.db");
                try
                {
                    using var c = OpenFile(AppConfig.DbPath);
                    Exec(c, $"VACUUM INTO '{Esc(backup)}'");
                }
                catch (Exception ex)
                {
                    Logger.Warn("Backup via VACUUM failed, copying file instead: " + ex.Message);
                    try { File.Copy(AppConfig.DbPath, backup, true); }
                    catch (Exception ex2) { Logger.Warn("Backup copy failed: " + ex2.Message); backup = null; }
                }
                PruneBackups(5);

                CleanupDbSidecars(AppConfig.DbPath);
                File.Delete(AppConfig.DbPath);
            }
            CleanupDbSidecars(AppConfig.DbPath);
            File.Move(PendingPath, AppConfig.DbPath);

            PostProcess(backup);
            Logger.Info("Database import applied");
        }
        catch (Exception ex)
        {
            Logger.Error("Database import failed", ex);
            _startupError = ex.Message;
            CleanupDb(PendingPath);
        }
    }

    private static void PruneBackups(int keep)
    {
        try
        {
            var files = new DirectoryInfo(BackupDir).GetFiles("state-before-import-*.db")
                .OrderByDescending(f => f.CreationTimeUtc).Skip(keep);
            foreach (var f in files) { try { f.Delete(); } catch { } }
        }
        catch { }
    }

    private static void PostProcess(string? backup)
    {
        using var c = OpenFile(AppConfig.DbPath);

        Exec(c, "CREATE TABLE IF NOT EXISTS jobs(id INTEGER PRIMARY KEY AUTOINCREMENT, type TEXT NOT NULL, payload_json TEXT NOT NULL, state TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, next_run_utc TEXT NOT NULL, last_error TEXT)");
        Exec(c, "CREATE TABLE IF NOT EXISTS activity(id INTEGER PRIMARY KEY AUTOINCREMENT, time_utc TEXT NOT NULL, level TEXT NOT NULL, message TEXT NOT NULL, path TEXT)");

        // DPAPI blobs from another PC/user are useless here; the user signs in again.
        Exec(c, "UPDATE auth SET password_protected=NULL, session_protected=NULL");
        Exec(c, "DELETE FROM jobs");
        Exec(c, "UPDATE files SET state='Pending', pending_snapshot=1 WHERE state='Syncing'");

        // Folders that don't exist (or are empty) on this PC are detached, not scanned. Scanning an
        // empty/missing folder would mark every file "deleted locally" and the recycle-bin purge
        // would eventually remove them from MEGA. Detached folders stay browsable and restorable
        // and can be linked to a new location with "Relocate folder".
        var folders = new List<(long id, string path)>();
        using (var cmd = c.CreateCommand())
        {
            cmd.CommandText = "SELECT id, local_path FROM watched_folders";
            using var r = cmd.ExecuteReader();
            while (r.Read()) folders.Add((r.GetInt64(0), r.GetString(1)));
        }
        var detached = new List<string>();
        foreach (var (id, path) in folders)
        {
            var ok = HasContent(path);
            Exec(c, "UPDATE watched_folders SET enabled=@e WHERE id=@id", ("@e", ok ? 1 : 0), ("@id", id));
            if (!ok) detached.Add(path);
        }

        // Per-PC settings: don't inherit the other PC's autostart or cached update info.
        var json = Scalar(c, "SELECT value FROM settings_kv WHERE key='app_settings'") as string;
        if (!string.IsNullOrWhiteSpace(json))
        {
            try
            {
                var o = JObject.Parse(json);
                o["StartWithWindows"] = AppConfig.IsStartupRegistered();
                foreach (var k in new[] { "LastUpdateCheckUtc", "UpdateVersion", "UpdateReleaseUrl", "UpdateInstallerUrl", "UpdatePortableUrl" })
                    o[k] = JValue.CreateNull();
                Exec(c, "UPDATE settings_kv SET value=@v WHERE key='app_settings'", ("@v", o.ToString(Newtonsoft.Json.Formatting.None)));
            }
            catch (Exception ex) { Logger.Warn("Settings cleanup after import failed: " + ex.Message); }
        }

        var summary = Summarize(c);
        var notice = new JObject
        {
            ["kind"] = "imported",
            ["email"] = summary.Email,
            ["sourceMachine"] = summary.SourceMachine,
            ["files"] = summary.Files,
            ["versions"] = summary.Versions,
            ["folders"] = summary.Folders,
            ["detached"] = new JArray(detached),
            ["backup"] = backup
        };
        Exec(c, "INSERT OR REPLACE INTO settings_kv(key,value) VALUES(@k,@v)", ("@k", NoticeKey), ("@v", notice.ToString(Newtonsoft.Json.Formatting.None)));
        Exec(c, "INSERT INTO activity(time_utc,level,message,path) VALUES(@t,'info',@m,NULL)",
            ("@t", DateTime.UtcNow.ToString("o")),
            ("@m", $"Database imported ({summary.Files} files, {summary.Versions} versions). Sign in to MEGA to continue."));
    }
}
