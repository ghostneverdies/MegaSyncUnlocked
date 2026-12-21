use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const APP_NAME: &str = "MegaSyncUnlocked";
pub const REMOTE_ROOT: &str = "/Apps/MegaSyncUnlocked";

fn default_true() -> bool {
    true
}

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
    /// When true, automatic uploads and scans only run between `schedule_start_hour` and
    /// `schedule_end_hour` (local time, 24-hour clock). Manual actions always run.
    #[serde(default)]
    pub schedule_enabled: bool,
    #[serde(default)]
    pub schedule_start_hour: u32,
    #[serde(default)]
    pub schedule_end_hour: u32,
    /// Upload speed limit shared by all uploads, in KB/s. 0 = unlimited.
    #[serde(default)]
    pub upload_speed_limit_kbps: u32,
    /// Download speed limit for restores and version downloads, in KB/s. 0 = unlimited.
    #[serde(default)]
    pub download_speed_limit_kbps: u32,
    /// Files larger than this many MB are not uploaded. 0 = no limit.
    #[serde(default)]
    pub max_upload_size_mb: u32,
    /// When false, a failed upload stays failed until Retry is pressed instead of retrying with
    /// backoff on its own.
    #[serde(default = "default_true")]
    pub auto_retry_uploads: bool,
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
            schedule_enabled: false,
            schedule_start_hour: 0,
            schedule_end_hour: 0,
            upload_speed_limit_kbps: 0,
            download_speed_limit_kbps: 0,
            max_upload_size_mb: 0,
            auto_retry_uploads: true,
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
    // 0 means "keep forever"; anything above ten years is treated as the same.
    s.recycle_days = crate::util::clamp(s.recycle_days, 0, 3650);
    s.schedule_start_hour = s.schedule_start_hour.min(23);
    s.schedule_end_hour = s.schedule_end_hour.min(23);
    // Up to 1 GB/s in either direction; 0 means unlimited.
    s.upload_speed_limit_kbps = crate::util::clamp(s.upload_speed_limit_kbps, 0, 1_048_576);
    s.download_speed_limit_kbps = crate::util::clamp(s.download_speed_limit_kbps, 0, 1_048_576);
    // Up to 1 TB per file; 0 means no limit.
    s.max_upload_size_mb = crate::util::clamp(s.max_upload_size_mb, 0, 1_048_576);
    s.remote_root = crate::util::normalize_remote_root(&s.remote_root)
        .unwrap_or_else(|_| REMOTE_ROOT.to_string());
    s
}

/// True when automatic backups are allowed at this local hour (0–23). With the schedule off, or
/// when start equals end, backups are allowed around the clock. A window such as 22 → 6 wraps
/// past midnight.
pub fn within_active_hours(s: &AppSettings, local_hour: u32) -> bool {
    if !s.schedule_enabled || s.schedule_start_hour == s.schedule_end_hour {
        return true;
    }
    let h = local_hour % 24;
    let start = s.schedule_start_hour.min(23);
    let end = s.schedule_end_hour.min(23);
    if start < end {
        h >= start && h < end
    } else {
        h >= start || h < end
    }
}

/// The current local hour (0–23), used to evaluate the active-hours schedule.
pub fn local_hour_now() -> u32 {
    use chrono::Timelike;
    chrono::Local::now().hour()
}

pub fn save_settings(s: &AppSettings) -> anyhow::Result<()> {
    let dir = app_data_dir();
    std::fs::create_dir_all(&dir)?;
    let p = settings_path();
    let tmp = p.with_extension("json.tmp");
    let bak = p.with_extension("json.bak");
    std::fs::write(&tmp, serde_json::to_string_pretty(s)?)?;
    let had_prev = p.exists();
    if had_prev {
        let _ = std::fs::remove_file(&bak);
        std::fs::rename(&p, &bak)?;
    }
    if let Err(e) = std::fs::rename(&tmp, &p) {
        if had_prev {
            let _ = std::fs::rename(&bak, &p);
        }
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    let _ = std::fs::remove_file(&bak);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn with_schedule(start: u32, end: u32) -> AppSettings {
        AppSettings {
            schedule_enabled: true,
            schedule_start_hour: start,
            schedule_end_hour: end,
            ..AppSettings::default()
        }
    }

    #[test]
    fn schedule_disabled_or_all_day_allows_every_hour() {
        let off = AppSettings::default();
        for h in 0..24 {
            assert!(within_active_hours(&off, h));
        }
        let all_day = with_schedule(9, 9);
        for h in 0..24 {
            assert!(within_active_hours(&all_day, h));
        }
    }

    #[test]
    fn daytime_window() {
        let s = with_schedule(8, 18);
        assert!(!within_active_hours(&s, 7));
        assert!(within_active_hours(&s, 8));
        assert!(within_active_hours(&s, 17));
        assert!(!within_active_hours(&s, 18));
        assert!(!within_active_hours(&s, 23));
    }

    #[test]
    fn overnight_window_wraps_past_midnight() {
        let s = with_schedule(22, 6);
        assert!(within_active_hours(&s, 22));
        assert!(within_active_hours(&s, 23));
        assert!(within_active_hours(&s, 0));
        assert!(within_active_hours(&s, 5));
        assert!(!within_active_hours(&s, 6));
        assert!(!within_active_hours(&s, 12));
        assert!(!within_active_hours(&s, 21));
    }

    #[test]
    fn clamp_limits_schedule_hours() {
        let s = clamp_settings(AppSettings {
            schedule_start_hour: 99,
            schedule_end_hour: 42,
            ..AppSettings::default()
        });
        assert_eq!((s.schedule_start_hour, s.schedule_end_hour), (23, 23));
    }
}
