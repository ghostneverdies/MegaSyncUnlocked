use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use anyhow::{anyhow, Context};
use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::db::Db;
use crate::settings::{self, AppSettings};
use crate::state::AppState;
use crate::{logger, updater, util};

fn payload<'a>(value: &'a Value) -> &'a Value {
    value.get("payload").unwrap_or(value)
}

fn field(value: &Value, name: &str) -> Option<Value> {
    payload(value).get(name).cloned()
}

fn string_field(value: &Value, name: &str) -> Option<String> {
    field(value, name)
        .and_then(|v| match v {
            Value::String(s) => Some(s),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .map(|s| s.trim().to_string())
}

fn i64_field(value: &Value, name: &str) -> Option<i64> {
    field(value, name).and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_u64().map(|n| n as i64))
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    })
}

fn u32_field(value: &Value, name: &str) -> Option<u32> {
    i64_field(value, name).map(|v| v.clamp(0, u32::MAX as i64) as u32)
}

fn bool_field(value: &Value, name: &str) -> bool {
    field(value, name)
        .map(|v| v.as_bool().unwrap_or_else(|| v.as_str().map(|s| s == "true").unwrap_or(false)))
        .unwrap_or(false)
}

fn is_popup(value: &Value) -> bool {
    bool_field(value, "popup")
}

fn parse_target(value: Option<String>) -> anyhow::Result<DateTime<Utc>> {
    let raw = value.context("A target date is required")?;
    if let Ok(parsed) = DateTime::parse_from_rfc3339(&raw) {
        return Ok(parsed.with_timezone(&Utc));
    }
    let trimmed = raw.trim_end_matches('Z').replace('Z', "");
    if let Ok(parsed) = NaiveDateTime::parse_from_str(&trimmed, "%Y-%m-%dT%H:%M:%S%.f") {
        return Ok(Utc.from_utc_datetime(&parsed));
    }
    if let Ok(parsed) = NaiveDateTime::parse_from_str(&trimmed, "%Y-%m-%dT%H:%M:%S") {
        return Ok(Utc.from_utc_datetime(&parsed));
    }
    Err(anyhow!("Invalid date: {}", raw))
}

fn err(e: anyhow::Error) -> String {
    e.to_string()
}

/// Account data and sync actions are unavailable until MEGA is signed in.
async fn require_signin(state: &AppState) -> Result<(), String> {
    if !state.mega.is_signed_in().await {
        return Err("Sign in to MEGA first.".into());
    }
    Ok(())
}

fn window(app: &AppHandle, label: &str) -> Result<tauri::WebviewWindow, String> {
    app.get_webview_window(label)
        .ok_or_else(|| format!("Window '{}' is not available", label))
}

#[tauri::command]
pub fn window_minimize(app: AppHandle) -> Result<Value, String> {
    window(&app, "main")?.minimize().map_err(|e| e.to_string())?;
    Ok(Value::Null)
}

#[tauri::command]
pub fn window_maximize(app: AppHandle) -> Result<Value, String> {
    let win = window(&app, "main")?;
    let maximized = if win.is_maximized().map_err(|e| e.to_string())? {
        win.unmaximize().map_err(|e| e.to_string())?;
        false
    } else {
        win.maximize().map_err(|e| e.to_string())?;
        true
    };
    let _ = app.emit("window.state", json!({ "maximized": maximized }));
    Ok(Value::Null)
}

#[tauri::command]
pub fn window_close(app: AppHandle) -> Result<Value, String> {
    window(&app, "main")?.hide().map_err(|e| e.to_string())?;
    Ok(Value::Null)
}

#[tauri::command]
pub fn window_drag(app: AppHandle) -> Result<Value, String> {
    window(&app, "main")?.start_dragging().map_err(|e| e.to_string())?;
    Ok(Value::Null)
}

#[tauri::command]
pub async fn app_get_status(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    Ok(state.engine.status(is_popup(&value)).await)
}

#[tauri::command]
pub async fn app_pick_folder(state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    Ok(tokio::task::spawn_blocking(|| {
        rfd::FileDialog::new()
            .set_title("Select a folder to back up")
            .pick_folder()
            .map(|p| json!(p.to_string_lossy()))
            .unwrap_or(Value::Null)
    })
    .await
    .unwrap_or(Value::Null))
}

#[tauri::command]
pub async fn app_add_folder(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let Some(path) = string_field(&value, "path") else {
        return Ok(state.engine.status(false).await);
    };
    if path.is_empty() {
        return Err("Choose a folder first.".into());
    }
    let remote_root = string_field(&value, "remoteRoot");
    state
        .engine
        .add_folder_with_remote(&path, remote_root.as_deref())
        .await
        .map_err(err)
}

/// Sets a per-folder MEGA destination (`remoteRoot`) for selective placement.
#[tauri::command]
pub async fn app_set_folder_remote(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let id = i64_field(&value, "id").context("A folder id is required").map_err(err)?;
    let root = string_field(&value, "remoteRoot").unwrap_or_default();
    state.engine.set_folder_remote_root(id, &root).await.map_err(err)
}

/// Turns selective sync on or off for one watched folder.
#[tauri::command]
pub async fn app_set_folder_enabled(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let id = i64_field(&value, "id").context("A folder id is required").map_err(err)?;
    let enabled = field(&value, "enabled")
        .and_then(|v| v.as_bool())
        .context("enabled must be true or false")
        .map_err(err)?;
    state.engine.set_folder_enabled(id, enabled).await.map_err(err)
}

#[tauri::command]
pub async fn app_remove_folder(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let id = i64_field(&value, "id").context("A folder id is required").map_err(err)?;
    state.engine.remove_folder(id).await.map_err(err)
}

#[tauri::command]
pub async fn app_pause(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    state.engine.set_paused(true).await.map_err(err)?;
    Ok(state.engine.status(is_popup(&value)).await)
}

#[tauri::command]
pub async fn app_resume(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    state.engine.set_paused(false).await.map_err(err)?;
    Ok(state.engine.status(is_popup(&value)).await)
}

#[tauri::command]
pub async fn app_scan_now(state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    state.engine.scan_now(None).await.map_err(err)
}

#[tauri::command]
pub async fn app_scan_folder(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let id = i64_field(&value, "folderId")
        .context("A folder id is required")
        .map_err(err)?;
    state.engine.scan_now(Some(id)).await.map_err(err)
}

#[tauri::command]
pub async fn app_list_entries(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let id = i64_field(&value, "folderId").context("A folder id is required").map_err(err)?;
    let prefix = string_field(&value, "prefix").unwrap_or_default();
    state.db.list_entries(id, &prefix).map_err(err)
}

#[tauri::command]
pub async fn app_delete_entry(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let folder_id = i64_field(&value, "folderId").context("A folder id is required").map_err(err)?;
    let kind = string_field(&value, "kind").unwrap_or_default();
    let rel = string_field(&value, "relPath").unwrap_or_default();
    state.engine.delete_entry(folder_id, &kind, &rel).await.map_err(err)
}

#[tauri::command]
pub async fn app_list_files(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let id = i64_field(&value, "folderId").context("A folder id is required").map_err(err)?;
    let mut files = state.db.list_folder_files(id).map_err(err)?;
    files.truncate(2000);
    Ok(json!(files))
}

#[tauri::command]
pub async fn app_folder_details(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let id = i64_field(&value, "folderId").context("A folder id is required").map_err(err)?;
    let prefix = string_field(&value, "prefix").unwrap_or_default();
    let (folders, files, total_size) = state.db.folder_details(id, &prefix).map_err(err)?;
    Ok(json!({"folders": folders, "files": files, "totalSize": total_size}))
}

#[tauri::command]
pub async fn app_search_entries(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let query = string_field(&value, "query").unwrap_or_default();
    state.db.search_entries(&query).map_err(err)
}

#[tauri::command]
pub async fn app_list_versions(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let id = i64_field(&value, "fileId").context("A file id is required").map_err(err)?;
    Ok(json!(state.db.list_versions(id, 500).map_err(err)?))
}

#[tauri::command]
pub async fn app_folder_versions(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let id = i64_field(&value, "folderId").context("A folder id is required").map_err(err)?;
    let prefix = string_field(&value, "prefix").unwrap_or_default();
    Ok(json!(state.db.folder_versions(id, &prefix, 2000).map_err(err)?))
}

#[tauri::command]
pub async fn app_export_db(state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let suggested = format!(
        "MegaSyncUnlocked-{}.db",
        chrono::Utc::now().format("%Y%m%d-%H%M")
    );
    let dest = tokio::task::spawn_blocking(move || {
        rfd::FileDialog::new()
            .set_title("Export backup database")
            .set_file_name(&suggested)
            .add_filter("SQLite database", &["db"])
            .save_file()
    })
    .await
    .map_err(|e| e.to_string())?;
    let Some(dest) = dest else {
        return Ok(json!({"cancelled": true}));
    };
    if dest == settings::db_path() {
        return Err("Choose a file other than the live database".into());
    }
    let db = &state.db;
    let tmp = settings::app_data_dir().join("export.tmp.db");
    for path in [tmp.clone(), PathBuf::from(format!("{}-wal", tmp.to_string_lossy())), PathBuf::from(format!("{}-shm", tmp.to_string_lossy()))] {
        let _ = std::fs::remove_file(path);
    }
    db.export_snapshot(&tmp).map_err(err)?;
    {
        let exported = Db::open(&tmp).map_err(err)?;
        exported.sanitize_export().map_err(err)?;
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let staged = dest.parent().map(|p| p.join(format!(".export-{}.tmp.db", std::process::id()))).unwrap_or_else(|| tmp.clone());
    if staged != tmp {
        std::fs::copy(&tmp, &staged).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&tmp);
    }
    let backup = dest.parent().map(|p| p.join(format!(".export-{}.bak.db", std::process::id())));
    let had_dest = dest.exists();
    if had_dest {
        if let Some(ref b) = backup {
            let _ = std::fs::remove_file(b);
            std::fs::rename(&dest, b).map_err(|e| {
                let _ = std::fs::remove_file(&staged);
                e.to_string()
            })?;
        }
    }
    if let Err(e) = std::fs::rename(&staged, &dest) {
        if had_dest {
            if let Some(ref b) = backup {
                let _ = std::fs::rename(b, &dest);
            }
        }
        let _ = std::fs::remove_file(&staged);
        return Err(e.to_string());
    }
    if let Some(ref b) = backup {
        let _ = std::fs::remove_file(b);
    }
    let (folders, files, versions) = Db::open(&dest).and_then(|d| d.summary()).map_err(err)?;
    db.add_activity("info", "Database exported", Some(&dest.to_string_lossy())).map_err(err)?;
    Ok(json!({"ok": true, "path": dest.to_string_lossy(), "folders": folders, "files": files, "versions": versions}))
}

#[tauri::command]
pub async fn app_import_db(app: AppHandle, _state: State<'_, AppState>) -> Result<Value, String> {
    let source = tokio::task::spawn_blocking(|| {
        rfd::FileDialog::new()
            .set_title("Import backup database")
            .add_filter("SQLite database", &["db"])
            .pick_file()
    })
    .await
    .map_err(|e| e.to_string())?;
    let Some(source) = source else {
        return Ok(json!({"cancelled": true}));
    };
    let (folders, files, versions) = crate::db::stage_import(&source).map_err(err)?;
    let confirmed = tokio::task::spawn_blocking(move || {
        rfd::MessageDialog::new()
            .set_title("Import database")
            .set_description(format!(
                "Replace the current database with {} folders, {} files and {} versions?\nA backup of the current database will be kept.",
                folders, files, versions
            ))
            .set_buttons(rfd::MessageButtons::YesNo)
            .show()
    })
    .await
    .map_err(|e| e.to_string())?;
    if confirmed != rfd::MessageDialogResult::Yes {
        crate::db::cancel_pending_import();
        return Ok(json!({"cancelled": true}));
    }
    util::restart_app().map_err(err)?;
    app.exit(0);
    Ok(json!({"ok": true, "restarting": true}))
}

#[tauri::command]
pub async fn app_relocate_folder(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let id = i64_field(&value, "id").context("A folder id is required").map_err(err)?;
    let picked = tokio::task::spawn_blocking(|| {
        rfd::FileDialog::new()
            .set_title("Choose the new folder location")
            .pick_folder()
    })
    .await
    .map_err(|e| e.to_string())?;
    let Some(path) = picked else {
        return Ok(json!({"cancelled": true}));
    };
    let download = tokio::task::spawn_blocking(|| {
        rfd::MessageDialog::new()
            .set_title("Relocate folder")
            .set_description("Download saved versions into the new location before linking it? Choose No to link the new folder as-is.")
            .set_buttons(rfd::MessageButtons::YesNo)
            .show()
    })
    .await
    .map_err(|e| e.to_string())?;
    let status = state
        .engine
        .relocate_folder(id, &path.to_string_lossy(), download == rfd::MessageDialogResult::Yes)
        .await
        .map_err(err)?;
    Ok(json!({"ok": true, "started": true, "status": status}))
}

#[tauri::command]
pub async fn app_import_notice(state: State<'_, AppState>) -> Result<Value, String> {
    if !state.mega.is_signed_in().await {
        return Ok(Value::Null);
    }
    let raw = state.db.get_kv("import_notice").map_err(err)?;
    if let Some(raw) = raw {
        state.db.delete_kv("import_notice").map_err(err)?;
        return serde_json::from_str(&raw).map_err(|e| e.to_string());
    }
    Ok(Value::Null)
}

#[tauri::command]
pub async fn app_restore_version(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let id = i64_field(&value, "versionId").context("A version id is required").map_err(err)?;
    let version = state.db.get_version(id).map_err(err)?.context("Version not found").map_err(err)?;
    let suggested = version.remote_path.rsplit('/').next().unwrap_or("restored").to_string();
    let destination = match string_field(&value, "destinationPath") {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => {
            let picked = tokio::task::spawn_blocking(move || {
                rfd::FileDialog::new()
                    .set_title("Restore version")
                    .set_file_name(&suggested)
                    .save_file()
            })
            .await
            .map_err(|e| e.to_string())?;
            match picked {
                Some(path) => path,
                None => return Ok(json!({"cancelled": true})),
            }
        }
    };
    state.engine.restore_version(id, &destination).await.map_err(err)
}

#[tauri::command]
pub async fn app_restore_file_at(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let file_id = i64_field(&value, "fileId").context("A file id is required").map_err(err)?;
    let target = parse_target(string_field(&value, "targetUtc")).map_err(err)?;
    let file = state.db.get_file(file_id).map_err(err)?.context("File not found").map_err(err)?;
    let suggested = file.rel_path.rsplit('/').next().unwrap_or("restored").to_string();
    let destination = match string_field(&value, "destinationPath") {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => {
            let picked = tokio::task::spawn_blocking(move || {
                rfd::FileDialog::new()
                    .set_title("Restore file")
                    .set_file_name(&suggested)
                    .save_file()
            })
            .await
            .map_err(|e| e.to_string())?;
            match picked {
                Some(path) => path,
                None => return Ok(json!({"cancelled": true})),
            }
        }
    };
    state.engine.restore_file_at(file_id, target, &destination).await.map_err(err)
}

#[tauri::command]
pub async fn app_rewind_to_date(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let folder_id = i64_field(&value, "folderId").context("A folder id is required").map_err(err)?;
    let target = parse_target(string_field(&value, "targetUtc")).map_err(err)?;
    let prefix = string_field(&value, "prefix").unwrap_or_default();
    let root = match string_field(&value, "restoreRoot") {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => {
            let picked = tokio::task::spawn_blocking(|| {
                rfd::FileDialog::new()
                    .set_title("Choose where to restore the folder")
                    .pick_folder()
            })
            .await
            .map_err(|e| e.to_string())?;
            match picked {
                Some(path) => path,
                None => return Ok(json!({"cancelled": true})),
            }
        }
    };
    state
        .engine
        .rewind_to_date(folder_id, target, &root, &prefix)
        .await
        .map_err(err)
}

#[tauri::command]
pub async fn app_snapshot_now(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let id = i64_field(&value, "fileId").context("A file id is required").map_err(err)?;
    state.engine.snapshot_now(id).await.map_err(err)
}

#[tauri::command]
pub async fn app_set_settings_dirty(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    state.settings_dirty.store(bool_field(&value, "dirty"), Ordering::SeqCst);
    Ok(Value::Null)
}

#[tauri::command]
pub async fn app_save_settings(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    let raw = field(&value, "settings").context("Settings are required").map_err(err)?;
    let mut merged = {
        let current = state.settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
        serde_json::to_value(current).map_err(|e| e.to_string())?
    };
    if let (Some(base), Some(patch)) = (merged.as_object_mut(), raw.as_object()) {
        for (k, v) in patch {
            base.insert(k.clone(), v.clone());
        }
    } else {
        merged = raw;
    }
    let mut settings: AppSettings = serde_json::from_value(merged).map_err(|e| e.to_string())?;
    settings = settings::clamp_settings(settings);
    let was_paused = state.engine.is_paused();
    settings::save_settings(&settings).map_err(err)?;
    settings::save_to_db(&state.db, &settings).map_err(err)?;
    *state.settings.lock().unwrap_or_else(|e| e.into_inner()) = settings.clone();
    state.engine.update_concurrency(settings.max_concurrent_uploads).await;
    // Speed limits apply immediately, including to uploads already in progress.
    state.mega.set_upload_limit_kbps(settings.upload_speed_limit_kbps);
    state.mega.set_download_limit_kbps(settings.download_speed_limit_kbps);
    if was_paused != settings.paused {
        state.engine.set_paused(settings.paused).await.map_err(err)?;
    }
    state
        .db
        .add_activity("info", "Settings saved", None)
        .map_err(err)?;
    state.settings_dirty.store(false, Ordering::SeqCst);
    state.engine.emit_status().await;
    Ok(state.engine.status(false).await)
}

/// Shared by the settings UI, the tray menu and the tray popup.
pub async fn toggle_startup(app: &AppHandle, state: &AppState) -> Result<Value, String> {
    let (enabled, snapshot, previous) = {
        let mut guard = state.settings.lock().unwrap_or_else(|e| e.into_inner());
        let previous = guard.clone();
        guard.start_with_windows = !previous.start_with_windows;
        (guard.start_with_windows, guard.clone(), previous)
    };
    if let Err(e) = settings::save_settings(&snapshot).and_then(|_| settings::save_to_db(&state.db, &snapshot)) {
        let _ = settings::save_settings(&previous);
        *state.settings.lock().unwrap_or_else(|e| e.into_inner()) = previous;
        return Err(format!("Could not update startup setting: {}", e));
    }
    let _ = app.emit(
        "toast",
        json!({
            "message": if enabled { "MegaSyncUnlocked will start with Windows." } else { "MegaSyncUnlocked will no longer start with Windows." },
            "kind": "success"
        }),
    );
    state.engine.emit_status().await;
    // This command is driven by the tray popup; never hand it the account address.
    Ok(state.engine.status(true).await)
}

#[tauri::command]
pub async fn app_toggle_startup(app: AppHandle, state: State<'_, AppState>) -> Result<Value, String> {
    toggle_startup(&app, &state).await
}

#[tauri::command]
pub async fn app_confirm_close(app: AppHandle, state: State<'_, AppState>) -> Result<Value, String> {
    state.settings_dirty.store(false, Ordering::SeqCst);
    if let Some(win) = app.get_webview_window("main") {
        win.hide().map_err(|e| e.to_string())?;
    }
    Ok(Value::Null)
}

#[tauri::command]
pub async fn app_open_url(value: Value) -> Result<Value, String> {
    let url = string_field(&value, "url").context("A URL is required").map_err(err)?;
    let parsed = reqwest::Url::parse(&url).map_err(|e| e.to_string())?;
    let allowed = parsed.scheme() == "https"
        && parsed
            .host_str()
            .map(|h| h.eq_ignore_ascii_case("mega.io") || h.eq_ignore_ascii_case("github.com"))
            .unwrap_or(false);
    if !allowed {
        return Err("Blocked URL.".into());
    }
    open::that(parsed.as_str()).map_err(|e| e.to_string())?;
    Ok(Value::Null)
}

/// Prefix of the error returned to the UI when MEGA wants a two-factor code: the rest of the
/// string is the message to show, and the UI reveals the verification-code field.
pub const MFA_REQUIRED_PREFIX: &str = "MFA_REQUIRED:";

#[tauri::command]
pub async fn app_login(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    let email = string_field(&value, "email").context("Email is required").map_err(err)?;
    let password = field(&value, "password")
        .and_then(|v| v.as_str().map(str::to_string))
        .context("Password is required")
        .map_err(err)?;
    let code = string_field(&value, "code").filter(|c| !c.is_empty());
    if email.is_empty() || password.is_empty() {
        return Err("Enter your email and password.".into());
    }
    if let Some(code) = code.as_deref() {
        if !(6..=24).contains(&code.len()) || !code.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err(if code.chars().all(|c| c.is_ascii_digit()) {
                "Enter the 6-digit code from your authenticator app.".into()
            } else {
                "Enter the 6-digit code from your authenticator app (or a recovery code).".into()
            });
        }
    }
    if let Err(e) = state.mega.login(&email, &password, code.as_deref()).await {
        if crate::mega::is_mfa_required(&e) {
            let message = if code.is_some() {
                "That code was not accepted. Codes change every 30 seconds; check your authenticator app and try again."
            } else {
                "This account has two-factor authentication enabled. Enter the 6-digit code from your authenticator app (or a recovery code)."
            };
            return Err(format!("{}{}", MFA_REQUIRED_PREFIX, message));
        }
        return Err(err(e));
    }
    note_account_switch(&state).await?;
    state.engine.notify_signed_in().await;
    state.db.add_activity("info", "Signed in to MEGA", None).map_err(err)?;
    Ok(state.engine.status(false).await)
}

/// Remembers which MEGA account this vault's backups belong to and warns when a different account
/// signs in, because its uploads would land in a different cloud drive than the recorded history.
async fn note_account_switch(state: &AppState) -> Result<(), String> {
    let email = state.mega.status().await.email;
    let Some(email) = email else { return Ok(()) };
    // An imported vault records which account its backups belong to. Once that account signs in,
    // the block on uploads is lifted.
    if let Ok(Some(expected)) = state.db.get_kv("import_email") {
        if !expected.trim().is_empty() {
            if expected.trim().eq_ignore_ascii_case(&email) {
                let _ = state.db.set_kv("import_email", "");
                let _ = state
                    .db
                    .add_activity("info", "Signed in to the account this vault was imported from; uploads are enabled", None);
            } else {
                let _ = state.db.add_activity(
                    "warn",
                    &format!(
                        "This vault was imported from the {} account, but you signed in as {}. Uploads stay blocked until {} signs in.",
                        expected.trim(),
                        email,
                        expected.trim()
                    ),
                    None,
                );
            }
        }
    }
    let previous = state.db.get_kv("backup_account_email").map_err(err)?;
    if let Some(prev) = previous {
        let has_folders = state
            .db
            .list_folders()
            .map(|f| !f.is_empty())
            .unwrap_or(false);
        if !prev.eq_ignore_ascii_case(&email) && has_folders {
            state
                .db
                .add_activity(
                    "warn",
                    &format!(
                        "Signed in as {}, but this vault's backups belong to {}. New snapshots go to the {} cloud drive; sign in with {} to keep the existing history in one place.",
                        email, prev, email, prev
                    ),
                    None,
                )
                .map_err(err)?;
        }
    }
    state.db.set_kv("backup_account_email", &email).map_err(err)?;
    Ok(())
}

#[tauri::command]
pub async fn app_login_session(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    let session = field(&value, "session")
        .and_then(|v| v.as_str().map(str::to_string))
        .context("A session is required")
        .map_err(err)?;
    if session.trim().is_empty() {
        return Err("A session is required.".into());
    }
    let email = string_field(&value, "email");
    state.mega.login_session(session.trim(), email.as_deref()).await.map_err(err)?;
    note_account_switch(&state).await?;
    state.engine.notify_signed_in().await;
    state.db.add_activity("info", "Signed in to MEGA with a session", None).map_err(err)?;
    Ok(state.engine.status(false).await)
}

#[tauri::command]
pub async fn app_logout(state: State<'_, AppState>) -> Result<Value, String> {
    state.mega.logout().await;
    state
        .transfers
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear_finished();
    state.db.add_activity("info", "Signed out of MEGA", None).map_err(err)?;
    state.engine.notify_signed_out().await;
    Ok(state.engine.status(false).await)
}

#[tauri::command]
pub async fn app_get_log_path() -> Result<Value, String> {
    Ok(json!(logger::log_path().to_string_lossy()))
}

/// `open::that` hands its argument to the Windows shell, which also understands URLs, `*.exe`
/// names and `file://` links. Only ever open an existing local folder that belongs to the app or
/// to a backed-up folder, so a malformed or injected path cannot launch something else.
fn under_root(path: &Path, root: &Path) -> bool {
    let norm = |p: &Path| {
        let canon = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let s = canon.to_string_lossy().replace('/', "\\");
        let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
        s.trim_end_matches('\\').to_lowercase()
    };
    let child = norm(path);
    let parent = norm(root);
    !parent.is_empty() && (child == parent || child.starts_with(&format!("{}\\", parent)))
}

#[tauri::command]
pub async fn app_open_path(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    let raw = string_field(&value, "path").context("A path is required").map_err(err)?;
    if raw.contains("://") {
        return Err("Only local folders can be opened.".into());
    }
    let path = PathBuf::from(&raw);
    if !path.is_absolute() || !path.exists() {
        return Err("That folder no longer exists.".into());
    }
    let mut allowed = under_root(&path, &settings::app_data_dir());
    if !allowed {
        for folder in state.db.list_folders().unwrap_or_default() {
            if under_root(&path, Path::new(&folder.local_path)) {
                allowed = true;
                break;
            }
        }
    }
    if !allowed {
        return Err("MegaSyncUnlocked can only open its own folders and backup folders.".into());
    }
    open::that(&path).map_err(|e| e.to_string())?;
    Ok(Value::Null)
}

#[tauri::command]
pub async fn app_bin(state: State<'_, AppState>) -> Result<Value, String> {
    let signed_in = state.mega.is_signed_in().await;
    let days = state
        .settings
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .recycle_days;
    let files = if signed_in {
        state.db.bin_list().map_err(err)?
    } else {
        Vec::new()
    };
    Ok(json!({"days": days, "files": files}))
}

#[tauri::command]
pub async fn app_bin_days(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    let days = u32_field(&value, "days").context("Days are required").map_err(err)?;
    let days = util::clamp(days, 0, 3650);
    {
        let mut settings = state.settings.lock().unwrap_or_else(|e| e.into_inner());
        settings.recycle_days = days;
        let snapshot = settings.clone();
        settings::save_settings(&snapshot).map_err(err)?;
        settings::save_to_db(&state.db, &snapshot).map_err(err)?;
    }
    Ok(Value::Null)
}

#[tauri::command]
pub async fn app_bin_restore(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let ids = ids(&value).context("No files selected").map_err(err)?;
    state.engine.bin_restore(&ids).await.map_err(err)?;
    Ok(Value::Null)
}

#[tauri::command]
pub async fn app_bin_purge(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let ids = ids(&value).context("No files selected").map_err(err)?;
    state.engine.bin_purge(&ids).await.map_err(err)?;
    Ok(Value::Null)
}

fn ids(value: &Value) -> Option<Vec<i64>> {
    field(value, "ids").and_then(|v| {
        v.as_array().map(|a| {
            a.iter()
                .filter_map(|x| x.as_i64().or_else(|| x.as_u64().map(|n| n as i64)))
                .collect()
        })
    })
}

#[tauri::command]
pub async fn app_check_update(app: AppHandle, value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    let force = bool_field(&value, "force");
    let result = updater::check(&state.db, &state.settings, force).await;
    let json = serde_json::to_value(result).unwrap_or(Value::Null);
    // Let every window (notably the main window's Update button) see the latest result.
    let _ = app.emit("update.state", json.clone());
    Ok(json)
}

#[tauri::command]
pub async fn app_apply_update(state: State<'_, AppState>) -> Result<Value, String> {
    let snapshot = state.settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let update = updater::cached(&snapshot);
    updater::apply(&state.db, &state.settings, &update).await.map_err(err)?;
    Ok(Value::Null)
}

#[tauri::command]
pub async fn app_log(value: Value) -> Result<Value, String> {
    let message = string_field(&value, "message").unwrap_or_default();
    logger::log("debug", &format!("UI: {}", message), None);
    Ok(Value::Null)
}

#[tauri::command]
pub async fn app_open_main(app: AppHandle, state: State<'_, AppState>) -> Result<Value, String> {
    if let Some(popup) = app.get_webview_window("popup") {
        let _ = popup.hide();
    }
    show_main(&app, None, None).map_err(err)?;
    state.engine.emit_status().await;
    Ok(Value::Null)
}

#[tauri::command]
pub async fn app_open_transfers(app: AppHandle, state: State<'_, AppState>) -> Result<Value, String> {
    if let Some(popup) = app.get_webview_window("popup") {
        let _ = popup.hide();
    }
    let page = if state.mega.is_signed_in().await {
        "transfers"
    } else {
        "account"
    };
    show_main(&app, Some(page), None).map_err(err)?;
    state.engine.emit_status().await;
    Ok(Value::Null)
}

/// Stops a queued or running upload. The file stays pending and is retried later, or right away
/// through `app_retry_transfer`.
#[tauri::command]
pub async fn app_cancel_transfer(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    let id = i64_field(&value, "id").context("A transfer id is required").map_err(err)?;
    if !state.engine.cancel_transfer(id).await {
        return Err("That transfer already finished.".into());
    }
    Ok(Value::Null)
}

/// Retries a failed or cancelled upload immediately instead of waiting for the backoff timer.
#[tauri::command]
pub async fn app_retry_transfer(value: Value, state: State<'_, AppState>) -> Result<Value, String> {
    require_signin(&state).await?;
    let id = i64_field(&value, "id").context("A transfer id is required").map_err(err)?;
    state.engine.retry_transfer(id).await.map_err(err)
}

#[tauri::command]
pub async fn app_add_backup(app: AppHandle, state: State<'_, AppState>) -> Result<Value, String> {
    if let Some(popup) = app.get_webview_window("popup") {
        let _ = popup.hide();
    }
    if !state.mega.is_signed_in().await {
        show_main(&app, Some("account"), None).map_err(err)?;
        return Ok(Value::Null);
    }
    show_main(&app, Some("files"), Some("addFolder")).map_err(err)?;
    state.engine.emit_status().await;
    Ok(Value::Null)
}

#[tauri::command]
pub async fn app_quit(app: AppHandle) -> Result<Value, String> {
    app.exit(0);
    Ok(Value::Null)
}

fn show_main(app: &AppHandle, page: Option<&str>, action: Option<&str>) -> anyhow::Result<()> {
    let win = app.get_webview_window("main").context("Main window is missing")?;
    win.show()?;
    if win.is_minimized()? {
        win.unminimize()?;
    }
    win.set_focus()?;
    if page.is_some() || action.is_some() {
        let payload = json!({"page": page, "action": action});
        let _ = app.emit("navigate", payload);
    }
    let _ = app.emit("window.state", json!({"maximized": win.is_maximized().unwrap_or(false)}));
    Ok(())
}

pub fn is_dirty(state: &AppState) -> bool {
    state.settings_dirty.load(Ordering::SeqCst)
}

pub fn path_exists(path: &str) -> bool {
    Path::new(path).exists()
}
