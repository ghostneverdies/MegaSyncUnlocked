use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::Context;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::util::{normalize_rel, now_iso, parse_iso};

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

pub struct Db {
    conn: Mutex<Connection>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchedFolderRow {
    pub id: i64,
    pub local_path: String,
    pub remote_root: String,
    pub enabled: bool,
    pub mode: String,
    pub file_count: i64,
    pub version_count: i64,
    pub total_size: i64,
    pub last_snapshot_utc: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileRow {
    pub id: i64,
    pub folder_id: i64,
    pub rel_path: String,
    pub state: String,
    pub size: i64,
    pub last_write_utc: Option<String>,
    pub last_hash: Option<String>,
    pub last_snapshot_hash: Option<String>,
    pub last_snapshot_utc: Option<String>,
    pub next_snapshot_allowed_utc: Option<String>,
    pub pending_snapshot: bool,
    pub remote_current_node_id: Option<String>,
    pub deleted_local_utc: Option<String>,
    pub updated_utc: Option<String>,
    #[serde(default)]
    pub version_count: i64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionRow {
    pub id: i64,
    pub file_id: i64,
    pub created_utc: String,
    pub hash: String,
    pub size: i64,
    pub remote_node_id: String,
    pub remote_path: String,
    pub reason: String,
    pub is_daily_checkpoint: bool,
    #[serde(default)]
    pub rel_path: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityRow {
    pub time_utc: String,
    pub level: String,
    pub message: String,
    pub path: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SnapshotRecord {
    pub version: VersionRow,
    pub file: FileRow,
}

fn opt_string(row: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<Option<String>> {
    row.get(idx)
}

impl Db {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        let db = Self {
            conn: Mutex::new(conn),
        };
        db.init_schema()?;
        db.strip_verbatim_paths();
        Ok(db)
    }

    /// Older versions stored Windows "verbatim" paths (`\\?\C:\...`) from `canonicalize`. Store plain paths
    /// instead; UNC shares (`\\?\UNC\...`) are left alone.
    fn strip_verbatim_paths(&self) {
        let c = self.lock();
        let _ = c.execute(
            "UPDATE OR IGNORE watched_folders SET local_path = substr(local_path, 5) \
             WHERE substr(local_path, 1, 4) = ?1 AND substr(local_path, 1, 8) <> ?2",
            params!["\\\\?\\", "\\\\?\\UNC\\"],
        );
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn init_schema(&self) -> anyhow::Result<()> {
        let c = self.lock();
        c.execute_batch(
            r#"
            PRAGMA journal_mode=WAL;
            PRAGMA synchronous=NORMAL;
            PRAGMA foreign_keys=ON;
            PRAGMA busy_timeout=5000;
            CREATE TABLE IF NOT EXISTS settings_kv(key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS watched_folders(
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              local_path TEXT NOT NULL UNIQUE,
              remote_root TEXT NOT NULL,
              enabled INTEGER NOT NULL DEFAULT 1,
              mode TEXT NOT NULL DEFAULT 'backup');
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
              FOREIGN KEY(folder_id) REFERENCES watched_folders(id) ON DELETE CASCADE);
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
              FOREIGN KEY(file_id) REFERENCES files(id) ON DELETE CASCADE);
            CREATE TABLE IF NOT EXISTS jobs(
              id INTEGER PRIMARY KEY AUTOINCREMENT, type TEXT NOT NULL, payload_json TEXT NOT NULL,
              state TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0,
              next_run_utc TEXT NOT NULL, last_error TEXT);
            CREATE TABLE IF NOT EXISTS activity(
              id INTEGER PRIMARY KEY AUTOINCREMENT, time_utc TEXT NOT NULL, level TEXT NOT NULL,
              message TEXT NOT NULL, path TEXT);
            CREATE TABLE IF NOT EXISTS auth(
              id INTEGER PRIMARY KEY CHECK(id=1), email TEXT,
              password_protected TEXT, session_protected TEXT);
            INSERT OR IGNORE INTO auth(id,email,password_protected,session_protected) VALUES(1,NULL,NULL,NULL);
            CREATE INDEX IF NOT EXISTS idx_files_folder ON files(folder_id);
            CREATE INDEX IF NOT EXISTS idx_versions_file ON versions(file_id);
            "#,
        )?;
        Ok(())
    }

    pub fn get_kv(&self, key: &str) -> anyhow::Result<Option<String>> {
        let c = self.lock();
        c.query_row("SELECT value FROM settings_kv WHERE key=?1", [key], |r| r.get(0))
            .optional()
            .map_err(Into::into)
    }

    pub fn set_kv(&self, key: &str, value: &str) -> anyhow::Result<()> {
        let c = self.lock();
        c.execute(
            "INSERT INTO settings_kv(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn delete_kv(&self, key: &str) -> anyhow::Result<()> {
        let c = self.lock();
        c.execute("DELETE FROM settings_kv WHERE key=?1", [key])?;
        Ok(())
    }

    pub fn list_folders(&self) -> anyhow::Result<Vec<WatchedFolderRow>> {
        let c = self.lock();
        let mut stmt = c.prepare(
            "SELECT id, local_path, remote_root, enabled, mode FROM watched_folders ORDER BY local_path",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)? != 0,
                    r.get::<_, String>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        let mut out = Vec::new();
        for (id, local_path, remote_root, enabled, mode) in rows {
            let (file_count, version_count, total_size, last_snapshot_utc) =
                folder_stats(&c, id)?;
            out.push(WatchedFolderRow {
                id,
                local_path,
                remote_root,
                enabled,
                mode,
                file_count,
                version_count,
                total_size,
                last_snapshot_utc,
            });
        }
        Ok(out)
    }

    pub fn get_folder(&self, id: i64) -> anyhow::Result<Option<WatchedFolderRow>> {
        let c = self.lock();
        let row = c
            .query_row(
                "SELECT id, local_path, remote_root, enabled, mode FROM watched_folders WHERE id=?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)? != 0,
                        r.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((id, local_path, remote_root, enabled, mode)) = row else {
            return Ok(None);
        };
        let (file_count, version_count, total_size, last_snapshot_utc) = folder_stats(&c, id)?;
        Ok(Some(WatchedFolderRow {
            id,
            local_path,
            remote_root,
            enabled,
            mode,
            file_count,
            version_count,
            total_size,
            last_snapshot_utc,
        }))
    }

    pub fn add_folder(&self, local_path: &str, remote_root: &str) -> anyhow::Result<i64> {
        let c = self.lock();
        let local_path = crate::util::normalize_local_root(local_path);
        // Look up case-insensitively first: the UNIQUE constraint on local_path is case-sensitive,
        // so "C:\Docs" and "c:\docs" would otherwise become two rows for the same folder.
        if let Some(id) = c
            .query_row(
                "SELECT id FROM watched_folders WHERE lower(local_path)=lower(?1)",
                [&local_path],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        {
            return Ok(id);
        }
        c.execute(
            "INSERT INTO watched_folders(local_path,remote_root,enabled,mode) VALUES(?1,?2,1,'backup')",
            params![local_path, remote_root],
        )?;
        Ok(c.last_insert_rowid())
    }

    pub fn remove_folder(&self, id: i64) -> anyhow::Result<()> {
        let c = self.lock();
        c.execute("DELETE FROM watched_folders WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn set_folder_enabled(&self, id: i64, enabled: bool) -> anyhow::Result<()> {
        let c = self.lock();
        c.execute(
            "UPDATE watched_folders SET enabled=?2 WHERE id=?1",
            params![id, enabled as i64],
        )?;
        Ok(())
    }

    /// Points one backup folder at a different MEGA destination folder.
    pub fn set_folder_remote_root(&self, id: i64, remote_root: &str) -> anyhow::Result<()> {
        let c = self.lock();
        let changed = c.execute(
            "UPDATE watched_folders SET remote_root=?2 WHERE id=?1",
            params![id, remote_root],
        )?;
        if changed == 0 {
            anyhow::bail!("Folder not found");
        }
        Ok(())
    }

    pub fn relink_folder(&self, id: i64, new_path: &str) -> anyhow::Result<()> {
        let c = self.lock();
        let new_path = &crate::util::normalize_local_root(new_path);
        if let Some(other) = c
            .query_row(
                "SELECT id FROM watched_folders WHERE lower(local_path)=lower(?1) AND id<>?2",
                params![new_path, id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        {
            anyhow::bail!("Folder is already backed up (id {})", other);
        }
        c.execute(
            "UPDATE watched_folders SET local_path=?2, enabled=1 WHERE id=?1",
            params![id, new_path],
        )?;
        Ok(())
    }

    pub fn rename_remote_root(&self, old: &str, new: &str) -> anyhow::Result<()> {
        let old_trimmed = old.trim_end_matches('/');
        let new_trimmed = new.trim_end_matches('/');
        let prefix_len = old_trimmed.chars().count() as i64;
        let c = self.lock();
        c.execute(
            "UPDATE watched_folders SET remote_root=?2 WHERE lower(remote_root)=lower(?1)",
            params![old_trimmed, new_trimmed],
        )?;
        c.execute(
            "UPDATE versions SET remote_path=?2 || substr(remote_path, ?4) \
             WHERE lower(remote_path)=lower(?1) OR (lower(substr(remote_path,1,?3))=lower(?1) AND substr(remote_path,?4,1)='/')",
            params![old_trimmed, new_trimmed, prefix_len, prefix_len + 1],
        )?;
        Ok(())
    }

    pub fn add_activity(&self, level: &str, message: &str, path: Option<&str>) -> anyhow::Result<()> {
        let c = self.lock();
        c.execute(
            "INSERT INTO activity(time_utc,level,message,path) VALUES(?1,?2,?3,?4)",
            params![now_iso(), level, message, path],
        )?;
        c.execute(
            "DELETE FROM activity WHERE id NOT IN (SELECT id FROM activity ORDER BY id DESC LIMIT 500)",
            [],
        )?;
        Ok(())
    }

    pub fn recent_activity(&self, limit: usize) -> anyhow::Result<Vec<ActivityRow>> {
        let c = self.lock();
        let mut stmt = c.prepare(
            "SELECT time_utc, level, message, path FROM activity ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map([limit as i64], |r| {
                Ok(ActivityRow {
                    time_utc: r.get(0)?,
                    level: r.get(1)?,
                    message: r.get(2)?,
                    path: opt_string(r, 3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Every activity row, oldest first. Used at launch to copy the notifications and upload
    /// history into the history log before the in-app list is cleared.
    pub fn all_activity(&self) -> anyhow::Result<Vec<ActivityRow>> {
        let c = self.lock();
        let mut stmt =
            c.prepare("SELECT time_utc, level, message, path FROM activity ORDER BY id ASC")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(ActivityRow {
                    time_utc: r.get(0)?,
                    level: r.get(1)?,
                    message: r.get(2)?,
                    path: opt_string(r, 3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Removes all activity rows (notifications and upload history) and returns how many were
    /// removed.
    pub fn clear_activity(&self) -> anyhow::Result<usize> {
        let c = self.lock();
        let removed = c.execute("DELETE FROM activity", [])?;
        Ok(removed)
    }

    fn file_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<FileRow> {
        Ok(FileRow {
            id: r.get(0)?,
            folder_id: r.get(1)?,
            rel_path: r.get(2)?,
            state: r.get(3)?,
            size: r.get(4)?,
            last_write_utc: opt_string(r, 5)?,
            last_hash: opt_string(r, 6)?,
            last_snapshot_hash: opt_string(r, 7)?,
            last_snapshot_utc: opt_string(r, 8)?,
            next_snapshot_allowed_utc: opt_string(r, 9)?,
            pending_snapshot: r.get::<_, i64>(10)? != 0,
            remote_current_node_id: opt_string(r, 11)?,
            deleted_local_utc: opt_string(r, 12)?,
            updated_utc: opt_string(r, 13)?,
            version_count: 0,
        })
    }

    const FILE_COLUMNS: &'static str =
        "id, folder_id, rel_path, state, size, last_write_utc, last_hash, last_snapshot_hash, last_snapshot_utc, next_snapshot_allowed_utc, pending_snapshot, remote_current_node_id, deleted_local_utc, updated_utc";

    pub fn get_file(&self, id: i64) -> anyhow::Result<Option<FileRow>> {
        let c = self.lock();
        c.query_row(
            &format!("SELECT {} FROM files WHERE id=?1", Self::FILE_COLUMNS),
            [id],
            Self::file_from_row,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn get_file_by_rel(&self, folder_id: i64, rel: &str) -> anyhow::Result<Option<FileRow>> {
        let c = self.lock();
        c.query_row(
            &format!(
                "SELECT {} FROM files WHERE folder_id=?1 AND lower(rel_path)=lower(?2)",
                Self::FILE_COLUMNS
            ),
            params![folder_id, normalize_rel(rel)],
            Self::file_from_row,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn upsert_file(&self, file: &FileRow) -> anyhow::Result<i64> {
        let c = self.lock();
        upsert_file_inner(&c, file)
    }

    /// Changes only the stored path of a file row (case-only renames and detected renames), so
    /// the row keeps its id, version history and remote link instead of being re-created.
    pub fn rename_file_path(&self, id: i64, new_rel: &str) -> anyhow::Result<()> {
        let c = self.lock();
        let changed = c.execute(
            "UPDATE files SET rel_path=?2, updated_utc=?3 WHERE id=?1",
            params![id, normalize_rel(new_rel), now_iso()],
        )?;
        if changed == 0 {
            anyhow::bail!("File row {} not found", id);
        }
        Ok(())
    }

    /// Finds a recently deleted/moved-away file in the same folder with identical content
    /// (hash and size). Used to recognise a rename or move inside the folder.
    pub fn find_recent_deleted_by_hash(
        &self,
        folder_id: i64,
        hash: &str,
        size: i64,
        since_utc: &str,
    ) -> anyhow::Result<Option<FileRow>> {
        let c = self.lock();
        c.query_row(
            &format!(
                "SELECT {} FROM files WHERE folder_id=?1 AND state='DeletedLocal' \
                 AND lower(last_hash)=lower(?2) AND size=?3 AND deleted_local_utc>=?4 \
                 ORDER BY deleted_local_utc DESC LIMIT 1",
                Self::FILE_COLUMNS
            ),
            params![folder_id, hash, size, since_utc],
            Self::file_from_row,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn upsert_files_batch(&self, files: &[FileRow]) -> anyhow::Result<()> {
        let mut c = self.lock();
        let tx = c.transaction()?;
        for file in files {
            upsert_file_inner(&tx, file)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn deleted_before(&self, cutoff: &str, folder_id: i64) -> anyhow::Result<Vec<i64>> {
        let c = self.lock();
        let mut stmt = c.prepare(
            "SELECT id FROM files WHERE folder_id=?1 AND state='DeletedLocal' AND deleted_local_utc<?2",
        )?;
        let rows = stmt
            .query_map(params![folder_id, cutoff], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn list_folder_files(&self, folder_id: i64) -> anyhow::Result<Vec<FileRow>> {
        let c = self.lock();
        let mut stmt = c.prepare(&format!(
            "SELECT {} FROM files WHERE folder_id=?1 ORDER BY rel_path",
            Self::FILE_COLUMNS
        ))?;
        let rows = stmt
            .query_map([folder_id], Self::file_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        add_version_counts(&c, rows)
    }

    pub fn list_pending_due(&self, now: &str) -> anyhow::Result<Vec<FileRow>> {
        let c = self.lock();
        let mut stmt = c.prepare(&format!(
            "SELECT {} FROM files WHERE pending_snapshot=1 AND (next_snapshot_allowed_utc IS NULL OR next_snapshot_allowed_utc<=?1) ORDER BY id",
            Self::FILE_COLUMNS
        ))?;
        let rows = stmt
            .query_map([now], Self::file_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        add_version_counts(&c, rows)
    }

    pub fn count_pending(&self) -> anyhow::Result<i64> {
        let c = self.lock();
        c.query_row(
            "SELECT COUNT(*) FROM files WHERE pending_snapshot=1 OR state IN ('Pending','Error')",
            [],
            |r| r.get(0),
        )
        .map_err(Into::into)
    }

    pub fn mark_deleted(&self, id: i64) -> anyhow::Result<()> {
        let c = self.lock();
        c.execute(
            "UPDATE files SET state='DeletedLocal', pending_snapshot=0, deleted_local_utc=?2, updated_utc=?2 WHERE id=?1",
            params![id, now_iso()],
        )?;
        Ok(())
    }

    pub fn mark_deleted_by_prefix(&self, folder_id: i64, rel_dir: &str) -> anyhow::Result<i64> {
        let c = self.lock();
        let dir = normalize_rel(rel_dir);
        let pattern = format!("{}/%", escape_like(&dir.to_lowercase()));
        c.execute(
            "UPDATE files SET state='DeletedLocal', pending_snapshot=0, deleted_local_utc=?3, updated_utc=?3 \
             WHERE folder_id=?1 AND state NOT IN ('Ignored','DeletedLocal') AND lower(rel_path) LIKE ?2 ESCAPE '\\'",
            params![folder_id, pattern, now_iso()],
        )
        .map(|n| n as i64)
        .map_err(Into::into)
    }

    pub fn mark_ignored(&self, id: i64) -> anyhow::Result<()> {
        let c = self.lock();
        c.execute(
            "UPDATE files SET state='Ignored', pending_snapshot=0, updated_utc=?2 WHERE id=?1",
            params![id, now_iso()],
        )?;
        Ok(())
    }

    pub fn record_snapshot(&self, record: &SnapshotRecord) -> anyhow::Result<()> {
        let mut c = self.lock();
        let tx = c.transaction()?;
        upsert_file_inner(&tx, &record.file)?;
        let file_id = if record.version.file_id > 0 {
            record.version.file_id
        } else {
            tx.query_row(
                "SELECT id FROM files WHERE folder_id=?1 AND lower(rel_path)=lower(?2)",
                params![record.file.folder_id, record.file.rel_path],
                |r| r.get(0),
            )?
        };
        tx.execute(
            "INSERT INTO versions(file_id,created_utc,hash,size,remote_node_id,remote_path,reason,is_daily_checkpoint) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                file_id,
                record.version.created_utc,
                record.version.hash,
                record.version.size,
                record.version.remote_node_id,
                record.version.remote_path,
                record.version.reason,
                record.version.is_daily_checkpoint as i64
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn version_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<VersionRow> {
        Ok(VersionRow {
            id: r.get(0)?,
            file_id: r.get(1)?,
            created_utc: r.get(2)?,
            hash: r.get(3)?,
            size: r.get(4)?,
            remote_node_id: r.get(5)?,
            remote_path: r.get(6)?,
            reason: r.get(7)?,
            is_daily_checkpoint: r.get::<_, i64>(8)? != 0,
            rel_path: String::new(),
        })
    }

    const VERSION_COLUMNS: &'static str =
        "id, file_id, created_utc, hash, size, remote_node_id, remote_path, reason, is_daily_checkpoint";

    pub fn list_versions(&self, file_id: i64, limit: usize) -> anyhow::Result<Vec<VersionRow>> {
        let c = self.lock();
        let mut stmt = c.prepare(&format!(
            "SELECT {} FROM versions WHERE file_id=?1 ORDER BY created_utc DESC, id DESC LIMIT ?2",
            Self::VERSION_COLUMNS
        ))?;
        let rows = stmt
            .query_map(params![file_id, limit as i64], Self::version_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn all_versions(&self, file_id: i64) -> anyhow::Result<Vec<VersionRow>> {
        self.list_versions(file_id, 100_000)
    }

    pub fn folder_versions(&self, folder_id: i64, prefix: &str, limit: usize) -> anyhow::Result<Vec<VersionRow>> {
        let c = self.lock();
        let prefix = normalize_rel(prefix).to_lowercase();
        let pattern = if prefix.is_empty() {
            "%".to_string()
        } else {
            format!("{}/%", escape_like(&prefix))
        };
        let sql = format!(
            "SELECT v.id, v.file_id, v.created_utc, v.hash, v.size, v.remote_node_id, v.remote_path, v.reason, v.is_daily_checkpoint, f.rel_path \
             FROM versions v JOIN files f ON f.id=v.file_id \
             WHERE f.folder_id=?1 AND lower(f.rel_path) LIKE ?2 ESCAPE '\\' \
             ORDER BY v.created_utc DESC, v.id DESC LIMIT ?3"
        );
        let mut stmt = c.prepare(&sql)?;
        let rows = stmt
            .query_map(params![folder_id, pattern, limit as i64], |r| {
                let mut v = Self::version_from_row(r)?;
                v.rel_path = r.get(9)?;
                Ok(v)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn get_version(&self, id: i64) -> anyhow::Result<Option<VersionRow>> {
        let c = self.lock();
        c.query_row(
            &format!("SELECT {} FROM versions WHERE id=?1", Self::VERSION_COLUMNS),
            [id],
            Self::version_from_row,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn latest_version_on_or_before(&self, file_id: i64, target: &str) -> anyhow::Result<Option<VersionRow>> {
        let c = self.lock();
        c.query_row(
            &format!(
                "SELECT {} FROM versions WHERE file_id=?1 AND created_utc<=?2 ORDER BY created_utc DESC, id DESC LIMIT 1",
                Self::VERSION_COLUMNS
            ),
            params![file_id, target],
            Self::version_from_row,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn latest_version(&self, file_id: i64) -> anyhow::Result<Option<VersionRow>> {
        let c = self.lock();
        c.query_row(
            &format!(
                "SELECT {} FROM versions WHERE file_id=?1 ORDER BY created_utc DESC, id DESC LIMIT 1",
                Self::VERSION_COLUMNS
            ),
            [file_id],
            Self::version_from_row,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn delete_version(&self, id: i64) -> anyhow::Result<()> {
        let c = self.lock();
        c.execute("DELETE FROM versions WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn delete_file_row(&self, id: i64) -> anyhow::Result<()> {
        let c = self.lock();
        c.execute("DELETE FROM files WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn folder_details(&self, folder_id: i64, prefix: &str) -> anyhow::Result<(i64, i64, i64)> {
        let files = self.list_folder_files(folder_id)?;
        let prefix = normalize_rel(prefix).to_lowercase();
        let prefix_pattern = format!("{}/", prefix);
        let mut folders = std::collections::BTreeSet::new();
        let mut count = 0i64;
        let mut size = 0i64;
        for file in files {
            if file.state == "DeletedLocal" || file.state == "Ignored" {
                continue;
            }
            let rel = normalize_rel(&file.rel_path).to_lowercase();
            let rest = if prefix.is_empty() {
                rel.as_str()
            } else if let Some(stripped) = rel.strip_prefix(&prefix_pattern) {
                stripped
            } else {
                continue;
            };
            if let Some((dir, _)) = rest.split_once('/') {
                folders.insert(dir.to_string());
            }
            count += 1;
            size += file.size;
        }
        Ok((folders.len() as i64, count, size))
    }

    pub fn folder_last_snapshot(&self, folder_id: i64) -> anyhow::Result<Option<String>> {
        let c = self.lock();
        c.query_row(
            "SELECT MAX(last_snapshot_utc) FROM files WHERE folder_id=?1 AND last_snapshot_utc IS NOT NULL",
            [folder_id],
            |r| opt_string(r, 0),
        )
        .map_err(Into::into)
    }

    pub fn last_snapshot_overall(&self) -> anyhow::Result<Option<DateTime<Utc>>> {
        let c = self.lock();
        let raw: Option<String> = c
            .query_row("SELECT MAX(last_snapshot_utc) FROM files", [], |r| r.get(0))
            .optional()?
            .flatten();
        Ok(parse_iso(raw.as_deref()))
    }

    pub fn bin_list(&self) -> anyhow::Result<Vec<serde_json::Value>> {
        let c = self.lock();
        let mut stmt = c.prepare(
            "SELECT f.id, f.rel_path, f.size, f.deleted_local_utc, w.local_path \
             FROM files f JOIN watched_folders w ON w.id=f.folder_id \
             WHERE f.state='DeletedLocal' ORDER BY f.deleted_local_utc DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                let rel: String = r.get(1)?;
                let root: String = r.get(4)?;
                Ok(serde_json::json!({
                    "id": r.get::<_, i64>(0)?,
                    "path": format!("{}\\{}", root.trim_end_matches('\\'), rel.replace('/', "\\")),
                    "name": rel.rsplit('/').next().unwrap_or(&rel),
                    "root": root,
                    "size": r.get::<_, i64>(2)?,
                    "at": r.get::<_, Option<String>>(3)?
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn list_entries(&self, folder_id: i64, prefix: &str) -> anyhow::Result<serde_json::Value> {
        let files = self.list_folder_files(folder_id)?;
        let prefix = normalize_rel(prefix).to_lowercase();
        let mut folders: std::collections::BTreeMap<String, serde_json::Value> =
            std::collections::BTreeMap::new();
        let mut out_files = Vec::new();
        for file in files {
            if file.state == "DeletedLocal" || file.state == "Ignored" {
                continue;
            }
            let orig = normalize_rel(&file.rel_path);
            let rel = orig.to_lowercase();
            if !prefix.is_empty() && !rel.starts_with(&format!("{}/", prefix)) {
                continue;
            }
            let rest = if prefix.is_empty() {
                rel.as_str()
            } else {
                &rel[prefix.len() + 1..]
            };
            // Matching is case-insensitive, but names are shown the way they are on disk.
            let split_at = orig.len().wrapping_sub(rest.len());
            let rest_orig = if orig.len() == rel.len() {
                orig.get(split_at..).unwrap_or(rest)
            } else {
                rest
            };
            let prefix_orig = if orig.len() == rel.len() {
                orig.get(..split_at).unwrap_or("").trim_end_matches('/').to_string()
            } else {
                prefix.clone()
            };
            if let Some((dir, _)) = rest.split_once('/') {
                let dir_orig = rest_orig.split_once('/').map(|(d, _)| d).unwrap_or(dir);
                let full = if prefix.is_empty() {
                    dir.to_string()
                } else {
                    format!("{}/{}", prefix, dir)
                };
                let full_orig = if prefix_orig.is_empty() {
                    dir_orig.to_string()
                } else {
                    format!("{}/{}", prefix_orig, dir_orig)
                };
                let entry = folders.entry(full.clone()).or_insert_with(|| {
                    serde_json::json!({
                        "name": dir_orig,
                        "prefix": full_orig,
                        "fileCount": 0,
                        "size": 0,
                        "lastSnapshotUtc": null
                    })
                });
                entry["fileCount"] = serde_json::json!(entry["fileCount"].as_i64().unwrap_or(0) + 1);
                entry["size"] = serde_json::json!(entry["size"].as_i64().unwrap_or(0) + file.size);
                if let Some(stamp) = file.last_snapshot_utc.as_deref() {
                    if entry["lastSnapshotUtc"].is_null() {
                        entry["lastSnapshotUtc"] = serde_json::json!(stamp);
                    }
                }
            } else {
                out_files.push(serde_json::json!({
                    "fileId": file.id,
                    "name": rest_orig,
                    "relPath": orig,
                    "prefix": prefix_orig,
                    "size": file.size,
                    "state": file.state,
                    "versionCount": file.version_count,
                    "lastSnapshotUtc": file.last_snapshot_utc
                }));
            }
        }
        let file_total = out_files.len();
        out_files.truncate(1000);
        Ok(serde_json::json!({
            "folders": folders.into_values().collect::<Vec<_>>(),
            "files": out_files,
            "fileTotal": file_total
        }))
    }

    pub fn search_entries(&self, query: &str) -> anyhow::Result<serde_json::Value> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return Ok(serde_json::json!({"folders":[],"files":[],"truncated":false}));
        }
        let c = self.lock();
        let mut stmt = c.prepare(
            "SELECT f.id, f.folder_id, f.rel_path, f.size, f.last_snapshot_utc, \
                    (SELECT COUNT(*) FROM versions v WHERE v.file_id=f.id), w.local_path \
             FROM files f JOIN watched_folders w ON w.id=f.folder_id \
             WHERE f.state NOT IN ('DeletedLocal','Ignored') ORDER BY f.rel_path",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);

        let mut folders: std::collections::BTreeMap<(i64, String), serde_json::Value> =
            std::collections::BTreeMap::new();
        let mut files = Vec::new();
        let mut truncated = false;
        for (id, folder_id, rel, size, last, versions, root) in rows {
            let rel_lower = normalize_rel(&rel).to_lowercase();
            let full = format!("{}\\{}", root.trim_end_matches('\\'), rel.replace('/', "\\"));
            if rel_lower.contains(&needle) || full.to_lowercase().contains(&needle) {
                if files.len() < 140 {
                    files.push(serde_json::json!({
                        "fileId": id,
                        "folderId": folder_id,
                        "relPath": normalize_rel(&rel),
                        "name": rel.rsplit('/').next().unwrap_or(&rel),
                        "prefix": rel.rsplit_once('/').map(|(p, _)| p).unwrap_or(""),
                        "folderPath": root,
                        "size": size,
                        "lastSnapshotUtc": last,
                        "versionCount": versions
                    }));
                } else {
                    truncated = true;
                }
            }
            if root.to_lowercase().contains(&needle) {
                folders.entry((folder_id, String::new())).or_insert_with(|| {
                    serde_json::json!({
                        "folderId": folder_id,
                        "name": Path::new(&root).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(root.clone()),
                        "relPath": root.clone(),
                        "prefix": "",
                        "folderPath": root.clone(),
                        "fileCount": 0,
                        "size": 0,
                        "lastSnapshotUtc": null
                    })
                });
            }
            let mut acc = String::new();
            if let Some((parent_dir, _)) = rel_lower.rsplit_once('/') {
                for segment in parent_dir.split('/') {
                    acc = if acc.is_empty() {
                        segment.to_string()
                    } else {
                        format!("{}/{}", acc, segment)
                    };
                    if segment.contains(&needle) || full.to_lowercase().contains(&needle) {
                        let entry = folders.entry((folder_id, acc.clone())).or_insert_with(|| {
                            serde_json::json!({
                                "folderId": folder_id,
                                "name": segment,
                                "relPath": acc,
                                "prefix": acc,
                                "folderPath": format!("{}\\{}", root.trim_end_matches('\\'), acc.replace('/', "\\")),
                                "fileCount": 0,
                                "size": 0,
                                "lastSnapshotUtc": null
                            })
                        });
                        entry["fileCount"] = serde_json::json!(entry["fileCount"].as_i64().unwrap_or(0) + 1);
                        entry["size"] = serde_json::json!(entry["size"].as_i64().unwrap_or(0) + size);
                    }
                }
            }
        }
        let mut folder_list: Vec<serde_json::Value> = folders.into_values().collect();
        if folder_list.len() > 160 {
            folder_list.truncate(160);
            truncated = true;
        }
        Ok(serde_json::json!({
            "folders": folder_list,
            "files": files,
            "truncated": truncated
        }))
    }

    pub fn export_snapshot(&self, dest: &Path) -> anyhow::Result<()> {
        let escaped = dest.to_string_lossy().replace('\'', "''");
        let c = self.lock();
        c.execute(&format!("VACUUM INTO '{}'", escaped), [])?;
        Ok(())
    }

    pub fn sanitize_export(&self) -> anyhow::Result<()> {
        let c = self.lock();
        c.execute(
            "UPDATE auth SET password_protected=NULL, session_protected=NULL WHERE id=1",
            [],
        )?;
        c.execute("DELETE FROM jobs", [])?;
        c.execute(
            "CREATE TABLE IF NOT EXISTS transfer_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL)",
            [],
        )?;
        let machine = std::env::var("COMPUTERNAME").unwrap_or_default();
        c.execute(
            "INSERT OR REPLACE INTO transfer_meta(key,value) VALUES('format','1')",
            [],
        )?;
        c.execute(
            "INSERT OR REPLACE INTO transfer_meta(key,value) VALUES('exported_utc',?1)",
            [now_iso()],
        )?;
        c.execute(
            "INSERT OR REPLACE INTO transfer_meta(key,value) VALUES('source_machine',?1)",
            [&machine],
        )?;
        c.execute(
            "INSERT OR REPLACE INTO transfer_meta(key,value) VALUES('app_version',?1)",
            [env!("CARGO_PKG_VERSION")],
        )?;
        // Bind the export to the MEGA account it came from, so importing it into a vault that is
        // later signed in with a different account can be detected and uploads blocked until the
        // right account signs in. (`backup_account_email` is kept up to date at every sign-in.)
        let account: Option<String> = c
            .query_row(
                "SELECT value FROM settings_kv WHERE key='backup_account_email'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        match account.map(|a| a.trim().to_string()).filter(|a| !a.is_empty()) {
            Some(email) => {
                c.execute(
                    "INSERT INTO settings_kv(key,value) VALUES('import_email',?1) \
                     ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                    [email],
                )?;
            }
            None => {
                c.execute("DELETE FROM settings_kv WHERE key='import_email'", [])?;
            }
        }
        c.execute(
            "INSERT INTO settings_kv(key,value) VALUES('import_machine',?1) \
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [&machine],
        )?;
        c.execute("PRAGMA journal_mode=DELETE", [])?;
        Ok(())
    }

    pub fn summary(&self) -> anyhow::Result<(i64, i64, i64)> {
        let c = self.lock();
        let folders: i64 = c.query_row("SELECT COUNT(*) FROM watched_folders", [], |r| r.get(0))?;
        let files: i64 = c.query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0))?;
        let versions: i64 = c.query_row("SELECT COUNT(*) FROM versions", [], |r| r.get(0))?;
        Ok((folders, files, versions))
    }

    pub fn integrity_ok(&self) -> anyhow::Result<bool> {
        let c = self.lock();
        let value: String = c.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        Ok(value.eq_ignore_ascii_case("ok"))
    }

    pub fn set_startup_in_settings(&self, enabled: bool) -> anyhow::Result<()> {
        let c = self.lock();
        let raw: Option<String> = c
            .query_row("SELECT value FROM settings_kv WHERE key='app_settings'", [], |r| r.get(0))
            .optional()?;
        let Some(raw) = raw else {
            return Ok(());
        };
        let mut value: serde_json::Value = serde_json::from_str(&raw)?;
        if let Some(obj) = value.as_object_mut() {
            obj.insert("startWithWindows".to_string(), serde_json::json!(enabled));
            for key in [
                "lastUpdateCheckUtc",
                "updateVersion",
                "updateReleaseUrl",
                "updateInstallerUrl",
                "updatePortableUrl",
            ] {
                obj.insert(key.to_string(), serde_json::Value::Null);
            }
        }
        c.execute(
            "UPDATE settings_kv SET value=?1 WHERE key='app_settings'",
            [serde_json::to_string(&value)?],
        )?;
        Ok(())
    }

    pub fn post_import_cleanup(&self) -> anyhow::Result<()> {
        let c = self.lock();
        c.execute("UPDATE auth SET password_protected=NULL, session_protected=NULL WHERE id=1", [])?;
        c.execute("DELETE FROM jobs", [])?;
        c.execute(
            "UPDATE files SET state='Pending', pending_snapshot=1 WHERE state='Syncing'",
            [],
        )?;
        Ok(())
    }
}

fn with_sidecars(path: &Path) -> Vec<PathBuf> {
    let mut out = vec![path.to_path_buf()];
    for suffix in ["-wal", "-shm"] {
        let text = path.to_string_lossy().into_owned() + suffix;
        out.push(PathBuf::from(text));
    }
    out
}

pub fn pending_import_path() -> PathBuf {
    crate::settings::app_data_dir().join("import.pending.db")
}

pub fn import_work_path() -> PathBuf {
    crate::settings::app_data_dir().join("import.work.db")
}

pub fn backup_dir() -> PathBuf {
    crate::settings::app_data_dir().join("backups")
}

pub fn cancel_pending_import() {
    for path in with_sidecars(&pending_import_path()) {
        let _ = std::fs::remove_file(path);
    }
}

pub fn stage_import(source: &Path) -> anyhow::Result<(i64, i64, i64)> {
    if source == crate::settings::db_path() {
        anyhow::bail!("Choose a database file other than the live state.db");
    }
    let work = import_work_path();
    if let Some(parent) = work.parent() {
        std::fs::create_dir_all(parent)?;
    }
    for path in with_sidecars(&work) {
        let _ = std::fs::remove_file(path);
    }
    std::fs::copy(source, &work)?;
    let wal = PathBuf::from(source.to_string_lossy().into_owned() + "-wal");
    if wal.exists() {
        let _ = std::fs::copy(wal, PathBuf::from(work.to_string_lossy().into_owned() + "-wal"));
    }
    let staged = Db::open(&work)?;
    if !staged.integrity_ok()? {
        anyhow::bail!("The selected database failed its integrity check");
    }
    let required = [
        ("watched_folders", ["id", "local_path", "remote_root", "enabled", "mode"].as_slice()),
        ("files", ["id", "folder_id", "rel_path", "state", "size"].as_slice()),
        ("versions", ["id", "file_id", "created_utc", "hash", "size"].as_slice()),
        ("settings_kv", ["key", "value"].as_slice()),
        ("auth", ["id", "email", "password_protected", "session_protected"].as_slice()),
    ];
    {
        let c = staged.lock();
        for (table, columns) in required {
            let mut stmt = c
                .prepare(&format!("PRAGMA table_info({})", table))
                .map_err(|_| anyhow::anyhow!("The selected database is missing the {} table", table))?;
            let found = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for column in columns {
                if !found.iter().any(|f| f.eq_ignore_ascii_case(column)) {
                    anyhow::bail!("The {} table is missing the {} column", table, column);
                }
            }
        }
    }
    let summary = staged.summary()?;
    let pending = pending_import_path();
    cancel_pending_import();
    staged.export_snapshot(&pending)?;
    for path in with_sidecars(&work) {
        let _ = std::fs::remove_file(path);
    }
    Ok(summary)
}

pub fn apply_pending_import() -> anyhow::Result<bool> {
    let pending = pending_import_path();
    if !pending.exists() {
        return Ok(false);
    }
    let live = crate::settings::db_path();
    let backup = backup_dir().join(format!(
        "state-before-import-{}.db",
        chrono::Utc::now().format("%Y%m%d-%H%M%S")
    ));
    let mut backup_path: Option<String> = None;
    if let Ok(existing) = Db::open(&live) {
        if existing.export_snapshot(&backup).is_ok() {
            backup_path = Some(backup.to_string_lossy().into_owned());
        }
    }
    let imported = Db::open(&pending)?;
    imported.post_import_cleanup()?;
    imported.set_startup_in_settings(crate::settings::is_startup_registered())?;
    let (folders, files, versions) = imported.summary()?;
    let mut detached = Vec::new();
    for folder in imported.list_folders()? {
        let path = PathBuf::from(&folder.local_path);
        let has_entry = std::fs::read_dir(&path)
            .map(|mut entries| entries.next().is_some())
            .unwrap_or(false);
        imported.set_folder_enabled(folder.id, has_entry)?;
        if !has_entry {
            detached.push(folder.local_path);
        }
    }
    drop(imported);
    for path in with_sidecars(&live) {
        let _ = std::fs::remove_file(path);
    }
    std::fs::rename(&pending, &live)?;
    let imported = Db::open(&live)?;
    let notice = serde_json::json!({
        "kind": "imported",
        "email": imported.get_kv("import_email").ok().flatten(),
        "sourceMachine": imported.get_kv("import_machine").ok().flatten(),
        "files": files,
        "versions": versions,
        "folders": folders,
        "detached": detached,
        "backup": backup_path
    });
    imported.set_kv("import_notice", &notice.to_string())?;
    imported.add_activity(
        "info",
        &format!("Database imported ({} files, {} versions). Sign in to MEGA to continue.", files, versions),
        None,
    )?;
    if let Ok(entries) = std::fs::read_dir(backup_dir()) {
        let mut backups: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
        backups.sort_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
        while backups.len() > 5 {
            if let Some(old) = backups.first() {
                let _ = std::fs::remove_file(old);
                backups.remove(0);
            } else {
                break;
            }
        }
    }
    Ok(true)
}

fn folder_stats(c: &Connection, folder_id: i64) -> anyhow::Result<(i64, i64, i64, Option<String>)> {
    let file_count: i64 = c.query_row(
        "SELECT COUNT(*) FROM files WHERE folder_id=?1 AND state NOT IN ('DeletedLocal','Ignored')",
        [folder_id],
        |r| r.get(0),
    )?;
    let version_count: i64 = c.query_row(
        "SELECT COUNT(*) FROM versions v JOIN files f ON f.id=v.file_id WHERE f.folder_id=?1",
        [folder_id],
        |r| r.get(0),
    )?;
    let total_size: i64 = c.query_row(
        "SELECT COALESCE(SUM(size),0) FROM files WHERE folder_id=?1 AND state NOT IN ('DeletedLocal','Ignored')",
        [folder_id],
        |r| r.get(0),
    )?;
    let last_snapshot_utc = c
        .query_row(
            "SELECT MAX(last_snapshot_utc) FROM files WHERE folder_id=?1 AND last_snapshot_utc IS NOT NULL",
            [folder_id],
            |r| opt_string(r, 0),
        )
        .optional()?
        .flatten();
    Ok((file_count, version_count, total_size, last_snapshot_utc))
}

fn upsert_file_inner(c: &Connection, file: &FileRow) -> anyhow::Result<i64> {
    let rel = normalize_rel(&file.rel_path);
    // A row that already has an id is updated in place. Updating by id (rather than by path)
    // lets a case-only rename (`Notes.txt` -> `notes.txt`) change `rel_path` without creating a
    // second row, because the UNIQUE constraint is case-sensitive while Windows paths are not.
    if file.id > 0 {
        let changed = c.execute(
            "UPDATE files SET folder_id=?2, rel_path=?3, state=?4, size=?5, last_write_utc=?6, \
             last_hash=?7, last_snapshot_hash=?8, last_snapshot_utc=?9, next_snapshot_allowed_utc=?10, \
             pending_snapshot=?11, remote_current_node_id=?12, deleted_local_utc=?13, updated_utc=?14 \
             WHERE id=?1",
            params![
                file.id,
                file.folder_id,
                rel,
                file.state,
                file.size,
                file.last_write_utc,
                file.last_hash,
                file.last_snapshot_hash,
                file.last_snapshot_utc,
                file.next_snapshot_allowed_utc,
                file.pending_snapshot as i64,
                file.remote_current_node_id,
                file.deleted_local_utc,
                file.updated_utc
            ],
        )?;
        if changed > 0 {
            return Ok(file.id);
        }
    }
    c.execute(
        "INSERT INTO files(folder_id,rel_path,state,size,last_write_utc,last_hash,last_snapshot_hash,last_snapshot_utc,next_snapshot_allowed_utc,pending_snapshot,remote_current_node_id,deleted_local_utc,updated_utc) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13) \
         ON CONFLICT(folder_id,rel_path) DO UPDATE SET \
         state=excluded.state, size=excluded.size, last_write_utc=excluded.last_write_utc, \
         last_hash=excluded.last_hash, last_snapshot_hash=excluded.last_snapshot_hash, \
         last_snapshot_utc=excluded.last_snapshot_utc, next_snapshot_allowed_utc=excluded.next_snapshot_allowed_utc, \
         pending_snapshot=excluded.pending_snapshot, remote_current_node_id=excluded.remote_current_node_id, \
         deleted_local_utc=excluded.deleted_local_utc, updated_utc=excluded.updated_utc",
        params![
            file.folder_id,
            rel,
            file.state,
            file.size,
            file.last_write_utc,
            file.last_hash,
            file.last_snapshot_hash,
            file.last_snapshot_utc,
            file.next_snapshot_allowed_utc,
            file.pending_snapshot as i64,
            file.remote_current_node_id,
            file.deleted_local_utc,
            file.updated_utc
        ],
    )?;
    c.query_row(
        "SELECT id FROM files WHERE folder_id=?1 AND rel_path=?2",
        params![file.folder_id, rel],
        |r| r.get(0),
    )
    .context("Could not read upserted file")
    .map_err(Into::into)
}

fn add_version_counts(c: &Connection, mut rows: Vec<FileRow>) -> anyhow::Result<Vec<FileRow>> {
    let mut stmt = c.prepare("SELECT file_id, COUNT(*) FROM versions GROUP BY file_id")?;
    let counts = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<std::collections::HashMap<_, _>>>()?;
    for row in &mut rows {
        row.version_count = *counts.get(&row.id).unwrap_or(&0);
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_can_be_read_oldest_first_and_cleared() {
        let path = std::env::temp_dir().join(format!(
            "msu-activity-test-{}-{:?}.db",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);
        let db = Db::open(&path).unwrap();
        db.add_activity("info", "first", Some("a.txt")).unwrap();
        db.add_activity("error", "second", None).unwrap();
        let all = db.all_activity().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].message, "first");
        assert_eq!(all[0].path.as_deref(), Some("a.txt"));
        assert_eq!(all[1].level, "error");
        assert_eq!(db.clear_activity().unwrap(), 2);
        assert!(db.all_activity().unwrap().is_empty());
        assert!(db.recent_activity(10).unwrap().is_empty());
        drop(db);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }
}
