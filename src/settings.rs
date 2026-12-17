use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const APP_NAME: &str = "MegaSyncUnlocked";
pub const REMOTE_ROOT: &str = "/Apps/MegaSyncUnlocked";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub start_with_windows: bool,
    pub start_minimized: bool,
    pub paused: bool,
    pub debounce_seconds: u32,
    pub snapshot_cooldown_minutes: u32,
    pub recent_versions_per_day: u32,
    pub daily_retention_days: u32,
    pub max_concurrent_uploads: u32,
    pub remote_root: String,
    pub exclude_folders: Vec<String>,
    pub exclude_patterns: Vec<String>,
    pub recycle_days: u32,
    pub backup_exe_dll: bool,
    #[serde(default = "default_true")]
    pub keep_current_copy: bool,
    #[serde(default)]
    pub last_update_check_utc: Option<String>,
    #[serde(default)]
    pub update_version: Option<String>,
    #[serde(default)]
    pub update_release_url: Option<String>,
    #[serde(default)]
    pub update_installer_url: Option<String>,
    #[serde(default)]
    pub update_portable_url: Option<String>,
}

fn default_true() -> bool {
    true
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            start_with_windows: false,
            start_minimized: true,
            paused: false,
            debounce_seconds: 45,
            snapshot_cooldown_minutes: 5,
            recent_versions_per_day: 20,
            daily_retention_days: 30,
            max_concurrent_uploads: 2,
            remote_root: REMOTE_ROOT.to_string(),
            exclude_folders: vec![
                ".git".into(), ".svn".into(), ".hg".into(), "node_modules".into(),
                "bin".into(), "obj".into(), "target".into(), "build".into(),
                "dist".into(), "out".into(), ".next".into(), ".nuxt".into(),
                ".cache".into(), "__pycache__".into(), ".venv".into(), "venv".into(),
                ".idea".into(), ".vs".into(),
            ],
            exclude_patterns: vec![
                "*.tmp".into(), "*.temp".into(), "*.partial".into(), "*.crdownload".into(),
                "~$*".into(), "Thumbs.db".into(), "desktop.ini".into(), "*.d".into(),
                "*.obj".into(), "*.pdb".into(),
            ],
            recycle_days: 7,
            backup_exe_dll: true,
            keep_current_copy: true,
            last_update_check_utc: None,
            update_version: None,
            update_release_url: None,
            update_installer_url: None,
            update_portable_url: None,
        }
    }
}

pub fn app_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(v) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(v).join(APP_NAME);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(format!(".{}", APP_NAME.to_lowercase()));
    }
    std::env::temp_dir().join(APP_NAME)
}

pub fn db_path() -> PathBuf {
    app_data_dir().join("state.db")
}

pub fn settings_path() -> PathBuf {
    app_data_dir().join("settings.json")
}

pub fn load_settings() -> AppSettings {
    let p = settings_path();
    if let Ok(s) = std::fs::read_to_string(&p) {
        if let Ok(v) = serde_json::from_str::<AppSettings>(&s) {
            return clamp_settings(v);
        }
    }
    AppSettings::default()
}

pub fn load_from_db(db: &crate::db::Db) -> Option<AppSettings> {
    db.get_kv("app_settings")
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str::<AppSettings>(&text).ok())
        .map(clamp_settings)
}

pub fn save_to_db(db: &crate::db::Db, s: &AppSettings) -> anyhow::Result<()> {
    db.set_kv("app_settings", &serde_json::to_string(s)?)
}

pub fn clamp_settings(mut s: AppSettings) -> AppSettings {
    s.debounce_seconds = crate::util::clamp(s.debounce_seconds, 5, 3600);
    s.snapshot_cooldown_minutes = crate::util::clamp(s.snapshot_cooldown_minutes, 1, 1440);
    s.recent_versions_per_day = crate::util::clamp(s.recent_versions_per_day, 1, 500);
    s.daily_retention_days = crate::util::clamp(s.daily_retention_days, 1, 3650);
    s.max_concurrent_uploads = crate::util::clamp(s.max_concurrent_uploads, 1, 16);
    s.remote_root = if s.remote_root.trim().is_empty() {
        REMOTE_ROOT.to_string()
    } else {
        format!("/{}", s.remote_root.trim().trim_matches('/'))
    };
    s
}

pub fn save_settings(s: &AppSettings) -> anyhow::Result<()> {
    let dir = app_data_dir();
    std::fs::create_dir_all(&dir)?;
    let p = settings_path();
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(s)?)?;
    let _ = std::fs::remove_file(&p);
    std::fs::rename(&tmp, &p)?;
    apply_start_with_windows(s.start_with_windows)?;
    Ok(())
}

#[cfg(windows)]
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

pub fn apply_start_with_windows(enabled: bool) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let exe = std::env::current_exe()?.to_string_lossy().into_owned();
        let quoted = format!("\"{}\"", exe.trim_matches('"'));
        let mut cmd = std::process::Command::new("reg");
        cmd.creation_flags(CREATE_NO_WINDOW);
        if enabled {
            cmd.args(["add", RUN_KEY, "/v", APP_NAME, "/t", "REG_SZ", "/d", &quoted, "/f"]);
        } else {
            cmd.args(["delete", RUN_KEY, "/v", APP_NAME, "/f"]);
        }
        let status = cmd.status()?;
        if !status.success() && enabled {
            anyhow::bail!("Could not update the Windows startup entry");
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Ok(())
    }
}

pub fn is_startup_registered() -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let mut cmd = std::process::Command::new("reg");
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd.args(["query", RUN_KEY, "/v", APP_NAME]);
        return cmd
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
    }
    #[cfg(not(windows))]
    false
}

pub fn migrate_legacy() {
    #[cfg(windows)]
    {
        let Ok(local) = std::env::var("LOCALAPPDATA") else {
            return;
        };
        let legacy = std::path::PathBuf::from(&local).join("MegaSyncVault");
        let current = app_data_dir();
        if legacy == current || !legacy.exists() {
            return;
        }
        let legacy_db = legacy.join("state.db");
        let current_db = db_path();
        if legacy_db.exists() && !current_db.exists() {
            let _ = std::fs::create_dir_all(&current);
            migrate_tree(&legacy, &current, true);
        }
        migrate_startup_entry();
    }
}

#[cfg(windows)]
fn migrate_startup_entry() {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let query = std::process::Command::new("reg")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["query", RUN_KEY, "/v", "MegaSyncVault"])
        .output();
    if query.map(|o| o.status.success()).unwrap_or(false) {
        let _ = std::process::Command::new("reg")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["delete", RUN_KEY, "/v", "MegaSyncVault", "/f"])
            .status();
        if !is_startup_registered() {
            let exe = std::env::current_exe()
                .map(|p| format!("\"{}\"", p.to_string_lossy().trim_matches('"')))
                .unwrap_or_default();
            let _ = std::process::Command::new("reg")
                .creation_flags(CREATE_NO_WINDOW)
                .args(["add", RUN_KEY, "/v", APP_NAME, "/t", "REG_SZ", "/d", &exe, "/f"])
                .status();
        }
    }
}

#[cfg(windows)]
fn migrate_tree(from: &std::path::Path, to: &std::path::Path, skip_webview: bool) {
    let Ok(entries) = std::fs::read_dir(from) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if skip_webview && name.eq_ignore_ascii_case("WebView2") {
            continue;
        }
        let src = entry.path();
        let dst = to.join(&name);
        if src.is_dir() {
            let _ = std::fs::create_dir_all(&dst);
            migrate_tree(&src, &dst, false);
        } else if !dst.exists() {
            let _ = std::fs::copy(&src, &dst);
        }
    }
}
