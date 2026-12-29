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

/// How long after a file disappears a newly appearing file with identical content in the same
/// folder is treated as the same file renamed or moved.
const RENAME_DETECT_MINUTES: i64 = 30;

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
    prune_offsets: HashMap<i64, usize>,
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
            prune_offsets: HashMap::new(),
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
    /// Upload concurrency limiter. One permit is held per upload; the semaphore is replaced when
    /// the `max_concurrent_uploads` setting changes.
    sem: Arc<Mutex<Arc<Semaphore>>>,
    watchers: Arc<Mutex<HashMap<i64, RecommendedWatcher>>>,
    events_tx: mpsc::UnboundedSender<Event>,
    events_rx: Mutex<Option<mpsc::UnboundedReceiver<Event>>>,
    debounce: Arc<Mutex<HashMap<(i64, String), Instant>>>,
    /// Folders whose directory tree changed and that need one (coalesced) rescan, with the time
    /// it becomes due. Without this, unpacking a large archive would start one full scan per
    /// created directory.
    rescan_due: Arc<Mutex<HashMap<i64, Instant>>>,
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
        let concurrency = crate::util::clamp(
            settings.lock().unwrap_or_else(|e| e.into_inner()).max_concurrent_uploads,
            1,
            16,
        );
        Self {
            db,
            mega,
            settings,
            transfers,
            runtime: Arc::new(Mutex::new(RuntimeState::default())),
            sem: Arc::new(Mutex::new(Arc::new(Semaphore::new(concurrency as usize)))),
            watchers: Arc::new(Mutex::new(HashMap::new())),
            events_tx,
            events_rx: Mutex::new(Some(events_rx)),
            debounce: Arc::new(Mutex::new(HashMap::new())),
            rescan_due: Arc::new(Mutex::new(HashMap::new())),
            in_flight: Arc::new(Mutex::new(HashSet::new())),
            fail_counts: Arc::new(Mutex::new(HashMap::new())),
            started: Arc::new(AtomicBool::new(false)),
            app: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// Applies a changed `max_concurrent_uploads` setting to new uploads. Uploads already running
    /// keep their permit until they finish; the new limit applies from the next one.
    pub async fn update_concurrency(&self, permits: u32) {
        let permits = crate::util::clamp(permits, 1, 16) as usize;
        *self.sem.lock().await = Arc::new(Semaphore::new(permits));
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
        let mut schedule_was_open = true;
        loop {
            tick.tick().await;
            if let Err(e) = self.drain_events().await {
                logger::log("warn", &format!("File event handling failed: {}", e), None);
            }
            if let Err(e) = self.process_debounced().await {
                logger::log("warn", &format!("Debounced file handling failed: {}", e), None);
            }
            if let Err(e) = self.process_rescans().await {
                logger::log("warn", &format!("Directory rescan failed: {}", e), None);
            }
            self.ensure_watchers().await;

            let schedule_open = settings::within_active_hours(
                &self.settings_snapshot(),
                settings::local_hour_now(),
            );
            if schedule_open && !schedule_was_open {
                // The active-hours window just opened: catch up on everything that changed while
                // automatic backups were paused, without waiting for the next reconcile.
                last_reconcile = Instant::now() - Duration::from_secs(20 * 60);
                let engine = self.clone();
                tokio::spawn(async move {
                    if let Err(e) = engine.initial_scan_all().await {
                        logger::log("warn", &format!("Scheduled catch-up scan failed: {}", e), None);
                    }
                });
            }
            schedule_was_open = schedule_open;

            if !self.is_paused() && !self.waiting_for_signin().await && schedule_open {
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

    /// Returns `path` relative to `root` (with `/` separators), or `None` when `path` is not
    /// inside `root`. The comparison is ASCII-case-insensitive like Windows paths, but the
    /// returned path keeps the real casing from disk. Earlier code lowercased both sides and then
    /// sliced the original string with the lowercased length, which garbled paths containing
    /// non-ASCII characters whose lowercase form has a different byte length (e.g. `İ`).
    fn relative_to(root: &Path, path: &Path) -> Option<String> {
        let root_text = root.to_string_lossy().replace('/', "\\");
        let path_text = path.to_string_lossy().replace('/', "\\");
        let root_trimmed = root_text.trim_end_matches('\\');
        if root_trimmed.is_empty() {
            return None;
        }
        let root_bytes = root_trimmed.as_bytes();
        let path_bytes = path_text.as_bytes();
        if path_bytes.len() <= root_bytes.len() {
            return None;
        }
        if !path_bytes[..root_bytes.len()].eq_ignore_ascii_case(root_bytes) {
            return None;
        }
        if path_bytes[root_bytes.len()] != b'\\' {
            return None;
        }
        let rel = &path_text[root_bytes.len() + 1..];
        let rel = normalize_rel(rel);
        if rel.is_empty() {
            None
        } else {
            Some(rel)
        }
    }

    async fn drain_events(&self) -> anyhow::Result<()> {
        let folders = self.db.list_folders()?;
        let mut rx_guard = self.events_rx.lock().await;
        let Some(rx) = rx_guard.as_mut() else {
            return Ok(());
        };
        while let Ok(event) = rx.try_recv() {
            let removed = matches!(event.kind, EventKind::Remove(_));
            let is_dir_event = matches!(
                event.kind,
                EventKind::Create(notify::event::CreateKind::Folder)
                    | EventKind::Remove(notify::event::RemoveKind::Folder)
            );
            let settings = self.settings_snapshot();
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
                    if rel.is_empty() {
                        continue;
                    }
                    let directory = path.is_dir() || is_dir_event;
                    let excluded = is_excluded(&rel, &settings);
                    if excluded && !removed {
                        continue;
                    }
                    let removed_path = removed
                        || !path.exists()
                        || matches!(event.kind, EventKind::Modify(notify::event::ModifyKind::Name(notify::event::RenameMode::From)));
                    if directory && !removed_path {
                        // New directory (or a file moved into a directory): one coalesced rescan
                        // of the folder picks up everything inside it after the tree settles.
                        self.rescan_due
                            .lock()
                            .await
                            .entry(folder.id)
                            .or_insert_with(|| Instant::now() + Duration::from_secs(10));
                        continue;
                    }
                    if removed_path {
                        // Deletions are recorded quickly so the UI's Recycle bin is up to date,
                        // and they still go through the debounce queue (a rename emits a delete
                        // for the old name followed by events for the new one).
                        let fs_event = FsEvent {
                            folder_id: folder.id,
                            rel: rel.clone(),
                            removed: true,
                            directory,
                        };
                        let engine = self.clone();
                        tokio::spawn(async move {
                            let _ = engine.handle_fs_event(fs_event).await;
                        });
                    }
                    if !excluded {
                        // Content changes wait for the debounce window before anything is hashed
                        // or uploaded, so a file being written is not snapshotted mid-save.
                        self.debounce.lock().await.insert(
                            (folder.id, rel),
                            Instant::now() + Duration::from_secs(settings.debounce_seconds as u64),
                        );
                    }
                    break;
                }
            }
        }
        Ok(())
    }

    async fn process_rescans(&self) -> anyhow::Result<()> {
        let now = Instant::now();
        let due: Vec<i64> = {
            let mut map = self.rescan_due.lock().await;
            let due: Vec<i64> = map.iter().filter(|(_, at)| **at <= now).map(|(id, _)| *id).collect();
            for id in &due {
                map.remove(id);
            }
            due
        };
        if due.is_empty() {
            return Ok(());
        }
        if self.is_paused() || self.waiting_for_signin().await {
            // Try again later rather than dropping the rescan.
            let mut map = self.rescan_due.lock().await;
            for id in due {
                map.entry(id).or_insert_with(|| Instant::now() + Duration::from_secs(30));
            }
            return Ok(());
        }
        for folder_id in due {
            if let Some(folder) = self.db.get_folder(folder_id)? {
                if folder.enabled && Path::new(&folder.local_path).is_dir() {
                    if let Err(e) = self.initial_scan(&folder).await {
                        logger::log("warn", &format!("Directory rescan failed: {}", e), Some(&folder.local_path));
                    }
                }
            }
        }
        Ok(())
    }

    async fn handle_fs_event(&self, event: FsEvent) -> anyhow::Result<()> {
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

    /// Inserts a new file row and returns it with its assigned id.
    fn new_file_row(
        &self,
        folder_id: i64,
        rel: &str,
        size: i64,
        modified: &str,
        hash: &str,
    ) -> anyhow::Result<FileRow> {
        let file = FileRow {
            id: 0,
            folder_id,
            rel_path: rel.to_string(),
            state: "New".to_string(),
            size,
            last_write_utc: Some(modified.to_string()),
            last_hash: Some(hash.to_string()),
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
        self.db.get_file(id)?.context("Could not read file row")
    }

    async fn process_file(&self, folder_id: i64, rel: &str, reason: &str, forced: bool) -> anyhow::Result<()> {
        let settings = self.settings_snapshot();
        if settings.paused && !forced {
            return Ok(());
        }
        // Active-hours schedule: outside the chosen window automatic work waits. Manual actions
        // (forced scans, snapshots, retries) always go through.
        if !forced
            && reason != "manual"
            && !settings::within_active_hours(&settings, settings::local_hour_now())
        {
            return Ok(());
        }
        if let Some((expected, current)) = self.import_account_mismatch().await {
            let msg = format!(
                "Uploads blocked: this vault was imported from {}, but you are signed in as {}. Sign in as {} to resume.",
                expected, current, expected
            );
            let mut runtime = self.runtime.lock().await;
            if runtime.last_error.as_deref() != Some(msg.as_str()) {
                runtime.last_error = Some(msg);
            }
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

        // Stat, settle, stat again and hash on a blocking thread: hashing a large file can take
        // seconds and must not stall the async runtime that also serves the UI and uploads.
        enum Probe {
            Unstable,
            Ready { size: i64, modified: String, hash: String },
        }
        let probe = {
            let local = local.clone();
            tokio::task::spawn_blocking(move || -> anyhow::Result<Probe> {
                let before = crate::util::metadata(&local)?;
                std::thread::sleep(Duration::from_millis(250));
                let after = match crate::util::metadata(&local) {
                    Ok(m) => m,
                    Err(_) => return Ok(Probe::Unstable),
                };
                if before.len() != after.len() || before.modified()? != after.modified()? {
                    return Ok(Probe::Unstable);
                }
                let hash = sha256_file(&local)?;
                Ok(Probe::Ready {
                    size: after.len() as i64,
                    modified: DateTime::<Utc>::from(after.modified()?).to_rfc3339(),
                    hash,
                })
            })
            .await
            .context("File probe task failed")??
        };
        let (size, modified, hash) = match probe {
            Probe::Ready { size, modified, hash } => (size, modified, hash),
            Probe::Unstable => {
                // Still being written: re-queue through the debounce map instead of recursing,
                // so the periodic debounce pass picks it up once it has settled.
                self.debounce
                    .lock()
                    .await
                    .insert((folder_id, rel.clone()), Instant::now() + Duration::from_secs(2));
                return Ok(());
            }
        };
        let mut file = match self.db.get_file_by_rel(folder_id, &rel)? {
            Some(mut file) => {
                if file.rel_path != rel {
                    // Same file, different letter case (`Notes.txt` -> `notes.txt`): Windows paths
                    // are case-insensitive, so the row must be renamed rather than duplicated.
                    self.db.rename_file_path(file.id, &rel)?;
                    file.rel_path = rel.clone();
                    let _ = self.db.add_activity(
                        "info",
                        &format!("Name case changed: {}", rel),
                        Some(&rel),
                    );
                }
                file
            }
            None => {
                // Rename detection: a file whose content (hash and size) matches a file that was
                // moved away or deleted in this folder within the last half hour is treated as the
                // same file under a new name. Its row is revived, so version history and the
                // remote link carry over and identical content is not uploaded again.
                let since = (Utc::now() - chrono::Duration::minutes(RENAME_DETECT_MINUTES)).to_rfc3339();
                if let Some(moved) = self
                    .db
                    .find_recent_deleted_by_hash(folder_id, &hash, size, &since)?
                {
                    if self.db.rename_file_path(moved.id, &rel).is_ok() {
                        let mut revived = moved;
                        revived.rel_path = rel.clone();
                        revived.deleted_local_utc = None;
                        let _ = self.db.add_activity(
                            "info",
                            &format!("Rename or move detected: {}", rel),
                            Some(&rel),
                        );
                        revived
                    } else {
                        self.new_file_row(folder_id, &rel, size, &modified, &hash)?
                    }
                } else {
                    self.new_file_row(folder_id, &rel, size, &modified, &hash)?
                }
            }
        };

        // "Max file size to upload" setting: files above the limit are skipped (never uploaded)
        // and recorded once in Activity so the user knows why they are missing in MEGA.
        let max_upload_bytes = settings.max_upload_size_mb as i64 * 1024 * 1024;
        if max_upload_bytes > 0 && size > max_upload_bytes {
            if file.state != "TooLarge" || file.pending_snapshot {
                file.state = "TooLarge".to_string();
                file.size = size;
                file.last_hash = Some(hash);
                file.last_write_utc = Some(modified);
                file.pending_snapshot = false;
                file.deleted_local_utc = None;
                file.updated_utc = Some(now_iso());
                self.db.upsert_file(&file)?;
                self.db.add_activity(
                    "info",
                    &format!(
                        "Not uploaded: larger than the {} MB limit set in Settings (files over the limit are skipped)",
                        settings.max_upload_size_mb
                    ),
                    Some(&rel),
                )?;
            }
            return Ok(());
        }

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
        // Last line of defence: never upload anything into an account other than the one this
        // vault was imported from. The file stays pending and uploads once the right account
        // signs in. (All callers check earlier too; this covers direct snapshot spawns.)
        if let Some((expected, current)) = self.import_account_mismatch().await {
            let msg = format!(
                "Uploads blocked: this vault was imported from {}, but you are signed in as {}. Sign in as {} to resume.",
                expected, current, expected
            );
            let mut runtime = self.runtime.lock().await;
            if runtime.last_error.as_deref() != Some(msg.as_str()) {
                runtime.last_error = Some(msg);
            }
            return Ok(());
        }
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

        // Register the upload as queued so it shows up immediately, then wait for a free slot.
        // One permit per upload, so up to `max_concurrent_uploads` files upload in parallel.
        let tx = self
            .transfers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .queue(file.id, file.folder_id, &file.rel_path, file.size.max(0) as u64);
        self.emit_status().await;
        let sem = self.sem.lock().await.clone();
        let permit = sem.acquire_owned().await;
        let outcome: Result<(), anyhow::Error> = match permit {
            Err(_) => Err(anyhow!("Upload queue was closed")),
            Ok(_permit) => {
                if self.is_paused() {
                    self.transfers
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .cancel(tx);
                    self.defer_after_cancel(&file, &key).await;
                    Ok(())
                } else {
                    self.run_upload(&folder, &file, &local, reason, known_hash, &key, tx)
                        .await
                }
            }
        };
        // `outcome` is handled inside run_upload for every real upload; only a closed queue gets
        // here with an error.
        if let Err(e) = outcome {
            self.transfers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .fail(tx, &e.to_string());
        }

        self.in_flight.lock().await.remove(&key);
        {
            let mut runtime = self.runtime.lock().await;
            runtime.busy = runtime.busy.saturating_sub(1);
        }
        self.emit_status().await;
        Ok(())
    }

    /// Runs one queued transfer: starts it, uploads with live progress, and records the result
    /// (done, failed with backoff, cancelled, or session lost).
    async fn run_upload(
        &self,
        folder: &WatchedFolderRow,
        file: &FileRow,
        local: &Path,
        reason: SnapshotReason,
        known_hash: Option<&str>,
        key: &str,
        tx: i64,
    ) -> anyhow::Result<()> {
        let cancelled_before_start = {
            let mut transfers = self.transfers.lock().unwrap_or_else(|e| e.into_inner());
            if transfers.is_cancelled(tx) {
                true
            } else {
                transfers.start(tx);
                false
            }
        };
        if cancelled_before_start {
            // Cancelled while waiting for a slot: never touch MEGA.
            self.defer_after_cancel(file, key).await;
            return Ok(());
        }
        self.emit_status().await;

        // Feed this upload's live byte counts into the transfer tracker. The callback is passed to
        // this upload only, so several uploads can run at once without mixing up their progress.
        // The UI scales progress against size * 2 (the legacy SDK read each file twice), so a
        // single pass counts double to reach 100%. Returning `false` aborts the upload when the
        // user cancelled this transfer.
        let progress: Arc<dyn Fn(u64) -> bool + Send + Sync> = {
            let transfers = self.transfers.clone();
            let engine = self.clone();
            Arc::new(move |delta: u64| {
                let mut tracker = transfers.lock().unwrap_or_else(|e| e.into_inner());
                if tracker.is_cancelled(tx) {
                    return false;
                }
                let raise = tracker.add_bytes(tx, delta.saturating_mul(2));
                drop(tracker);
                if raise {
                    let engine = engine.clone();
                    tokio::spawn(async move { engine.emit_status().await });
                }
                true
            })
        };

        let result = if !self.mega.is_signed_in().await {
            if !self.mega.reauthenticate().await.unwrap_or(false) {
                Err(anyhow!("MEGA not signed in"))
            } else {
                self.runtime.lock().await.session_expired = false;
                self.do_snapshot_inner(folder, file, local, reason, known_hash, Some(progress.clone())).await
            }
        } else {
            self.do_snapshot_inner(folder, file, local, reason, known_hash, Some(progress.clone())).await
        };

        let cancelled = self
            .transfers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_cancelled(tx);
        match result {
            Ok(()) if !cancelled => {
                self.transfers.lock().unwrap_or_else(|e| e.into_inner()).complete(tx);
                // A success clears earlier failures so the next hiccup starts with a short backoff.
                self.fail_counts.lock().await.remove(key);
                let mut runtime = self.runtime.lock().await;
                runtime.last_sync = Some(now_iso());
                runtime.last_error = None;
            }
            Ok(()) => {
                // Upload finished at the same moment the user pressed Cancel: the data is already
                // in MEGA, so record it as done rather than pretending it was cancelled.
                self.transfers.lock().unwrap_or_else(|e| e.into_inner()).complete(tx);
                self.fail_counts.lock().await.remove(key);
                let mut runtime = self.runtime.lock().await;
                runtime.last_sync = Some(now_iso());
                runtime.last_error = None;
            }
            Err(_) if cancelled => {
                // The user stopped this upload. The tracker already shows "cancelled"; the file
                // stays pending and is picked up again after the snapshot cooldown (or on Retry).
                self.defer_after_cancel(file, key).await;
            }
            Err(e) => {
                let session = crate::mega::is_session_error(&e);
                let message = e.to_string();
                self.transfers.lock().unwrap_or_else(|e| e.into_inner()).fail(tx, &message);
                let mut runtime = self.runtime.lock().await;
                runtime.last_error = Some(message.clone());
                if session {
                    runtime.session_expired = true;
                    let engine = self.clone();
                    drop(runtime);
                    tokio::spawn(async move { engine.on_session_lost().await });
                } else {
                    let failures = {
                        let mut f = self.fail_counts.lock().await;
                        let n = f.entry(key.to_string()).or_insert(0);
                        *n += 1;
                        *n
                    };
                    let backoff = Self::backoff(failures);
                    // With automatic retry switched off the file stays failed (not pending) until
                    // the user presses Retry or the file changes again.
                    let auto_retry = self.settings_snapshot().auto_retry_uploads;
                    if let Ok(Some(mut current)) = self.db.get_file(file.id) {
                        current.state = "Error".to_string();
                        current.pending_snapshot = auto_retry;
                        current.next_snapshot_allowed_utc = if auto_retry {
                            Some((Utc::now() + backoff).to_rfc3339())
                        } else {
                            None
                        };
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
        Ok(())
    }

    /// After a user cancel/pause the change is kept pending. When paused we leave it ready to
    /// resume immediately; when cancelled manually we apply a short cooldown to avoid a tight loop.
    async fn defer_after_cancel(&self, file: &FileRow, key: &str) {
        let paused = self.is_paused();
        let cooldown = self.settings_snapshot().snapshot_cooldown_minutes.max(5) as i64;
        if let Ok(Some(mut current)) = self.db.get_file(file.id) {
            current.state = "Pending".to_string();
            current.pending_snapshot = true;
            current.next_snapshot_allowed_utc = if paused {
                None
            } else {
                Some((Utc::now() + chrono::Duration::minutes(cooldown)).to_rfc3339())
            };
            current.updated_utc = Some(now_iso());
            let _ = self.db.upsert_file(&current);
        }
        self.fail_counts.lock().await.remove(key);
        let msg = if paused {
            "Upload paused; it will resume when sync resumes.".to_string()
        } else {
            format!("Upload cancelled; it will be retried in about {} minutes or when you press Retry", cooldown)
        };
        let _ = self.db.add_activity("info", &msg, Some(&file.rel_path));
    }

    /// Cancels a queued or running transfer. Returns true when the transfer was still running.
    pub async fn cancel_transfer(&self, transfer_id: i64) -> bool {
        let cancelled = self
            .transfers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel(transfer_id);
        if cancelled {
            self.emit_status().await;
        }
        cancelled
    }

    /// Retries a failed or cancelled transfer right away, ignoring its backoff and cooldown.
    pub async fn retry_transfer(&self, transfer_id: i64) -> anyhow::Result<Value> {
        if !self.mega.is_signed_in().await {
            return Err(anyhow!("Sign in to MEGA first."));
        }
        let item = self
            .transfers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(transfer_id)
            .context("Transfer not found (it may have scrolled out of the list)")?;
        if item.state == "active" || item.state == "queued" || item.state == "done" {
            return Ok(self.status(false).await);
        }
        let file = self.db.get_file(item.file_id)?.context("File not found")?;
        let folder = self.db.get_folder(item.folder_id)?.context("Folder not found")?;
        let local = crate::util::safe_join(Path::new(&folder.local_path), &file.rel_path)
            .context("Invalid file path")?;
        if !local.is_file() {
            return Err(anyhow!("The local file no longer exists"));
        }
        let mut file = file;
        file.pending_snapshot = true;
        file.next_snapshot_allowed_utc = None;
        file.updated_utc = Some(now_iso());
        self.db.upsert_file(&file)?;
        let engine = self.clone();
        tokio::spawn(async move {
            let _ = engine.do_snapshot(folder, file, local, SnapshotReason::Manual, None).await;
        });
        Ok(self.status(false).await)
    }

    async fn do_snapshot_inner(
        &self,
        folder: &WatchedFolderRow,
        file: &FileRow,
        local: &Path,
        reason: SnapshotReason,
        known_hash: Option<&str>,
        progress: Option<Arc<dyn Fn(u64) -> bool + Send + Sync>>,
    ) -> anyhow::Result<()> {
        let settings = self.settings_snapshot();
        let size = crate::util::metadata_async(local).await?.len();
        // Cached quota: the account card is refreshed at most every 30 s in the background, so
        // checking free space before each upload does not add an extra round trip to MEGA.
        let quota = self.mega.cached_status().await;
        if quota.storage_total > 0 && quota.storage_used.saturating_add(size) > quota.storage_total {
            return Err(anyhow!("MEGA storage is full. Free up space or upgrade your plan; uploads will retry automatically."));
        }
        version::create_snapshot(&self.db, &self.mega, &settings, folder, file, local, reason, known_hash, progress).await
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

    /// Clears sign-in related runtime state after an explicit logout, so the next account does
    /// not inherit the previous session's "expired" banner, errors or retry counters.
    pub async fn notify_signed_out(&self) {
        {
            let mut runtime = self.runtime.lock().await;
            runtime.session_expired = false;
            runtime.session_handling = false;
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
                    // A file can vanish or be locked between listing and reading; skip it and
                    // let the next pass pick it up instead of failing the whole scan.
                    let Ok(meta) = crate::util::metadata(path) else { continue };
                    let Ok(modified) = meta.modified() else { continue };
                    let Ok(hash) = sha256_file(path) else { continue };
                    out.push(ScannedFile {
                        rel,
                        size: meta.len() as i64,
                        modified: DateTime::<Utc>::from(modified).to_rfc3339(),
                        hash,
                    });
                }
                Ok(out)
            }
        })
        .await
        .context("Scan task failed")??;

        let known = self.db.list_folder_files(folder.id)?;
        // Index the known rows by lower-cased path: the previous linear search per scanned file
        // made scanning a folder quadratic (a 50k-file folder meant ~2.5 billion comparisons).
        let mut known_by_rel: HashMap<String, FileRow> = known
            .iter()
            .map(|row| (row.rel_path.to_lowercase(), row.clone()))
            .collect();

        // Renames made while the app was closed: pair a new path with a row whose old path is
        // gone and whose content (size + hash) is identical, and move that row instead of
        // uploading a second copy and treating the old one as deleted.
        let scanned_keys: HashSet<String> = scanned.iter().map(|s| s.rel.to_lowercase()).collect();
        let is_gone = |row: &FileRow| {
            row.state != "DeletedLocal"
                && row.state != "Ignored"
                && !scanned_keys.contains(&row.rel_path.to_lowercase())
                && !crate::util::safe_join(&root, &row.rel_path)
                    .map(|p| p.exists())
                    .unwrap_or(false)
        };
        let mut missing_candidates: Vec<FileRow> =
            known_by_rel.values().filter(|r| is_gone(r)).cloned().collect();
        let unknown_new: Vec<(String, i64, String)> = scanned
            .iter()
            .filter(|s| !known_by_rel.contains_key(&s.rel.to_lowercase()))
            .map(|s| (s.rel.clone(), s.size, s.hash.clone()))
            .collect();
        for (new_rel, size, hash) in unknown_new {
            if let Some(pos) = missing_candidates.iter().position(|r| {
                r.size == size
                    && r.last_hash
                        .as_deref()
                        .map(|h| h.eq_ignore_ascii_case(&hash))
                        .unwrap_or(false)
            }) {
                let mut row = missing_candidates.remove(pos);
                // Only a row that has been snapshotted before is worth carrying over; a never
                // uploaded file would be uploaded either way.
                if row.last_snapshot_hash.is_some() && self.db.rename_file_path(row.id, &new_rel).is_ok() {
                    known_by_rel.remove(&row.rel_path.to_lowercase());
                    row.rel_path = new_rel.clone();
                    known_by_rel.insert(new_rel.to_lowercase(), row);
                    let _ = self.db.add_activity(
                        "info",
                        &format!("Rename or move detected: {}", new_rel),
                        Some(&new_rel),
                    );
                }
            }
        }

        let max_upload_bytes: i64 = settings.max_upload_size_mb as i64 * 1024 * 1024;
        let mut seen: HashSet<String> = HashSet::new();
        let mut snapshots: Vec<(FileRow, String)> = Vec::new();
        let mut updates: Vec<FileRow> = Vec::new();
        for item in scanned {
            seen.insert(item.rel.to_lowercase());
            let mut file = match known_by_rel.get(&item.rel.to_lowercase()) {
                Some(file) => {
                    let mut file = file.clone();
                    // Same file with different letter case (`Notes.txt` -> `notes.txt`).
                    if file.id != 0 && file.rel_path != item.rel {
                        self.db.rename_file_path(file.id, &item.rel)?;
                        file.rel_path = item.rel.clone();
                    }
                    file
                }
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
            // Files over the "max upload size" setting are never uploaded; they are marked so
            // they are skipped quietly on every later scan (and picked up automatically if the
            // limit is raised).
            let too_large = max_upload_bytes > 0 && item.size > max_upload_bytes;
            let needs_snapshot = !too_large
                && (file.last_snapshot_hash.is_none()
                    || file.pending_snapshot
                    || file.state == "DeletedLocal"
                    || file.last_hash.as_deref() != Some(item.hash.as_str())
                    || file.size != item.size);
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
            if too_large {
                if file.state != "TooLarge" {
                    let _ = self.db.add_activity(
                        "info",
                        &format!("Not uploaded: larger than the {} MB limit set in Settings", settings.max_upload_size_mb),
                        Some(&item.rel),
                    );
                }
                file.state = "TooLarge".to_string();
                file.pending_snapshot = false;
            } else if needs_snapshot {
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

        let live: Vec<&FileRow> = known_by_rel
            .values()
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

        let can_upload = self.mega.is_signed_in().await
            && !settings.paused
            && crate::settings::within_active_hours(&settings, crate::settings::local_hour_now());
        if can_upload {
            for (mut file, reason) in snapshots {
                if file.id == 0 {
                    match self.db.get_file_by_rel(folder.id, &file.rel_path)? {
                        Some(saved) => file = saved,
                        None => continue,
                    }
                }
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
        }
        Ok(())
    }

    /// Returns `(imported_for, signed_in_as)` when this vault was imported from a different MEGA
    /// account than the one currently signed in. Uploads are blocked in that state so a vault is
    /// never uploaded into the wrong cloud drive.
    async fn import_account_mismatch(&self) -> Option<(String, String)> {
        let expected = self.db.get_kv("import_email").ok().flatten()?;
        let expected = expected.trim().to_string();
        if expected.is_empty() {
            return None;
        }
        // Use the cached account info (refreshed every 30 s) and only ask MEGA directly when it
        // has never been loaded, so this per-upload check stays free in the normal case.
        let current = match self.mega.cached_status().await.email {
            Some(email) => email,
            None => self.mega.status().await.email?,
        };
        if expected.eq_ignore_ascii_case(current.trim()) {
            None
        } else {
            Some((expected, current))
        }
    }

    async fn process_pending_due(&self, force: bool) -> anyhow::Result<()> {
        if self.is_paused() && !force {
            return Ok(());
        }
        if let Some((expected, current)) = self.import_account_mismatch().await {
            let msg = format!(
                "Uploads blocked: this vault was imported from {}, but you are signed in as {}. Sign in as {} to resume.",
                expected, current, expected
            );
            let mut runtime = self.runtime.lock().await;
            if runtime.last_error.as_deref() != Some(msg.as_str()) {
                runtime.last_error = Some(msg);
            }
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
                if files.is_empty() {
                    continue;
                }
                let batch = 20usize;
                let start = {
                    let mut runtime = self.runtime.lock().await;
                    let off = runtime.prune_offsets.entry(folder.id).or_insert(0);
                    let cur = if *off >= files.len() { 0 } else { *off };
                    *off = if cur + batch >= files.len() { 0 } else { cur + batch };
                    cur
                };
                for file in files.into_iter().skip(start).take(batch) {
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
        if paused {
            // Stop queued/active uploads immediately; they are marked cancelled and will be
            // re-queued on the next scan/resume (files remain pending).
            let cancelled = self
                .transfers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cancel_running();
            if cancelled > 0 {
                logger::log("info", &format!("Paused: cancelled {} active transfer(s)", cancelled), None);
            }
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
        self.add_folder_with_remote(path, None).await
    }

    /// Adds a backup folder. `remote_root` optionally overrides the global remote root so this
    /// folder is stored under its own MEGA destination.
    pub async fn add_folder_with_remote(
        &self,
        path: &str,
        remote_root: Option<&str>,
    ) -> anyhow::Result<Value> {
        let full = crate::util::strip_verbatim(
            &std::fs::canonicalize(path)
                .unwrap_or_else(|_| PathBuf::from(path))
                .to_string_lossy(),
        );
        if !Path::new(&full).is_dir() {
            return Err(anyhow!("Folder does not exist"));
        }
        if is_self_path(Path::new(&full)) {
            return Err(anyhow!("The app's own data folder cannot be backed up"));
        }
        // Refuse overlapping backups: a watched folder inside (or containing) another watched
        // folder would upload the same file twice under two different remote paths.
        let new_lower = full.trim_end_matches(['\\', '/']).to_lowercase();
        for existing in self.db.list_folders()? {
            let old_lower = existing.local_path.trim_end_matches(['\\', '/']).to_lowercase();
            let nested = new_lower.starts_with(&format!("{}\\", old_lower))
                || new_lower.starts_with(&format!("{}/", old_lower))
                || old_lower.starts_with(&format!("{}\\", new_lower))
                || old_lower.starts_with(&format!("{}/", new_lower));
            if nested {
                return Err(anyhow!(
                    "This folder overlaps with the backup folder \"{}\". Remove one of them first.",
                    existing.local_path
                ));
            }
        }
        let root = match remote_root.map(str::trim).filter(|r| !r.is_empty()) {
            Some(custom) => crate::util::normalize_remote_root(custom)?,
            None => self.settings_snapshot().remote_root,
        };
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

    /// Changes the MEGA destination of one backup folder. Existing files in MEGA stay where they
    /// are; new versions and files are uploaded under the new path, and versions restored from
    /// history keep using the paths recorded when they were uploaded.
    pub async fn set_folder_remote_root(&self, id: i64, remote_root: &str) -> anyhow::Result<Value> {
        let root = crate::util::normalize_remote_root(remote_root)?;
        let folders = self.db.list_folders()?;
        let target = folders
            .iter()
            .find(|f| f.id == id)
            .context("Folder not found")?;
        for other in folders.iter().filter(|f| f.id != id) {
            if crate::util::remote_roots_overlap(&root, &other.remote_root) {
                anyhow::bail!(
                    "That MEGA folder overlaps with the destination of \"{}\" ({}). Choose a separate folder.",
                    other.local_path,
                    other.remote_root
                );
            }
        }
        self.db.set_folder_remote_root(id, &root)?;
        self.db.add_activity(
            "info",
            &format!("MEGA destination changed to {}", root),
            Some(&target.local_path),
        )?;
        Ok(self.status(false).await)
    }

    /// Turns selective sync on or off for one folder. A disabled folder keeps its files and
    /// history in the database but is not watched, scanned or uploaded until enabled again.
    pub async fn set_folder_enabled(&self, id: i64, enabled: bool) -> anyhow::Result<Value> {
        let folder = self.db.get_folder(id)?.context("Folder not found")?;
        self.db.set_folder_enabled(id, enabled)?;
        if !enabled {
            self.watchers.lock().await.remove(&id);
        }
        self.db.add_activity(
            "info",
            if enabled { "Backup folder enabled" } else { "Backup folder paused" },
            Some(&folder.local_path),
        )?;
        self.ensure_watchers().await;
        if enabled {
            let engine = self.clone();
            let folder = folder.clone();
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
            Some(id) => match self.db.get_folder(id) {
                Ok(Some(folder)) => self.initial_scan(&folder).await,
                Ok(None) => Err(anyhow!("Backup folder not found")),
                Err(e) => Err(e),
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
            rescan_due: self.rescan_due.clone(),
            in_flight: self.in_flight.clone(),
            fail_counts: self.fail_counts.clone(),
            started: self.started.clone(),
            app: self.app.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_to_matches_case_insensitively_and_keeps_casing() {
        let root = Path::new("C:\\Users\\Ann\\Docs");
        assert_eq!(SyncEngine::relative_to(root, Path::new("c:\\users\\ann\\docs\\Sub\\File.TXT")).as_deref(), Some("Sub/File.TXT"));
        assert_eq!(SyncEngine::relative_to(root, Path::new("C:/Users/Ann/Docs/a.txt")).as_deref(), Some("a.txt"));
    }

    #[test]
    fn relative_to_rejects_sibling_folders_and_outsiders() {
        let root = Path::new("C:\\Docs");
        assert_eq!(SyncEngine::relative_to(root, Path::new("C:\\Docs2\\a.txt")), None);
        assert_eq!(SyncEngine::relative_to(root, Path::new("C:\\Other\\a.txt")), None);
        assert_eq!(SyncEngine::relative_to(root, Path::new("C:\\Docs")), None);
    }

    #[test]
    fn relative_to_handles_non_ascii_roots() {
        // "İ" lowercases to two code points, which used to shift the slice offset.
        let root = Path::new("C:\\İstanbul\\Docs");
        assert_eq!(
            SyncEngine::relative_to(root, Path::new("C:\\İstanbul\\Docs\\notlar\\ödev.txt")).as_deref(),
            Some("notlar/ödev.txt")
        );
    }
}
