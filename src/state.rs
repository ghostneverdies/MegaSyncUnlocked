use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::db::Db;
use crate::mega::MegaClient;
use crate::settings::AppSettings;
use crate::sync::SyncEngine;
use crate::transfer::{SharedTransfers, TransferTracker};

pub struct AppState {
    pub db: Arc<Db>,
    pub settings: Arc<std::sync::Mutex<AppSettings>>,
    pub mega: Arc<MegaClient>,
    pub engine: Arc<SyncEngine>,
    pub transfers: SharedTransfers,
    pub settings_dirty: AtomicBool,
}

impl AppState {
    pub fn new() -> anyhow::Result<Self> {
        crate::settings::migrate_legacy();
        let data = crate::settings::app_data_dir();
        std::fs::create_dir_all(&data)?;
        std::fs::create_dir_all(data.join("logs"))?;

        if let Err(e) = crate::db::apply_pending_import() {
            crate::db::cancel_pending_import();
            let _ = Db::open(&crate::settings::db_path())?.add_activity(
                "error",
                &format!("Database import failed: {}", e),
                None,
            );
        }

        let db = Arc::new(Db::open(&crate::settings::db_path())?);
        let mut settings = crate::settings::load_settings();
        if let Some(from_db) = crate::settings::load_from_db(&db) {
            settings = from_db;
        }
        if !settings.start_with_windows && crate::settings::is_startup_registered() {
            settings.start_with_windows = true;
        }
        settings = crate::settings::clamp_settings(settings);
        crate::settings::save_to_db(&db, &settings)?;

        let settings = Arc::new(std::sync::Mutex::new(settings));
        let mega = Arc::new(MegaClient::new());
        let transfers: SharedTransfers = Arc::new(std::sync::Mutex::new(TransferTracker::new()));
        let engine = Arc::new(SyncEngine::new(db.clone(), mega.clone(), settings.clone(), transfers.clone()));

        Ok(Self {
            db,
            settings,
            mega,
            engine,
            transfers,
            settings_dirty: AtomicBool::new(false),
        })
    }

    pub fn restore_session(&self) {
        let mega = self.mega.clone();
        let engine = self.engine.clone();
        let db = self.db.clone();
        // Called from Tauri's setup hook, which has no Tokio runtime on the calling thread.
        tauri::async_runtime::spawn(async move {
            match mega.restore().await {
                Ok(()) => {
                    if mega.is_signed_in().await {
                        engine.notify_signed_in().await;
                        let _ = db.add_activity("info", "MEGA session restored", None);
                    }
                }
                Err(e) => {
                    let _ = db.add_activity(
                        "warn",
                        &format!("Saved MEGA session could not be restored: {}", e),
                        None,
                    );
                }
            }
        });
    }
}
