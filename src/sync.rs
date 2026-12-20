use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context};
use chrono::{DateTime, Utc};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, Mutex, Semaphore};

use crate::db::{Db, FileRow, WatchedFolderRow};
use crate::mega::MegaClient;
use crate::settings::{AppSettings, REMOTE_ROOT};
use crate::transfer::SharedTransfers;
use crate::util::{is_excluded, is_self_path, normalize_rel, now_iso, parse_iso, sha256_file};
use crate::version::{self, SnapshotReason};
use crate::{logger, settings};

#[derive(Clone, Debug)]
struct FsEvent {
    folder_id: i64,
    rel: String,
    removed: bool,
    directory: bool,
}

#[derive(Clone, Debug)]
struct RuntimeState {
    busy: usize,
    session_expired: bool,
    session_handling: bool,
    last_sync: Option<String>,
    last_error: Option<String>,
    scanning: bool,
    last_mass_warning: Option<Instant>,
}

impl Default for RuntimeState {
    fn default() -> Self {
        Self {
            busy: 0,
            session_expired: false,
            session_handling: false,
            last_sync: None,
            last_error: None,
            scanning: false,
            last_mass_warning: None,
        }
    }
}

#[derive(Clone)]
struct ScannedFile {
    rel: String,
    size: i64,
    modified: String,
    hash: String,
}

pub struct SyncEngine {
    pub db: Arc<Db>,
    pub mega: Arc<MegaClient>,
    pub settings: Arc<std::sync::Mutex<AppSettings>>,
    pub transfers: SharedTransfers,
    runtime: Arc<Mutex<RuntimeState>>,
    sem: Arc<Semaphore>,
    watchers: Arc<Mutex<HashMap<i64, RecommendedWatcher>>>,
    events_tx: mpsc::UnboundedSender<Event>,
    events_rx: Mutex<Option<mpsc::UnboundedReceiver<Event>>>,
    debounce: Arc<Mutex<HashMap<(i64, String), Instant>>>,
    in_flight: Arc<Mutex<HashSet<String>>>,
    fail_counts: Arc<Mutex<HashMap<String, i64>>>,
    started: Arc<AtomicBool>,
    app: Arc<std::sync::Mutex<Option<AppHandle>>>,
}

impl SyncEngine {
    pub fn new(
        db: Arc<Db>,
        mega: Arc<MegaClient>,
        settings: Arc<std::sync::Mutex<AppSettings>>,
        transfers: SharedTransfers,
    ) -> Self {
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        Self {
            db,
            mega,
            settings,
            transfers,
            runtime: Arc::new(Mutex::new(RuntimeState::default())),
            sem: Arc::new(Semaphore::new(16)),
            watchers: Arc::new(Mutex::new(HashMap::new())),
            events_tx,
            events_rx: Mutex::new(Some(events_rx)),
            debounce: Arc::new(Mutex::new(HashMap::new())),
            in_flight: Arc::new(Mutex::new(HashSet::new())),
            fail_counts: Arc::new(Mutex::new(HashMap::new())),
            started: Arc::new(AtomicBool::new(false)),
            app: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    pub fn start(self: &Arc<Self>, app: AppHandle) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        {
            let mut guard = self.app.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(app);
        }
        let engine = self.clone();
        // `start` is called from Tauri's setup hook, where no Tokio runtime is entered, so
        // `tokio::spawn` would panic here. Use Tauri's runtime (which is Tokio underneath).
        tauri::async_runtime::spawn(async move { engine.loop_task().await });
    }

    pub fn settings_snapshot(&self) -> AppSettings {
        self.settings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn is_paused(&self) -> bool {
        self.settings_snapshot().paused
    }

    pub async fn is_syncing(&self) -> bool {
        let busy = self.runtime.lock().await.busy > 0;
        busy || !self.in_flight.lock().await.is_empty()
    }

    async fn loop_task(self: Arc<Self>) {
        {
            let engine = self.clone();
            tokio::spawn(async move {
                if let Err(e) = engine.initial_scan_all().await {
                    logger::log("warn", &format!("Initial scan failed: {}", e), None);
                }
            });
        }

        let mut tick = tokio::time::interval(Duration::from_secs(1));
        let mut last_reconcile = Instant::now() - Duration::from_secs(20 * 60);
        let mut last_maintenance = Instant::now();
        loop {
            tick.tick().await;
            if let Err(e) = self.drain_events().await {
                logger::log("warn", &format!("File event handling failed: {}", e), None);
            }
            if let Err(e) = self.process_debounced().await {
                logger::log("warn", &format!("Debounced file handling failed: {}", e), None);
            }
            self.ensure_watchers().await;

            if !self.is_paused() && !self.waiting_for_signin().await {
                if last_reconcile.elapsed() >= Duration::from_secs(20 * 60) {
                    last_reconcile = Instant::now();
                    let engine = self.clone();
                    tokio::spawn(async move {
                        if let Err(e) = engine.initial_scan_all().await {
                            logger::log("warn", &format!("Reconcile failed: {}", e), None);
                        }
                    });
                }
                if let Err(e) = self.process_pending_due(false).await {
                    logger::log("warn", &format!("Pending snapshot handling failed: {}", e), None);
                }
            }

            if last_maintenance.elapsed() >= Duration::from_secs(60) {
                last_maintenance = Instant::now();
                let engine = self.clone();
                tokio::spawn(async move { engine.maintenance().await });
            }
        }
    }

    async fn waiting_for_signin(&self) -> bool {
        let expired = self.runtime.lock().await.session_expired;
        expired && !self.mega.is_signed_in().await
    }

    async fn ensure_watchers(&self) {
        let folders = match self.db.list_folders() {
            Ok(v) => v,
            Err(_) => return,
        };
        let mut watchers = self.watchers.lock().await;
        for folder in folders {
            if !folder.enabled || !Path::new(&folder.local_path).is_dir() {
                if watchers.remove(&folder.id).is_some() {
                    logger::log("info", "Stopped folder watcher", Some(&folder.local_path));
                }
                continue;
            }
            if watchers.contains_key(&folder.id) {
                continue;
            }
            let tx = self.events_tx.clone();
            let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
                if let Ok(event) = res {
                    let _ = tx.send(event);
                }
            });
            let Ok(mut watcher) = watcher else {
                continue;
            };
            if watcher
                .watch(Path::new(&folder.local_path), RecursiveMode::Recursive)
                .is_ok()
            {
                watchers.insert(folder.id, watcher);
            }
        }
    }

    fn relative_to(root: &Path, path: &Path) -> Option<String> {
        let root_text = root.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
        let path_text = path.to_string_lossy().replace('/', "\\").to_lowercase();
        let prefix = format!("{}\\", root_text);
        if !path_text.starts_with(&prefix) {
            return None;
        }
        let rel = path.to_string_lossy().replace('/', "\\")[root_text.len() + 1..].replace('\\', "/");
        Some(normalize_rel(&rel))
    }

    async fn drain_events(&self) -> anyhow::Result<()> {
        let folders = self.db.list_folders()?;
        let mut rx_guard = self.events_rx.lock().await;
        let Some(rx) = rx_guard.as_mut() else {
            return Ok(());
        };
        while let Ok(event) = rx.try_recv() {
            let removed = matches!(event.kind, EventKind::Remove(_));
            let directory = event
                .paths
                .iter()
                .any(|p| p.is_dir() || matches!(event.kind, EventKind::Create(notify::event::CreateKind::Folder) | EventKind::Remove(notify::event::RemoveKind::Folder)));
            for path in event.paths {
                if is_self_path(&path) {
                    continue;
                }
                for folder in &folders {
                    if !folder.enabled {
                        continue;
                    }
                    let Some(rel) = Self::relative_to(Path::new(&folder.local_path), &path) else {
                        continue;
                    };
                    if rel.is_empty() || is_excluded(&rel, &self.settings_snapshot()) {
                        continue;
                    }
                    let removed_path = removed
                        || !path.exists()
                        || matches!(event.kind, EventKind::Modify(notify::event::ModifyKind::Name(notify::event::RenameMode::From)));
                    let key = (folder.id, rel.clone());
                    self.debounce.lock().await.insert(
                        key,
                        Instant::now() + Duration::from_secs(self.settings_snapshot().debounce_seconds as u64),
                    );
                    let fs_event = FsEvent {
                        folder_id: folder.id,
                        rel,
                        removed: removed_path,
                        directory,
                    };
                    let engine = self.clone();
                    tokio::spawn(async move {
                        let _ = engine.handle_fs_event(fs_event).await;
                    });
                    break;
                }
            }
        }
        Ok(())
    }

    async fn handle_fs_event(&self, event: FsEvent) -> anyhow::Result<()> {
        if event.directory && !event.removed {
            let engine = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(10)).await;
                if let Some(folder) = engine.db.get_folder(event.folder_id).ok().flatten() {
                    let _ = engine.initial_scan(&folder).await;
                }
            });
            return Ok(());
        }
        if event.removed {
            if let Some(file) = self.db.get_file_by_rel(event.folder_id, &event.rel)? {
                self.db.mark_deleted(file.id)?;
                self.db.add_activity("info", "Local delete detected (kept in MEGA)", Some(&event.rel))?;
            } else {
                let n = self.db.mark_deleted_by_prefix(event.folder_id, &event.rel)?;
                if n > 0 {
                    self.db.add_activity("info", "Folder removed locally; kept in MEGA", Some(&event.rel))?;
                }
            }
            self.emit_status().await;
            return Ok(());
        }
        self.process_file(event.folder_id, &event.rel, "change", false).await
    }

    async fn process_debounced(&self) -> anyhow::Result<()> {
        let now = Instant::now();
        let due: Vec<(i64, String)> = {
            let mut debounce = self.debounce.lock().await;
            let keys: Vec<(i64, String)> = debounce
                .iter()
                .filter(|(_, at)| **at <= now)
                .map(|(k, _)| k.clone())
                .collect();
            for key in &keys {
                debounce.remove(key);
            }
            keys
        };
        for (folder_id, rel) in due {
            let engine = self.clone();
            tokio::spawn(async move {
                let _ = engine.process_file(folder_id, &rel, "change", false).await;
            });
        }
        Ok(())
    }

    async fn process_file(&self, folder_id: i64, rel: &str, reason: &str, forced: bool) -> anyhow::Result<()> {
        let settings = self.settings_snapshot();
        if settings.paused && !forced {
            return Ok(());
        }
        let folder = self
            .db
            .get_folder(folder_id)?
            .context("Backup folder is missing")?;
        let rel = normalize_rel(rel);
        if is_excluded(&rel, &settings) {
            return Ok(());
        }
        let local = crate::util::safe_join(Path::new(&folder.local_path), &rel)
            .context("Invalid file path")?;
        if is_self_path(&local) || !local.is_file() {
            return Ok(());
        }

        let before = std::fs::metadata(&local)?;
        tokio::time::sleep(Duration::from_millis(250)).await;
        let after = std::fs::metadata(&local)?;
        if before.len() != after.len() || before.modified()? != after.modified()? {
            // Still being written: re-queue through the debounce map instead of recursing,
            // so the periodic debounce pass picks it up once it has settled.
            self.debounce
                .lock()
                .await
                .insert((folder_id, rel.clone()), Instant::now() + Duration::from_secs(2));
            return Ok(());
        }

        let hash = sha256_file(&local)?;
        let size = after.len() as i64;
        let modified = DateTime::<Utc>::from(after.modified()?).to_rfc3339();
        let mut file = match self.db.get_file_by_rel(folder_id, &rel)? {
            Some(file) => file,
            None => {
                let file = FileRow {
                    id: 0,
                    folder_id,
                    rel_path: rel.clone(),
                    state: "New".to_string(),
                    size,
                    last_write_utc: Some(modified.clone()),
                    last_hash: Some(hash.clone()),
                    last_snapshot_hash: None,
                    last_snapshot_utc: None,
                    next_snapshot_allowed_utc: None,
                    pending_snapshot: true,
                    remote_current_node_id: None,
                    deleted_local_utc: None,
                    updated_utc: Some(now_iso()),
                    version_count: 0,
                };
                let id = self.db.upsert_file(&file)?;
                self.db.get_file(id)?.context("Could not read file row")?
            }
        };

        let changed = file.last_snapshot_hash.as_deref() != Some(hash.as_str());
        if !changed {
            file.last_hash = Some(hash);
            file.size = size;
            file.last_write_utc = Some(modified);
            file.state = "Synced".to_string();
            file.deleted_local_utc = None;
            file.pending_snapshot = false;
            file.updated_utc = Some(now_iso());
            self.db.upsert_file(&file)?;
            return Ok(());
        }

        let cooldown = parse_iso(file.next_snapshot_allowed_utc.as_deref())
            .map(|at| at > Utc::now())
            .unwrap_or(false);
        if cooldown && file.last_snapshot_hash.is_some() && reason != "manual" && !forced {
            file.last_hash = Some(hash);
            file.size = size;
            file.last_write_utc = Some(modified);
            file.state = "Pending".to_string();
            file.pending_snapshot = true;
            file.updated_utc = Some(now_iso());
            self.db.upsert_file(&file)?;
            self.db.add_activity("info", "Change detected; waiting for snapshot cooldown", Some(&rel))?;
            return Ok(());
        }

        file.last_hash = Some(hash.clone());
        file.size = size;
        file.last_write_utc = Some(modified);
        self.db.upsert_file(&file)?;
        let reason = match reason {
            "manual" => SnapshotReason::Manual,
            "initial" => SnapshotReason::Initial,
            "daily" => SnapshotReason::Daily,
            _ => SnapshotReason::Change,
        };
        self.do_snapshot(folder, file, local, reason, Some(&hash)).await
    }

    async fn do_snapshot(
        &self,
        folder: WatchedFolderRow,
        file: FileRow,
        local: PathBuf,
        reason: SnapshotReason,
        known_hash: Option<&str>,
    ) -> anyhow::Result<()> {
        let key = format!("{}|{}", file.folder_id, file.rel_path.to_lowercase());
        {
            let mut in_flight = self.in_flight.lock().await;
            if !in_flight.insert(key.clone()) {
                return Ok(());
            }
        }
        {
            let mut runtime = self.runtime.lock().await;
            runtime.busy += 1;
            runtime.last_error = None;
        }

        let permits = self.settings_snapshot().max_concurrent_uploads.max(1) as usize;
        let _permit = self
            .sem
            .clone()
            .acquire_many_owned(permits as u32)
            .await
            .context("Upload semaphore closed")?;
        let tx = self.transfers.lock().unwrap_or_else(|e| e.into_inner()).begin(&file.rel_path, file.size as u64);

        // Feed live byte counts into the transfer tracker. Uploads hold every permit, so only one
        // file is in flight and a single hook is enough. The UI scales progress against size * 2
        // (the C# SDK read each file twice), so a single pass counts double to reach 100%.
        let progress: Arc<dyn Fn(u64) + Send + Sync> = {
            let transfers = self.transfers.clone();
            let engine = self.clone();
            Arc::new(move |delta: u64| {
                let raise = transfers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .add_bytes(tx, delta.saturating_mul(2));
                if raise {
                    let engine = engine.clone();
                    tokio::spawn(async move { engine.emit_status().await });
                }
            })
        };
        self.mega.set_progress_callback(Some(progress)).await;

        let result = if !self.mega.is_signed_in().await {
            if !self.mega.reauthenticate().await.unwrap_or(false) {
                Err(anyhow!("MEGA not signed in"))
            } else {
                self.runtime.lock().await.session_expired = false;
                self.do_snapshot_inner(&folder, &file, &local, reason, known_hash).await
            }
        } else {
            self.do_snapshot_inner(&folder, &file, &local, reason, known_hash).await
        };

        self.mega.set_progress_callback(None).await;

        match result {
            Ok(()) => {
                self.transfers.lock().unwrap_or_else(|e| e.into_inner()).complete(tx);
                let mut runtime = self.runtime.lock().await;
                runtime.last_sync = Some(now_iso());
                runtime.last_error = None;
            }
            Err(e) => {
                self.transfers.lock().unwrap_or_else(|e| e.into_inner()).fail(tx, &e.to_string());
                let message = e.to_string();
                let mut runtime = self.runtime.lock().await;
                runtime.last_error = Some(message.clone());
                if Self::is_session_error(&message) {
                    runtime.session_expired = true;
                    let engine = self.clone();
                    drop(runtime);
                    tokio::spawn(async move { engine.on_session_lost().await });
                } else {
                    let failures = {
                        let mut f = self.fail_counts.lock().await;
                        let n = f.entry(key.clone()).or_insert(0);
                        *n += 1;
                        *n
                    };
                    let backoff = Self::backoff(failures);
                    if let Ok(Some(mut current)) = self.db.get_file(file.id) {
                        current.state = "Error".to_string();
                        current.pending_snapshot = true;
                        current.next_snapshot_allowed_utc =
                            Some((Utc::now() + backoff).to_rfc3339());
                        current.updated_utc = Some(now_iso());
                        let _ = self.db.upsert_file(&current);
                    }
                    let _ = self.db.add_activity(
                        "error",
                        &format!("Snapshot failed: {}", message),
                        Some(&file.rel_path),
                    );
                }
            }
        }

        self.in_flight.lock().await.remove(&key);
        {
            let mut runtime = self.runtime.lock().await;
            runtime.busy = runtime.busy.saturating_sub(1);
        }
        self.emit_status().await;
        Ok(())
    }

    async fn do_snapshot_inner(
        &self,
        folder: &WatchedFolderRow,
        file: &FileRow,
        local: &Path,
        reason: SnapshotReason,
        known_hash: Option<&str>,
    ) -> anyhow::Result<()> {
        let settings = self.settings_snapshot();
        let size = std::fs::metadata(local)?.len();
        let quota = self.mega.status().await;
        if quota.storage_total > 0 && quota.storage_used + size * 2 > quota.storage_total {
            return Err(anyhow!("MEGA storage is full. Free up space or upgrade your plan; uploads will retry automatically."));
        }
        version::create_snapshot(&self.db, &self.mega, &settings, folder, file, local, reason, known_hash).await
    }

    fn is_session_error(message: &str) -> bool {
        let l = message.to_lowercase();
        l.contains("session") || l.contains("not logged") || l.contains("-15")
    }

    fn backoff(failures: i64) -> chrono::Duration {
        let n = crate::util::clamp(failures, 1, 7);
        chrono::Duration::seconds(30 * (1i64 << (n - 1)))
    }

    async fn on_session_lost(&self) {
        {
            let mut runtime = self.runtime.lock().await;
            if runtime.session_handling {
                return;
            }
            runtime.session_handling = true;
            runtime.session_expired = true;
        }
        self.mega.mark_expired().await;
        let reauthed = self.mega.reauthenticate().await.unwrap_or(false);
        if reauthed {
            let mut runtime = self.runtime.lock().await;
            runtime.session_expired = false;
            runtime.last_error = None;
            drop(runtime);
            let _ = self.db.add_activity("info", "MEGA session expired; signed in again automatically", None);
        } else {
            let _ = self.db.add_activity(
                "warn",
                "MEGA session ended (signed out on another device?). Sign in again to resume backups.",
                None,
            );
            if let Some(app) = self.app.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                let _ = app.emit(
                    "navigate",
                    json!({"page": "account", "action": "sessionExpired"}),
                );
            }
        }
        self.runtime.lock().await.session_handling = false;
        self.emit_status().await;
    }

    pub async fn notify_signed_in(&self) {
        {
            let mut runtime = self.runtime.lock().await;
            runtime.session_expired = false;
            runtime.last_error = None;
        }
        self.fail_counts.lock().await.clear();
        self.emit_status().await;
    }

    async fn initial_scan_all(&self) -> anyhow::Result<()> {
        let folders = self.db.list_folders()?;
        for folder in folders {
            if folder.enabled && Path::new(&folder.local_path).is_dir() {
                self.initial_scan(&folder).await?;
            }
        }
        self.emit_status().await;
        Ok(())
    }

    async fn initial_scan(&self, folder: &WatchedFolderRow) -> anyhow::Result<()> {
        let settings = self.settings_snapshot();
        let root = PathBuf::from(&folder.local_path);
        let scanned = tokio::task::spawn_blocking({
            let settings = settings.clone();
            let root = root.clone();
            move || -> anyhow::Result<Vec<ScannedFile>> {
                let mut out = Vec::new();
                for entry in walkdir::WalkDir::new(&root).into_iter() {
                    let entry = match entry {
                        Ok(e) => e,
                        Err(_) => continue,
                    };
                    if !entry.file_type().is_file() {
                        continue;
                    }
                    let path = entry.path();
                    if is_self_path(path) {
                        continue;
                    }
                    let rel = Self::relative_to(&root, path).context("Scanned file outside folder")?;
                    if is_excluded(&rel, &settings) {
                        continue;
                    }
                    let meta = std::fs::metadata(path)?;
                    out.push(ScannedFile {
                        rel,
                        size: meta.len() as i64,
                        modified: DateTime::<Utc>::from(meta.modified()?).to_rfc3339(),
                        hash: sha256_file(path)?,
                    });
                }
                Ok(out)
            }
        })
        .await
        .context("Scan task failed")??;

        let known = self.db.list_folder_files(folder.id)?;
        let mut seen: HashSet<String> = HashSet::new();
        let mut snapshots: Vec<(FileRow, String)> = Vec::new();
        let mut updates: Vec<FileRow> = Vec::new();
        for item in scanned {
            seen.insert(item.rel.to_lowercase());
            let mut file = match known.iter().find(|f| f.rel_path.eq_ignore_ascii_case(&item.rel)) {
                Some(file) => file.clone(),
                None => FileRow {
                    id: 0,
                    folder_id: folder.id,
                    rel_path: item.rel.clone(),
                    state: "New".to_string(),
                    size: item.size,
                    last_write_utc: Some(item.modified.clone()),
                    last_hash: Some(item.hash.clone()),
                    last_snapshot_hash: None,
                    last_snapshot_utc: None,
                    next_snapshot_allowed_utc: None,
                    pending_snapshot: true,
                    remote_current_node_id: None,
                    deleted_local_utc: None,
                    updated_utc: Some(now_iso()),
                    version_count: 0,
                },
            };
            let needs_snapshot = file.last_snapshot_hash.is_none()
                || file.pending_snapshot
                || file.state == "DeletedLocal"
                || file.last_hash.as_deref() != Some(item.hash.as_str())
                || file.size != item.size;
            let reason = if file.last_snapshot_hash.is_none() || file.state == "DeletedLocal" {
                SnapshotReason::Initial
            } else {
                SnapshotReason::Change
            };
            file.last_hash = Some(item.hash.clone());
            file.size = item.size;
            file.last_write_utc = Some(item.modified);
            file.deleted_local_utc = None;
            file.updated_utc = Some(now_iso());
            if needs_snapshot {
                file.state = "Pending".to_string();
                file.pending_snapshot = true;
            } else {
                file.state = "Synced".to_string();
                file.pending_snapshot = false;
            }
            updates.push(file.clone());
            if needs_snapshot {
                snapshots.push((file, reason.as_str().to_string()));
            }
        }
        self.db.upsert_files_batch(&updates)?;

        let live: Vec<&FileRow> = known
            .iter()
            .filter(|f| f.state != "DeletedLocal" && f.state != "Ignored")
            .collect();
        let missing: Vec<&FileRow> = live
            .iter()
            .filter(|f| {
                !seen.contains(&f.rel_path.to_lowercase())
                    && !crate::util::safe_join(&root, &f.rel_path)
                        .map(|p| p.exists())
                        .unwrap_or(false)
            })
            .copied()
            .collect();
        if missing.len() >= 25 && missing.len() >= live.len().saturating_mul(4) / 5 {
            let mut runtime = self.runtime.lock().await;
            let due = runtime
                .last_mass_warning
                .map(|at| at.elapsed() >= Duration::from_secs(3600))
                .unwrap_or(true);
            if due {
                runtime.last_mass_warning = Some(Instant::now());
                drop(runtime);
                self.db.add_activity(
                    "warn",
                    "Many files are missing; check the drive or folder before syncing deletes",
                    Some(&folder.local_path),
                )?;
            }
        } else {
            for file in missing {
                self.db.mark_deleted(file.id)?;
                self.db.add_activity("info", "Local file missing (kept in MEGA)", Some(&file.rel_path))?;
            }
        }

        for (file, reason) in snapshots {
            let engine = self.clone();
            let folder = folder.clone();
            let local = crate::util::safe_join(&root, &file.rel_path).context("Invalid scan path")?;
            let reason = match reason.as_str() {
                "initial" => SnapshotReason::Initial,
                "manual" => SnapshotReason::Manual,
                "daily" => SnapshotReason::Daily,
                _ => SnapshotReason::Change,
            };
            tokio::spawn(async move {
                let _ = engine.do_snapshot(folder, file, local, reason, None).await;
            });
        }
        Ok(())
    }

    async fn process_pending_due(&self, force: bool) -> anyhow::Result<()> {
        if self.is_paused() && !force {
            return Ok(());
        }
        let settings = self.settings_snapshot();
        let files = if force {
            let mut all = Vec::new();
            for folder in self.db.list_folders()? {
                all.extend(self.db.list_folder_files(folder.id)?);
            }
            all.into_iter()
                .filter(|f| f.pending_snapshot || f.state == "Error" || f.state == "Pending")
                .collect::<Vec<_>>()
        } else {
            self.db.list_pending_due(&now_iso())?
        };
        for file in files {
            let folder = match self.db.get_folder(file.folder_id)? {
                Some(f) => f,
                None => continue,
            };
            if !folder.enabled && !force {
                continue;
            }
            let local = crate::util::safe_join(Path::new(&folder.local_path), &file.rel_path)
                .context("Invalid pending file path")?;
            if is_self_path(&local) || is_excluded(&file.rel_path, &settings) {
                self.db.mark_ignored(file.id)?;
                continue;
            }
            if !Path::new(&folder.local_path).is_dir() {
                continue;
            }
            if !local.is_file() {
                self.db.mark_deleted(file.id)?;
                continue;
            }
            let engine = self.clone();
            tokio::spawn(async move {
                let _ = engine.process_file(folder.id, &file.rel_path, "change", force).await;
            });
        }
        Ok(())
    }

    async fn maintenance(&self) {
        if self.mega.is_signed_in().await {
            if let Err(e) = version::purge_expired(&self.db, &self.mega, &self.settings_snapshot()).await {
                logger::log("warn", &format!("Recycle purge failed: {}", e), None);
            }
            let folders = self.db.list_folders().unwrap_or_default();
            for folder in folders {
                let files = self.db.list_folder_files(folder.id).unwrap_or_default();
                for file in files.into_iter().take(20) {
                    if let Err(e) = version::prune(&self.db, &self.mega, &file, &self.settings_snapshot()).await {
                        logger::log("warn", &format!("Prune failed: {}", e), None);
                    }
                }
            }
            self.migrate_remote_root().await;
        }
        self.emit_status().await;
    }

    async fn migrate_remote_root(&self) {
        let settings = self.settings_snapshot();
        let mut roots: Vec<String> = vec![settings.remote_root.clone()];
        for folder in self.db.list_folders().unwrap_or_default() {
            roots.push(folder.remote_root);
        }
        let mut all_done = true;
        for old in roots {
            if !crate::util::is_legacy_remote_root(&old) {
                continue;
            }
            match self.mega.rename_folder(&old, REMOTE_ROOT).await {
                Ok(true) => {
                    let _ = self.db.rename_remote_root(&old, REMOTE_ROOT);
                    let _ = self.db.add_activity("info", "Moved old MEGA backup folder", Some(&old));
                }
                Ok(false) => {
                    let _ = self.db.rename_remote_root(&old, REMOTE_ROOT);
                }
                Err(e) => {
                    all_done = false;
                    logger::log("warn", &format!("Could not migrate remote folder: {}", e), None);
                }
            }
        }
        if all_done && crate::util::is_legacy_remote_root(&settings.remote_root) {
            let mut updated = settings;
            updated.remote_root = REMOTE_ROOT.to_string();
            *self.settings.lock().unwrap_or_else(|e| e.into_inner()) = updated.clone();
            let _ = settings::save_settings(&updated);
            let _ = settings::save_to_db(&self.db, &updated);
        }
    }

    pub async fn set_paused(&self, paused: bool) -> anyhow::Result<()> {
        {
            let mut settings = self.settings.lock().unwrap_or_else(|e| e.into_inner());
            settings.paused = paused;
            let snapshot = settings.clone();
            settings::save_settings(&snapshot)?;
            settings::save_to_db(&self.db, &snapshot)?;
        }
        self.db.add_activity("info", if paused { "Sync paused" } else { "Sync resumed" }, None)?;
        self.emit_status().await;
        Ok(())
    }

    /// Deletes a file or sub-folder of a backed-up folder from this PC (into the Recycle Bin) and
    /// files it in the app's Recycle bin. Nothing is removed from MEGA here: versions stay until the
    /// item is purged from the bin, exactly as when a file is deleted outside the app.
    pub async fn delete_entry(&self, folder_id: i64, kind: &str, rel: &str) -> anyhow::Result<Value> {
        let folder = self.db.get_folder(folder_id)?.context("Backup folder not found")?;
        let rel = normalize_rel(rel);
        if rel.is_empty() {
            return Err(anyhow!(
                "To stop backing up a whole folder use \"Remove from backup\"; it cannot be deleted from here"
            ));
        }
        let root = PathBuf::from(crate::util::strip_verbatim(&folder.local_path));
        if !root.is_dir() {
            return Err(anyhow!("This folder is not available on this PC, so its files cannot be deleted from here"));
        }
        let local = crate::util::safe_join(&root, &rel).context("Invalid path")?;
        match kind {
            "file" | "folder" => {}
            _ => return Err(anyhow!("Unknown item type")),
        }
        if local.exists() {
            crate::recycle::move_to_recycle_bin(&local)?;
        }
        let count = if kind == "file" {
            match self.db.get_file_by_rel(folder_id, &rel)? {
                Some(file) if file.state != "DeletedLocal" => {
                    self.db.mark_deleted(file.id)?;
                    1
                }
                _ => 0,
            }
        } else {
            self.db.mark_deleted_by_prefix(folder_id, &rel)?
        };
        self.db.add_activity(
            "info",
            "Deleted from this PC; older versions are kept on MEGA in the Recycle bin",
            Some(&rel),
        )?;
        self.emit_status().await;
        Ok(json!({ "deleted": count }))
    }

    pub async fn add_folder(&self, path: &str) -> anyhow::Result<Value> {
        let full = crate::util::strip_verbatim(
            &std::fs::canonicalize(path)
                .unwrap_or_else(|_| PathBuf::from(path))
                .to_string_lossy(),
        );
        if !Path::new(&full).is_dir() {
            return Err(anyhow!("Folder does not exist"));
        }
        let root = self.settings_snapshot().remote_root;
        let id = self.db.add_folder(&full, &root)?;
        self.db.add_activity("info", "Backup folder added", Some(&full))?;
        self.ensure_watchers().await;
        if let Some(folder) = self.db.get_folder(id)? {
            let engine = self.clone();
            tokio::spawn(async move {
                let _ = engine.initial_scan(&folder).await;
            });
        }
        Ok(self.status(false).await)
    }

    pub async fn remove_folder(&self, id: i64) -> anyhow::Result<Value> {
        self.watchers.lock().await.remove(&id);
        self.db.remove_folder(id)?;
        self.db.add_activity("info", "Backup folder removed", None)?;
        Ok(self.status(false).await)
    }

    pub async fn scan_now(&self, folder_id: Option<i64>) -> anyhow::Result<Value> {
        {
            let mut runtime = self.runtime.lock().await;
            runtime.scanning = true;
            runtime.last_error = None;
        }
        let result = match folder_id {
            Some(id) => match self.db.get_folder(id)? {
                Some(folder) => self.initial_scan(&folder).await,
                None => Err(anyhow!("Backup folder not found")),
            },
            None => self.initial_scan_all().await,
        };
        if let Err(e) = result {
            self.runtime.lock().await.last_error = Some(e.to_string());
        }
        if self.mega.is_signed_in().await {
            let _ = self.process_pending_due(true).await;
        }
        self.runtime.lock().await.last_sync = Some(now_iso());
        self.runtime.lock().await.scanning = false;
        self.db.add_activity("info", "Scan completed", None)?;
        self.emit_status().await;
        Ok(self.status(false).await)
    }

    pub async fn relocate_folder(&self, id: i64, new_path: &str, download_first: bool) -> anyhow::Result<Value> {
        let folder = self.db.get_folder(id)?.context("Backup folder not found")?;
        let full = PathBuf::from(new_path);
        if is_self_path(&full) {
            return Err(anyhow!("Cannot use the app data folder"));
        }
        if download_first {
            if !self.mega.is_signed_in().await {
                return Err(anyhow!("Sign in to MEGA first."));
            }
            std::fs::create_dir_all(&full)?;
            let _ = version::rewind_folder(
                &self.db,
                &self.mega,
                &folder,
                "",
                Utc::now(),
                &full,
            )
            .await?;
        } else {
            std::fs::create_dir_all(&full)?;
        }
        self.db.relink_folder(id, &full.to_string_lossy())?;
        self.watchers.lock().await.remove(&id);
        self.ensure_watchers().await;
        self.db.add_activity("info", "Backup folder relocated", Some(&full.to_string_lossy()))?;
        if let Some(folder) = self.db.get_folder(id)? {
            let engine = self.clone();
            tokio::spawn(async move {
                let _ = engine.initial_scan(&folder).await;
            });
        }
        Ok(self.status(false).await)
    }

    pub async fn restore_version(&self, version_id: i64, destination: &Path) -> anyhow::Result<Value> {
        if !self.mega.is_signed_in().await {
            return Err(anyhow!("Sign in to MEGA first."));
        }
        version::restore_version(&self.db, &self.mega, version_id, destination).await?;
        Ok(json!({"ok": true, "path": destination.to_string_lossy()}))
    }

    pub async fn restore_file_at(&self, file_id: i64, target: DateTime<Utc>, destination: &Path) -> anyhow::Result<Value> {
        if !self.mega.is_signed_in().await {
            return Err(anyhow!("Sign in to MEGA first."));
        }
        let version = self
            .db
            .latest_version_on_or_before(file_id, &target.to_rfc3339())?
            .context("No version exists at that time")?;
        version::restore_version(&self.db, &self.mega, version.id, destination).await?;
        Ok(json!({"ok": true, "path": destination.to_string_lossy(), "versionId": version.id}))
    }

    pub async fn rewind_to_date(
        &self,
        folder_id: i64,
        target: DateTime<Utc>,
        restore_root: &Path,
        prefix: &str,
    ) -> anyhow::Result<Value> {
        if !self.mega.is_signed_in().await {
            return Err(anyhow!("Sign in to MEGA first."));
        }
        let folder = self.db.get_folder(folder_id)?.context("Backup folder not found")?;
        let restored = version::rewind_folder(&self.db, &self.mega, &folder, prefix, target, restore_root).await?;
        Ok(json!({"ok": true, "restored": restored, "restoreRoot": restore_root.to_string_lossy()}))
    }

    pub async fn bin_restore(&self, ids: &[i64]) -> anyhow::Result<()> {
        if !self.mega.is_signed_in().await {
            return Err(anyhow!("Sign in to MEGA first."));
        }
        for id in ids {
            version::restore_deleted(&self.db, &self.mega, *id).await?;
        }
        self.emit_status().await;
        Ok(())
    }

    pub async fn bin_purge(&self, ids: &[i64]) -> anyhow::Result<()> {
        if !self.mega.is_signed_in().await {
            return Err(anyhow!("Sign in to MEGA first."));
        }
        for id in ids {
            version::purge(&self.db, &self.mega, *id).await?;
        }
        self.emit_status().await;
        Ok(())
    }

    pub async fn snapshot_now(&self, file_id: i64) -> anyhow::Result<Value> {
        if !self.mega.is_signed_in().await {
            return Err(anyhow!("Sign in to MEGA first."));
        }
        let file = self.db.get_file(file_id)?.context("File not found")?;
        let folder = self.db.get_folder(file.folder_id)?.context("Folder not found")?;
        let local = crate::util::safe_join(Path::new(&folder.local_path), &file.rel_path)
            .context("Invalid file path")?;
        self.do_snapshot(folder, file, local, SnapshotReason::Manual, None).await?;
        Ok(self.status(false).await)
    }

    pub async fn status(&self, popup: bool) -> Value {
        let settings = self.settings_snapshot();
        let mega = self.mega.status().await;
        let runtime = self.runtime.lock().await.clone();
        let signed_in = mega.signed_in;
        let pending = if signed_in { self.db.count_pending().unwrap_or(0) } else { 0 };
        let folders = if signed_in {
            self.db.list_folders().unwrap_or_default()
        } else {
            Vec::new()
        };
        let recent = if signed_in {
            self.db.recent_activity(60).unwrap_or_default()
        } else {
            Vec::new()
        };
        let transfers = if signed_in {
            self.transfers.lock().unwrap_or_else(|e| e.into_inner()).snapshot()
        } else {
            Vec::new()
        };
        let active = if signed_in {
            self.transfers.lock().unwrap_or_else(|e| e.into_inner()).active_count()
        } else {
            0
        };

        let storage_full = signed_in && mega.storage_total > 0 && mega.storage_used >= mega.storage_total;
        let (status, status_text) = if !signed_in && (runtime.session_expired || mega.session_expired) {
            (3, "Session expired - sign in again".to_string())
        } else if !signed_in {
            (0, "Sign in to MEGA".to_string())
        } else if settings.paused {
            (2, "Paused".to_string())
        } else if let Some(error) = runtime.last_error.as_deref() {
            (3, format!("Error: {}", error))
        } else if self.is_syncing().await {
            (1, "Syncing...".to_string())
        } else {
            (0, "Up to date".to_string())
        };

        let mut settings_json = serde_json::to_value(&settings).unwrap_or_else(|_| json!({}));
        settings_json["storageUsed"] = json!(if signed_in { mega.storage_used } else { 0 });
        settings_json["storageTotal"] = json!(if signed_in { mega.storage_total } else { 0 });
        settings_json["transferred"] = json!(if signed_in { mega.storage_sent } else { 0 });
        settings_json["allTransfers"] = json!(active);

        json!({
            "status": status,
            "statusText": status_text,
            "accountEmail": if popup { Value::Null } else { mega.email.clone().map(Value::String).unwrap_or(Value::Null) },
            "savedEmail": mega.saved_email.clone().map(Value::String).unwrap_or(Value::Null),
            "signedIn": mega.signed_in,
            "sessionExpired": mega.session_expired || runtime.session_expired,
            "pendingCount": pending,
            "lastSyncUtc": if signed_in {
                runtime.last_sync.or_else(|| self.db.last_snapshot_overall().ok().flatten().map(|v| v.to_rfc3339()))
            } else {
                None
            },
            "lastError": if signed_in { runtime.last_error.clone().map(Value::String).unwrap_or(Value::Null) } else { Value::Null },
            "folders": folders,
            "settings": settings_json,
            "recent": recent,
            "transfers": transfers,
            "activeTransfers": active,
            "storageFull": storage_full
        })
    }

    pub async fn emit_status(&self) {
        let full = self.status(false).await;
        if let Some(app) = self.app.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            // The global event is deliberately sanitized: the tray popup listens to it too, so it
            // must never carry the signed-in account address. Main gets the full payload by target.
            let mut public = full.clone();
            public["accountEmail"] = Value::Null;
            let _ = app.emit("status", public);
            let mut main = full;
            main["hostTarget"] = json!("main");
            let _ = app.emit_to("main", "status", main);
        }
    }
}

impl Clone for SyncEngine {
    fn clone(&self) -> Self {
        Self {
            db: self.db.clone(),
            mega: self.mega.clone(),
            settings: self.settings.clone(),
            transfers: self.transfers.clone(),
            runtime: self.runtime.clone(),
            sem: self.sem.clone(),
            watchers: self.watchers.clone(),
            events_tx: self.events_tx.clone(),
            events_rx: Mutex::new(None),
            debounce: self.debounce.clone(),
            in_flight: self.in_flight.clone(),
            fail_counts: self.fail_counts.clone(),
            started: self.started.clone(),
            app: self.app.clone(),
        }
    }
}
