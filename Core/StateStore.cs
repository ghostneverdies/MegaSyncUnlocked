using Microsoft.Data.Sqlite;
using Newtonsoft.Json;

namespace MegaSyncUnlocked.Core;

public sealed class StateStore
{
    private readonly string _cs;
    private readonly object _lock = new();

    public StateStore(string dbPath)
    {
        _cs = new SqliteConnectionStringBuilder { DataSource = dbPath }.ToString();
        Init();
    }

    private SqliteConnection Open()
    {
        var c = new SqliteConnection(_cs);
        c.Open();
        using (var cmd = c.CreateCommand()) { cmd.CommandText = "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;"; cmd.ExecuteNonQuery(); }
        return c;
    }

    private void Init()
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = @"
CREATE TABLE IF NOT EXISTS settings_kv(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS watched_folders(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  local_path TEXT NOT NULL UNIQUE,
  remote_root TEXT NOT NULL,
  enabled INTEGER NOT NULL DEFAULT 1,
  mode TEXT NOT NULL DEFAULT 'backup'
);
CREATE TABLE IF NOT EXISTS files(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  folder_id INTEGER NOT NULL,
  rel_path TEXT NOT NULL,
  state TEXT NOT NULL,
  size INTEGER NOT NULL DEFAULT 0,
  last_write_utc TEXT,
  last_hash TEXT,
  last_snapshot_hash TEXT,
  last_snapshot_utc TEXT,
  next_snapshot_allowed_utc TEXT,
  pending_snapshot INTEGER NOT NULL DEFAULT 0,
  remote_current_node_id TEXT,
  deleted_local_utc TEXT,
  updated_utc TEXT,
  UNIQUE(folder_id, rel_path),
  FOREIGN KEY(folder_id) REFERENCES watched_folders(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS versions(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  file_id INTEGER NOT NULL,
  created_utc TEXT NOT NULL,
  hash TEXT NOT NULL,
  size INTEGER NOT NULL,
  remote_node_id TEXT NOT NULL DEFAULT '',
  remote_path TEXT NOT NULL DEFAULT '',
  reason TEXT NOT NULL,
  is_daily_checkpoint INTEGER NOT NULL DEFAULT 0,
  FOREIGN KEY(file_id) REFERENCES files(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS jobs(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  type TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  state TEXT NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0,
  next_run_utc TEXT NOT NULL,
  last_error TEXT
);
CREATE TABLE IF NOT EXISTS activity(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  time_utc TEXT NOT NULL,
  level TEXT NOT NULL,
  message TEXT NOT NULL,
  path TEXT
);
CREATE TABLE IF NOT EXISTS auth(
  id INTEGER PRIMARY KEY CHECK(id=1),
  email TEXT,
  password_protected TEXT,
  session_protected TEXT
);
INSERT OR IGNORE INTO auth(id,email,password_protected,session_protected) VALUES(1,NULL,NULL,NULL);
";
                cmd.ExecuteNonQuery();
            }
    }

    public string? GetKv(string key)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "SELECT value FROM settings_kv WHERE key=@k";
                cmd.Parameters.AddWithValue("@k", key);
                return cmd.ExecuteScalar() as string;
            }
    }

    public void SetKv(string key, string value)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "INSERT INTO settings_kv(key,value) VALUES(@k,@v) ON CONFLICT(key) DO UPDATE SET value=@v";
                cmd.Parameters.AddWithValue("@k", key);
                cmd.Parameters.AddWithValue("@v", value);
                cmd.ExecuteNonQuery();
            }
    }

    public void DeleteKv(string key)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "DELETE FROM settings_kv WHERE key=@k";
                cmd.Parameters.AddWithValue("@k", key);
                cmd.ExecuteNonQuery();
            }
    }

    /// <summary>Writes a consistent single-file copy of the live database (safe while the app is running).</summary>
    public void ExportSnapshot(string destPath)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "VACUUM INTO '" + destPath.Replace("'", "''") + "'";
                cmd.ExecuteNonQuery();
            }
    }

    public WatchedFolder? GetFolder(long id) => GetFolders().FirstOrDefault(f => f.Id == id);

    /// <summary>Points a backed-up folder at a new local path and re-enables it. File history is kept.</summary>
    public void RelinkFolder(long id, string newPath)
    {
        lock (_lock)
            using (var c = Open())
            {
                using (var chk = c.CreateCommand())
                {
                    chk.CommandText = "SELECT COUNT(*) FROM watched_folders WHERE lower(local_path)=lower(@p) AND id<>@id";
                    chk.Parameters.AddWithValue("@p", newPath);
                    chk.Parameters.AddWithValue("@id", id);
                    if (Convert.ToInt32(chk.ExecuteScalar()) > 0)
                        throw new InvalidOperationException("That folder is already in your backup list.");
                }
                using var cmd = c.CreateCommand();
                cmd.CommandText = "UPDATE watched_folders SET local_path=@p, enabled=1 WHERE id=@id";
                cmd.Parameters.AddWithValue("@p", newPath);
                cmd.Parameters.AddWithValue("@id", id);
                cmd.ExecuteNonQuery();
            }
    }

    public AppSettings LoadSettings()
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "SELECT value FROM settings_kv WHERE key='app_settings'";
                var v = cmd.ExecuteScalar() as string;
                if (string.IsNullOrWhiteSpace(v)) return new AppSettings();
                return JsonConvert.DeserializeObject<AppSettings>(v) ?? new AppSettings();
            }
    }

    public void SaveSettings(AppSettings s)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "INSERT INTO settings_kv(key,value) VALUES('app_settings',@v) ON CONFLICT(key) DO UPDATE SET value=@v";
                cmd.Parameters.AddWithValue("@v", JsonConvert.SerializeObject(s));
                cmd.ExecuteNonQuery();
            }
    }

    public void SaveAuth(string? email, string? passwordPlain, string? sessionPlain)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "UPDATE auth SET email=@e, password_protected=@p, session_protected=@s WHERE id=1";
                cmd.Parameters.AddWithValue("@e", (object?)email ?? DBNull.Value);
                cmd.Parameters.AddWithValue("@p", (object?)(passwordPlain == null ? null : Dpapi.Protect(passwordPlain)) ?? DBNull.Value);
                cmd.Parameters.AddWithValue("@s", (object?)(sessionPlain == null ? null : Dpapi.Protect(sessionPlain)) ?? DBNull.Value);
                cmd.ExecuteNonQuery();
            }
    }

    public (string? email, string? password, string? session) LoadAuth()
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "SELECT email,password_protected,session_protected FROM auth WHERE id=1";
                using var r = cmd.ExecuteReader();
                if (!r.Read()) return (null, null, null);
                return (r.IsDBNull(0) ? null : r.GetString(0), Dpapi.Unprotect(r.IsDBNull(1) ? null : r.GetString(1)), Dpapi.Unprotect(r.IsDBNull(2) ? null : r.GetString(2)));
            }
    }

    public void ClearAuth()
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "UPDATE auth SET password_protected=NULL, session_protected=NULL WHERE id=1";
                cmd.ExecuteNonQuery();
            }
    }

    public List<WatchedFolder> GetFolders()
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "SELECT id,local_path,remote_root,enabled,mode FROM watched_folders ORDER BY id";
                using var r = cmd.ExecuteReader();
                var list = new List<WatchedFolder>();
                while (r.Read()) list.Add(new WatchedFolder { Id = r.GetInt64(0), LocalPath = r.GetString(1), RemoteRoot = r.GetString(2), Enabled = r.GetInt64(3) == 1, Mode = r.GetString(4) });
                return list;
            }
    }

    public WatchedFolder AddFolder(string localPath, string remoteRoot)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "INSERT OR IGNORE INTO watched_folders(local_path,remote_root,enabled,mode) VALUES(@p,@r,1,'backup'); SELECT id,local_path,remote_root,enabled,mode FROM watched_folders WHERE local_path=@p";
                cmd.Parameters.AddWithValue("@p", localPath);
                cmd.Parameters.AddWithValue("@r", remoteRoot);
                using var r = cmd.ExecuteReader();
                r.Read();
                return new WatchedFolder { Id = r.GetInt64(0), LocalPath = r.GetString(1), RemoteRoot = r.GetString(2), Enabled = r.GetInt64(3) == 1, Mode = r.GetString(4) };
            }
    }

    public void RemoveFolder(long id)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "DELETE FROM watched_folders WHERE id=@id";
                cmd.Parameters.AddWithValue("@id", id);
                cmd.ExecuteNonQuery();
            }
    }

    public void AddActivity(string level, string message, string? path = null)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "INSERT INTO activity(time_utc,level,message,path) VALUES(@t,@l,@m,@p); DELETE FROM activity WHERE id NOT IN (SELECT id FROM activity ORDER BY id DESC LIMIT 500);";
                cmd.Parameters.AddWithValue("@t", DateTime.UtcNow.ToString("o"));
                cmd.Parameters.AddWithValue("@l", level);
                cmd.Parameters.AddWithValue("@m", message);
                cmd.Parameters.AddWithValue("@p", (object?)path ?? DBNull.Value);
                cmd.ExecuteNonQuery();
            }
    }

    public List<ActivityItem> RecentActivity(int limit = 50)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "SELECT time_utc,level,message,path FROM activity ORDER BY id DESC LIMIT @n";
                cmd.Parameters.AddWithValue("@n", limit);
                using var r = cmd.ExecuteReader();
                var list = new List<ActivityItem>();
                while (r.Read()) list.Add(new ActivityItem { TimeUtc = r.GetString(0), Level = r.GetString(1), Message = r.GetString(2), Path = r.IsDBNull(3) ? null : r.GetString(3) });
                return list;
            }
    }

    public FileRecord? GetFile(long folderId, string relPath)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "SELECT * FROM files WHERE folder_id=@f AND rel_path=@p";
                cmd.Parameters.AddWithValue("@f", folderId);
                cmd.Parameters.AddWithValue("@p", relPath);
                using var r = cmd.ExecuteReader();
                if (!r.Read()) return null;
                return ReadFile(r);
            }
    }

    public FileRecord? GetFileById(long id)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "SELECT * FROM files WHERE id=@id";
                cmd.Parameters.AddWithValue("@id", id);
                using var r = cmd.ExecuteReader();
                if (!r.Read()) return null;
                return ReadFile(r);
            }
    }

    public List<FileRecord> ListFiles(long folderId, int limit = 500)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "SELECT * FROM files WHERE folder_id=@f ORDER BY rel_path LIMIT @n";
                cmd.Parameters.AddWithValue("@f", folderId);
                cmd.Parameters.AddWithValue("@n", limit);
                using var r = cmd.ExecuteReader();
                var list = new List<FileRecord>();
                while (r.Read()) list.Add(ReadFile(r));
                return list;
            }
    }

    public FileRecord UpsertFile(FileRecord f)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = @"
INSERT INTO files(folder_id,rel_path,state,size,last_write_utc,last_hash,last_snapshot_hash,last_snapshot_utc,next_snapshot_allowed_utc,pending_snapshot,remote_current_node_id,deleted_local_utc,updated_utc)
VALUES(@folder,@rel,@state,@size,@lw,@hash,@shash,@ssutc,@next,@pending,@remote,@del,@upd)
ON CONFLICT(folder_id,rel_path) DO UPDATE SET
 state=excluded.state,size=excluded.size,last_write_utc=excluded.last_write_utc,last_hash=excluded.last_hash,
 last_snapshot_hash=excluded.last_snapshot_hash,last_snapshot_utc=excluded.last_snapshot_utc,next_snapshot_allowed_utc=excluded.next_snapshot_allowed_utc,
 pending_snapshot=excluded.pending_snapshot,remote_current_node_id=excluded.remote_current_node_id,deleted_local_utc=excluded.deleted_local_utc,updated_utc=excluded.updated_utc;
SELECT * FROM files WHERE folder_id=@folder AND rel_path=@rel;";
                BindFile(cmd, f);
                using var r = cmd.ExecuteReader();
                r.Read();
                return ReadFile(r);
            }
    }

    /// <summary>Inserts/updates many file rows in a single transaction (used by folder scans).</summary>
    public void UpsertFilesBatch(IReadOnlyCollection<FileRecord> files)
    {
        if (files.Count == 0) return;
        lock (_lock)
            using (var c = Open())
            using (var tx = c.BeginTransaction())
            using (var cmd = c.CreateCommand())
            {
                cmd.Transaction = tx;
                cmd.CommandText = @"
INSERT INTO files(folder_id,rel_path,state,size,last_write_utc,last_hash,last_snapshot_hash,last_snapshot_utc,next_snapshot_allowed_utc,pending_snapshot,remote_current_node_id,deleted_local_utc,updated_utc)
VALUES(@folder,@rel,@state,@size,@lw,@hash,@shash,@ssutc,@next,@pending,@remote,@del,@upd)
ON CONFLICT(folder_id,rel_path) DO UPDATE SET
 state=excluded.state,size=excluded.size,last_write_utc=excluded.last_write_utc,last_hash=excluded.last_hash,
 last_snapshot_hash=excluded.last_snapshot_hash,last_snapshot_utc=excluded.last_snapshot_utc,next_snapshot_allowed_utc=excluded.next_snapshot_allowed_utc,
 pending_snapshot=excluded.pending_snapshot,remote_current_node_id=excluded.remote_current_node_id,deleted_local_utc=excluded.deleted_local_utc,updated_utc=excluded.updated_utc;";
                foreach (var f in files)
                {
                    cmd.Parameters.Clear();
                    BindFile(cmd, f);
                    cmd.ExecuteNonQuery();
                }
                tx.Commit();
            }
    }

    /// <summary>Adds the version and updates the file row in one transaction so a crash can't leave them out of step.</summary>
    public FileRecord RecordSnapshot(VersionRecord v, FileRecord f)
    {
        lock (_lock)
            using (var c = Open())
            using (var tx = c.BeginTransaction())
            {
                FileRecord saved;
                using (var cmd = c.CreateCommand())
                {
                    cmd.Transaction = tx;
                    cmd.CommandText = @"
INSERT INTO files(folder_id,rel_path,state,size,last_write_utc,last_hash,last_snapshot_hash,last_snapshot_utc,next_snapshot_allowed_utc,pending_snapshot,remote_current_node_id,deleted_local_utc,updated_utc)
VALUES(@folder,@rel,@state,@size,@lw,@hash,@shash,@ssutc,@next,@pending,@remote,@del,@upd)
ON CONFLICT(folder_id,rel_path) DO UPDATE SET
 state=excluded.state,size=excluded.size,last_write_utc=excluded.last_write_utc,last_hash=excluded.last_hash,
 last_snapshot_hash=excluded.last_snapshot_hash,last_snapshot_utc=excluded.last_snapshot_utc,next_snapshot_allowed_utc=excluded.next_snapshot_allowed_utc,
 pending_snapshot=excluded.pending_snapshot,remote_current_node_id=excluded.remote_current_node_id,deleted_local_utc=excluded.deleted_local_utc,updated_utc=excluded.updated_utc;
SELECT * FROM files WHERE folder_id=@folder AND rel_path=@rel;";
                    BindFile(cmd, f);
                    using var r = cmd.ExecuteReader();
                    r.Read();
                    saved = ReadFile(r);
                }
                using (var cmd = c.CreateCommand())
                {
                    cmd.Transaction = tx;
                    cmd.CommandText = @"INSERT INTO versions(file_id,created_utc,hash,size,remote_node_id,remote_path,reason,is_daily_checkpoint)
VALUES(@fid,@c,@h,@s,@nid,@rp,@reason,@daily)";
                    cmd.Parameters.AddWithValue("@fid", saved.Id);
                    cmd.Parameters.AddWithValue("@c", v.CreatedUtc.ToString("o"));
                    cmd.Parameters.AddWithValue("@h", v.Hash);
                    cmd.Parameters.AddWithValue("@s", v.Size);
                    cmd.Parameters.AddWithValue("@nid", v.RemoteNodeId);
                    cmd.Parameters.AddWithValue("@rp", v.RemotePath);
                    cmd.Parameters.AddWithValue("@reason", v.Reason);
                    cmd.Parameters.AddWithValue("@daily", v.IsDailyCheckpoint ? 1 : 0);
                    cmd.ExecuteNonQuery();
                }
                tx.Commit();
                return saved;
            }
    }

    /// <summary>Marks every tracked file under a removed/renamed directory as deleted locally (kept in MEGA).</summary>
    public int MarkDeletedByPrefix(long folderId, string relDir)
    {
        var dir = relDir.TrimEnd('\\', '/');
        if (dir.Length == 0) return 0;
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                var now = DateTime.UtcNow.ToString("o");
                cmd.CommandText = @"UPDATE files SET state=@s, deleted_local_utc=@d, updated_utc=@d
WHERE folder_id=@f AND state<>@s AND state<>'Ignored'
  AND (lower(substr(rel_path,1,@n)) = lower(@p1) OR lower(substr(rel_path,1,@n)) = lower(@p2))";
                cmd.Parameters.AddWithValue("@s", FileState.DeletedLocal.ToString());
                cmd.Parameters.AddWithValue("@d", now);
                cmd.Parameters.AddWithValue("@f", folderId);
                cmd.Parameters.AddWithValue("@n", dir.Length + 1);
                cmd.Parameters.AddWithValue("@p1", dir + "\\");
                cmd.Parameters.AddWithValue("@p2", dir + "/");
                return cmd.ExecuteNonQuery();
            }
    }

    public string? LoadAuthEmail()
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "SELECT email FROM auth WHERE id=1";
                return cmd.ExecuteScalar() as string;
            }
    }

    public void MarkDeleted(long fileId)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "UPDATE files SET state=@s, deleted_local_utc=@d, updated_utc=@u WHERE id=@id";
                cmd.Parameters.AddWithValue("@s", FileState.DeletedLocal.ToString());
                cmd.Parameters.AddWithValue("@d", DateTime.UtcNow.ToString("o"));
                cmd.Parameters.AddWithValue("@u", DateTime.UtcNow.ToString("o"));
                cmd.Parameters.AddWithValue("@id", fileId);
                cmd.ExecuteNonQuery();
            }
    }

    public void AddVersion(VersionRecord v)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = @"INSERT INTO versions(file_id,created_utc,hash,size,remote_node_id,remote_path,reason,is_daily_checkpoint)
VALUES(@fid,@c,@h,@s,@nid,@rp,@reason,@daily)";
                cmd.Parameters.AddWithValue("@fid", v.FileId);
                cmd.Parameters.AddWithValue("@c", v.CreatedUtc.ToString("o"));
                cmd.Parameters.AddWithValue("@h", v.Hash);
                cmd.Parameters.AddWithValue("@s", v.Size);
                cmd.Parameters.AddWithValue("@nid", v.RemoteNodeId);
                cmd.Parameters.AddWithValue("@rp", v.RemotePath);
                cmd.Parameters.AddWithValue("@reason", v.Reason);
                cmd.Parameters.AddWithValue("@daily", v.IsDailyCheckpoint ? 1 : 0);
                cmd.ExecuteNonQuery();
            }
    }

    public List<VersionRecord> ListVersions(long fileId, int limit = 200)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "SELECT id,file_id,created_utc,hash,size,remote_node_id,remote_path,reason,is_daily_checkpoint FROM versions WHERE file_id=@id ORDER BY created_utc DESC LIMIT @n";
                cmd.Parameters.AddWithValue("@id", fileId);
                cmd.Parameters.AddWithValue("@n", limit);
                using var r = cmd.ExecuteReader();
                var list = new List<VersionRecord>();
                while (r.Read()) list.Add(new VersionRecord
                {
                    Id = r.GetInt64(0),
                    FileId = r.GetInt64(1),
                    CreatedUtc = DateTime.Parse(r.GetString(2), null, System.Globalization.DateTimeStyles.RoundtripKind),
                    Hash = r.GetString(3),
                    Size = r.GetInt64(4),
                    RemoteNodeId = r.GetString(5),
                    RemotePath = r.GetString(6),
                    Reason = r.GetString(7),
                    IsDailyCheckpoint = r.GetInt64(8) == 1
                });
                return list;
            }
    }

    public VersionRecord? GetVersionById(long versionId)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "SELECT id,file_id,created_utc,hash,size,remote_node_id,remote_path,reason,is_daily_checkpoint FROM versions WHERE id=@id";
                cmd.Parameters.AddWithValue("@id", versionId);
                using var r = cmd.ExecuteReader();
                if (!r.Read()) return null;
                return new VersionRecord { Id = r.GetInt64(0), FileId = r.GetInt64(1), CreatedUtc = DateTime.Parse(r.GetString(2), null, System.Globalization.DateTimeStyles.RoundtripKind), Hash = r.GetString(3), Size = r.GetInt64(4), RemoteNodeId = r.GetString(5), RemotePath = r.GetString(6), Reason = r.GetString(7), IsDailyCheckpoint = r.GetInt64(8) == 1 };
            }
    }

    public VersionRecord? GetLatestVersionOnOrBefore(long fileId, DateTime utc)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "SELECT id,file_id,created_utc,hash,size,remote_node_id,remote_path,reason,is_daily_checkpoint FROM versions WHERE file_id=@id AND created_utc<=@t ORDER BY created_utc DESC LIMIT 1";
                cmd.Parameters.AddWithValue("@id", fileId);
                cmd.Parameters.AddWithValue("@t", utc.ToString("o"));
                using var r = cmd.ExecuteReader();
                if (!r.Read()) return null;
                return new VersionRecord { Id = r.GetInt64(0), FileId = r.GetInt64(1), CreatedUtc = DateTime.Parse(r.GetString(2), null, System.Globalization.DateTimeStyles.RoundtripKind), Hash = r.GetString(3), Size = r.GetInt64(4), RemoteNodeId = r.GetString(5), RemotePath = r.GetString(6), Reason = r.GetString(7), IsDailyCheckpoint = r.GetInt64(8) == 1 };
            }
    }

    public string? FolderLastSnapshot(long folderId)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "SELECT MAX(last_snapshot_utc) FROM files WHERE folder_id=@f";
                cmd.Parameters.AddWithValue("@f", folderId);
                return cmd.ExecuteScalar() as string;
            }
    }

    public DateTime? LastSnapshotOverall()
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "SELECT MAX(last_snapshot_utc) FROM files";
                var v = cmd.ExecuteScalar() as string;
                if (string.IsNullOrWhiteSpace(v)) return null;
                return DateTime.TryParse(v, null, System.Globalization.DateTimeStyles.RoundtripKind, out var d) ? d.ToUniversalTime() : null;
            }
    }

    public void RenameRemoteRoot(string oldRoot, string newRoot)
    {
        lock (_lock)
            using (var c = Open())
            {
                using (var cmd = c.CreateCommand())
                {
                    cmd.CommandText = "UPDATE watched_folders SET remote_root=@n WHERE lower(remote_root)=lower(@o)";
                    cmd.Parameters.AddWithValue("@n", newRoot);
                    cmd.Parameters.AddWithValue("@o", oldRoot);
                    cmd.ExecuteNonQuery();
                }
                using (var cmd = c.CreateCommand())
                {
                    cmd.CommandText = "UPDATE versions SET remote_path=@n || substr(remote_path, length(@o)+1) WHERE lower(substr(remote_path,1,length(@o)+1))=lower(@o || '/')";
                    cmd.Parameters.AddWithValue("@n", newRoot);
                    cmd.Parameters.AddWithValue("@o", oldRoot);
                    cmd.ExecuteNonQuery();
                }
            }
    }

    public (int files, int versions, long totalSize) FolderCounts(long folderId)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = @"SELECT
 (SELECT COUNT(*) FROM files WHERE folder_id=@f),
 (SELECT COUNT(*) FROM versions v JOIN files fl ON fl.id=v.file_id WHERE fl.folder_id=@f),
 (SELECT COALESCE(SUM(size),0) FROM files WHERE folder_id=@f AND state NOT IN ('DeletedLocal', 'Ignored'))";
                cmd.Parameters.AddWithValue("@f", folderId);
                using var r = cmd.ExecuteReader();
                if (!r.Read()) return (0, 0, 0);
                return (r.GetInt32(0), r.GetInt32(1), Convert.ToInt64(r[2]));
            }
    }

    public (int folders, int files, long totalSize) FolderDetails(long folderId, string? prefix)
    {
        var scope = (prefix ?? "").Replace('\\', '/').Trim('/');
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "SELECT rel_path, size, state FROM files WHERE folder_id=@f";
                cmd.Parameters.AddWithValue("@f", folderId);
                using var r = cmd.ExecuteReader();
                var dirs = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
                int files = 0; long total = 0;
                while (r.Read())
                {
                    var state = r.GetString(2);
                    if (state == nameof(FileState.DeletedLocal) || state == nameof(FileState.Ignored)) continue;
                    var rel = (r.GetString(0) ?? "").Replace('\\', '/');
                    string rest;
                    if (scope.Length == 0) rest = rel;
                    else if (rel.Equals(scope, StringComparison.OrdinalIgnoreCase)) continue;
                    else if (rel.StartsWith(scope + "/", StringComparison.OrdinalIgnoreCase)) rest = rel[(scope.Length + 1)..];
                    else continue;
                    if (rest.Length == 0) continue;
                    files++;
                    total += r.GetInt64(1);
                    var parts = rest.Split('/');
                    var acc = "";
                    for (int i = 0; i < parts.Length - 1; i++)
                    {
                        acc = acc.Length == 0 ? parts[i] : acc + "/" + parts[i];
                        dirs.Add(acc);
                    }
                }
                return (dirs.Count, files, total);
            }
    }

    public int CountVersions(long fileId)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "SELECT COUNT(*) FROM versions WHERE file_id=@id";
                cmd.Parameters.AddWithValue("@id", fileId);
                return Convert.ToInt32(cmd.ExecuteScalar());
            }
    }


    public void DeleteVersion(long versionId)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "DELETE FROM versions WHERE id=@id";
                cmd.Parameters.AddWithValue("@id", versionId);
                cmd.ExecuteNonQuery();
            }
    }

    public void DeleteFile(long id)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "DELETE FROM versions WHERE file_id=@id; DELETE FROM files WHERE id=@id";
                cmd.Parameters.AddWithValue("@id", id);
                cmd.ExecuteNonQuery();
            }
    }

    public List<FileRecord> ListAllFiles()
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "SELECT * FROM files ORDER BY rel_path";
                using var r = cmd.ExecuteReader();
                var list = new List<FileRecord>();
                while (r.Read()) list.Add(ReadFile(r));
                return list;
            }
    }

    public int CountPending()
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "SELECT COUNT(*) FROM files WHERE pending_snapshot=1 OR state IN ('Pending','Error')";
                return Convert.ToInt32(cmd.ExecuteScalar());
            }
    }

    public List<FileRecord> ListPendingDueFiles(DateTime utcNow)
    {
        lock (_lock)
            using (var c = Open())
            using (var cmd = c.CreateCommand())
            {
                cmd.CommandText = "SELECT * FROM files WHERE pending_snapshot=1";
                using var r = cmd.ExecuteReader();
                var list = new List<FileRecord>();
                while (r.Read()) list.Add(ReadFile(r));
                return list.Where(f => f.NextSnapshotAllowedUtc == null || f.NextSnapshotAllowedUtc <= utcNow).ToList();
            }
    }
    private static void BindFile(SqliteCommand cmd, FileRecord f)
    {
        cmd.Parameters.AddWithValue("@folder", f.FolderId);
        cmd.Parameters.AddWithValue("@rel", f.RelPath);
        cmd.Parameters.AddWithValue("@state", f.State.ToString());
        cmd.Parameters.AddWithValue("@size", f.Size);
        cmd.Parameters.AddWithValue("@lw", f.LastWriteUtcTicks == 0 ? DBNull.Value : new DateTime(f.LastWriteUtcTicks, DateTimeKind.Utc).ToString("o"));
        cmd.Parameters.AddWithValue("@hash", (object?)f.LastHash ?? DBNull.Value);
        cmd.Parameters.AddWithValue("@shash", (object?)f.LastSnapshotHash ?? DBNull.Value);
        cmd.Parameters.AddWithValue("@ssutc", f.LastSnapshotUtc == null ? DBNull.Value : f.LastSnapshotUtc.Value.ToString("o"));
        cmd.Parameters.AddWithValue("@next", f.NextSnapshotAllowedUtc == null ? DBNull.Value : f.NextSnapshotAllowedUtc.Value.ToString("o"));
        cmd.Parameters.AddWithValue("@pending", f.PendingSnapshot ? 1 : 0);
        cmd.Parameters.AddWithValue("@remote", (object?)f.RemoteCurrentNodeId ?? DBNull.Value);
        cmd.Parameters.AddWithValue("@del", f.DeletedLocalUtc == null ? DBNull.Value : f.DeletedLocalUtc.Value.ToString("o"));
        cmd.Parameters.AddWithValue("@upd", DateTime.UtcNow.ToString("o"));
    }

    private static FileRecord ReadFile(SqliteDataReader r)
    {
        DateTime? ParseDt(int i) => r.IsDBNull(i) ? null : DateTime.Parse(r.GetString(i), null, System.Globalization.DateTimeStyles.RoundtripKind);
        long ParseTicks(int i) => r.IsDBNull(i) ? 0 : DateTime.Parse(r.GetString(i), null, System.Globalization.DateTimeStyles.RoundtripKind).Ticks;
        return new FileRecord
        {
            Id = r.GetInt64(0),
            FolderId = r.GetInt64(1),
            RelPath = r.GetString(2),
            State = Enum.TryParse<FileState>(r.GetString(3), out var st) ? st : FileState.New,
            Size = r.GetInt64(4),
            LastWriteUtcTicks = ParseTicks(5),
            LastHash = r.IsDBNull(6) ? null : r.GetString(6),
            LastSnapshotHash = r.IsDBNull(7) ? null : r.GetString(7),
            LastSnapshotUtc = ParseDt(8),
            NextSnapshotAllowedUtc = ParseDt(9),
            PendingSnapshot = r.GetInt64(10) == 1,
            RemoteCurrentNodeId = r.IsDBNull(11) ? null : r.GetString(11),
            DeletedLocalUtc = ParseDt(12),
            UpdatedUtc = ParseDt(13)
        };
    }
}