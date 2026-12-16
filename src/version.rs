use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context};
use chrono::{DateTime, Duration, Utc};

use crate::db::{Db, FileRow, SnapshotRecord, VersionRow, WatchedFolderRow};
use crate::mega::MegaClient;
use crate::settings::AppSettings;
use crate::util::{normalize_rel, now_iso, parse_iso, remote_dirs, safe_join, sanitize_name, sha256_file, short_hash, version_name};

#[derive(Clone, Copy)]
pub enum SnapshotReason {
    Initial,
    Change,
    Manual,
    Daily,
}

impl SnapshotReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Initial => "initial",
            Self::Change => "change",
            Self::Manual => "manual",
            Self::Daily => "daily",
        }
    }
}

pub async fn create_snapshot(
    db: &Db,
    mega: &MegaClient,
    settings: &AppSettings,
    folder: &WatchedFolderRow,
    file: &FileRow,
    local_path: &Path,
    reason: SnapshotReason,
    known_hash: Option<&str>,
) -> anyhow::Result<()> {
    let hash = match known_hash {
        Some(h) if !h.is_empty() => h.to_string(),
        _ => sha256_file(local_path)?,
    };
    let meta = std::fs::metadata(local_path)?;
    let size = meta.len() as i64;
    let modified = DateTime::<Utc>::from(meta.modified()?);
    let now = Utc::now();
    let (history_dir, current_dir) = remote_dirs(&folder.remote_root, &file.rel_path);
    let name = version_name(now, &hash, &file.rel_path);

    let mut is_daily = matches!(reason, SnapshotReason::Daily);
    if !is_daily {
        let today = now.format("%Y-%m-%d").to_string();
        is_daily = db
            .all_versions(file.id)?
            .iter()
            .all(|v| !v.created_utc.starts_with(&today));
    }

    mega.upload_file(&history_dir, &name, local_path, modified).await?;

    if settings.keep_current_copy {
        let current_name = sanitize_name(file.rel_path.rsplit(['/', '\\']).next().unwrap_or(&file.rel_path));
        mega.upload_file_replace(&current_dir, &current_name, local_path, modified)
            .await?;
    }

    let after = std::fs::metadata(local_path)?;
    if after.len() != size as u64 || DateTime::<Utc>::from(after.modified()?) != modified {
        let _ = mega.delete_file(&format!("{}/{}", history_dir.trim_end_matches('/'), name)).await;
        if settings.keep_current_copy {
            let current_name = sanitize_name(file.rel_path.rsplit(['/', '\\']).next().unwrap_or(&file.rel_path));
            let _ = mega.delete_file(&format!("{}/{}", current_dir.trim_end_matches('/'), current_name)).await;
        }
        return Err(anyhow!("File changed during upload"));
    }

    let mut updated = file.clone();
    updated.last_hash = Some(hash.clone());
    updated.last_snapshot_hash = Some(hash.clone());
    updated.last_snapshot_utc = Some(now_iso());
    updated.next_snapshot_allowed_utc = Some(
        (now + Duration::minutes(settings.snapshot_cooldown_minutes as i64)).to_rfc3339(),
    );
    updated.pending_snapshot = false;
    updated.size = size;
    updated.last_write_utc = Some(modified.to_rfc3339());
    updated.state = "Synced".to_string();
    updated.deleted_local_utc = None;
    updated.updated_utc = Some(now_iso());
    if settings.keep_current_copy {
        let current_name = sanitize_name(file.rel_path.rsplit(['/', '\\']).next().unwrap_or(&file.rel_path));
        updated.remote_current_node_id = Some(format!("{}/{}", current_dir.trim_end_matches('/'), current_name));
    }

    let version = VersionRow {
        id: 0,
        file_id: file.id,
        created_utc: now.to_rfc3339(),
        hash,
        size,
        remote_node_id: String::new(),
        remote_path: format!("{}/{}", history_dir.trim_end_matches('/'), name),
        reason: reason.as_str().to_string(),
        is_daily_checkpoint: is_daily,
        rel_path: file.rel_path.clone(),
    };

    db.record_snapshot(&SnapshotRecord { version, file: updated })?;
    db.add_activity(
        "info",
        &format!("Snapshot saved ({})", reason.as_str()),
        Some(&file.rel_path),
    )?;
    Ok(())
}

pub async fn restore_version(
    db: &Db,
    mega: &MegaClient,
    version_id: i64,
    destination: &Path,
) -> anyhow::Result<()> {
    let version = db.get_version(version_id)?.context("Version not found")?;
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)?;
    }
    mega.download_file(&version.remote_path, destination).await?;
    db.add_activity("info", "Version restored", Some(&version.rel_path))?;
    Ok(())
}

pub async fn restore_deleted(db: &Db, mega: &MegaClient, file_id: i64) -> anyhow::Result<()> {
    let file = db.get_file(file_id)?.context("File not found")?;
    let folder = db
        .get_folder(file.folder_id)?
        .context("Backup folder not found")?;
    let local = safe_join(Path::new(&folder.local_path), &file.rel_path)
        .context("Invalid restored path")?;
    if local.exists() {
        return Ok(());
    }
    let version = db
        .latest_version(file_id)?
        .context("No version is available to restore")?;
    mega.download_file(&version.remote_path, &local).await?;
    let mut updated = file;
    updated.state = "Synced".to_string();
    updated.pending_snapshot = false;
    updated.deleted_local_utc = None;
    updated.updated_utc = Some(now_iso());
    db.upsert_file(&updated)?;
    db.add_activity("info", "Deleted file restored", Some(&file.rel_path))?;
    Ok(())
}

pub async fn purge(db: &Db, mega: &MegaClient, file_id: i64) -> anyhow::Result<()> {
    let file = db.get_file(file_id)?.context("File not found")?;
    if file.state != "DeletedLocal" {
        return Err(anyhow!("Only files in the recycle bin can be purged"));
    }
    let folder = db
        .get_folder(file.folder_id)?
        .context("Backup folder not found")?;
    let local = safe_join(Path::new(&folder.local_path), &file.rel_path)
        .context("Invalid file path")?;
    if local.exists() {
        return Err(anyhow!("The file exists locally; refresh the recycle bin"));
    }
    for version in db.all_versions(file_id)? {
        let _ = mega.delete_file(&version.remote_path).await;
    }
    if let Some(current) = file.remote_current_node_id.as_deref() {
        let _ = mega.delete_file(current).await;
    }
    db.delete_file_row(file_id)?;
    db.add_activity("warn", "Deleted file purged", Some(&file.rel_path))?;
    Ok(())
}

pub async fn purge_expired(db: &Db, mega: &MegaClient, settings: &AppSettings) -> anyhow::Result<()> {
    if settings.recycle_days == 0 {
        return Ok(());
    }
    let cutoff = (Utc::now() - Duration::days(settings.recycle_days as i64)).to_rfc3339();
    let folders = db.list_folders()?;
    let mut ids = Vec::new();
    for folder in folders {
        if !Path::new(&folder.local_path).exists() {
            continue;
        }
        let sql_ids = db.deleted_before(&cutoff, folder.id)?;
        ids.extend(sql_ids);
    }
    for id in ids {
        if let Err(e) = purge(db, mega, id).await {
            crate::logger::log("warn", &format!("Could not purge expired file: {}", e), None);
        }
    }
    Ok(())
}

pub async fn rewind_folder(
    db: &Db,
    mega: &MegaClient,
    folder: &WatchedFolderRow,
    prefix: &str,
    target: DateTime<Utc>,
    restore_root: &Path,
) -> anyhow::Result<usize> {
    let files = db.list_folder_files(folder.id)?;
    let prefix = normalize_rel(prefix).to_lowercase();
    let prefix_pattern = format!("{}/", prefix);
    let target = target.to_rfc3339();
    let mut restored = 0usize;
    let mut errors = 0usize;
    for file in files {
        if file.state == "DeletedLocal" || file.state == "Ignored" {
            continue;
        }
        let rel = normalize_rel(&file.rel_path).to_lowercase();
        if !prefix.is_empty() && !rel.starts_with(&prefix_pattern) {
            continue;
        }
        let Some(version) = db.latest_version_on_or_before(file.id, &target)? else {
            continue;
        };
        let Some(dest) = safe_join(restore_root, &file.rel_path) else {
            errors += 1;
            continue;
        };
        match mega.download_file(&version.remote_path, &dest).await {
            Ok(()) => restored += 1,
            Err(e) => {
                errors += 1;
                crate::logger::log("warn", &format!("Rewind download failed: {}", e), Some(&file.rel_path));
            }
        }
    }
    if errors > 0 {
        crate::logger::log(
            "warn",
            &format!("Rewind finished with {} failed file(s)", errors),
            None,
        );
    }
    db.add_activity(
        "info",
        &format!("Folder rewound ({} file(s) restored)", restored),
        Some(&folder.local_path),
    )?;
    Ok(restored)
}

pub async fn prune(db: &Db, mega: &MegaClient, file: &FileRow, settings: &AppSettings) -> anyhow::Result<()> {
    let versions = db.all_versions(file.id)?;
    if versions.len() <= 1 {
        return Ok(());
    }
    let now = Utc::now();
    let cutoff_date = (now.date_naive() - Duration::days(settings.daily_retention_days as i64)).format("%Y-%m-%d").to_string();
    let recent_cutoff = (now - Duration::hours(24)).to_rfc3339();
    let mut keep: std::collections::HashSet<i64> = std::collections::HashSet::new();
    keep.insert(versions[0].id);
    let mut per_day: std::collections::HashSet<String> = std::collections::HashSet::new();
    for version in &versions {
        let day = version.created_utc.chars().take(10).unwrap_or("").to_string();
        if version.is_daily_checkpoint && day >= cutoff_date && per_day.insert(day) {
            keep.insert(version.id);
        }
    }
    let mut recent = 0usize;
    for version in &versions {
        if version.created_utc >= recent_cutoff && recent < settings.recent_versions_per_day as usize {
            keep.insert(version.id);
            recent += 1;
        }
    }
    for version in versions {
        if keep.contains(&version.id) {
            continue;
        }
        let _ = mega.delete_file(&version.remote_path).await;
        if let Err(e) = db.delete_version(version.id) {
            crate::logger::log("warn", &format!("Could not delete version row: {}", e), None);
        }
    }
    Ok(())
}

pub fn version_file_path(version: &VersionRow) -> String {
    version
        .remote_path
        .rsplit('/')
        .next()
        .unwrap_or("version")
        .to_string()
}

pub fn local_path_for(db: &Db, file: &FileRow) -> anyhow::Result<PathBuf> {
    let folder = db.get_folder(file.folder_id)?.context("Backup folder not found")?;
    safe_join(Path::new(&folder.local_path), &file.rel_path).context("Invalid file path")
}

pub fn is_iso_after(value: Option<&str>, cutoff: &str) -> bool {
    match (parse_iso(value), parse_iso(Some(cutoff))) {
        (Some(v), Some(c)) => v > c,
        _ => false,
    }
}

pub fn short(hash: &str) -> String {
    short_hash(hash, 12)
}
