use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use chrono::Utc;
use serde_json::{json, Value};

use crate::settings;

static LOG_LOCK: Mutex<()> = Mutex::new(());

pub fn log_path() -> PathBuf {
    settings::app_data_dir().join("logs").join("app.log")
}

/// Long-term archive of the notifications and upload history that the app clears from its UI on
/// every launch. Kept in its own file in the app data folder, separate from `app.log` and from the
/// debug log in the temp directory.
pub fn history_log_path() -> PathBuf {
    settings::app_data_dir().join("logs").join("history.log")
}

/// Appends lines to the history log only (never to the debug log).
fn append_history(lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let _guard = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let stamp = Utc::now().format("%Y-%m-%d %H:%M:%S");
    let mut buf = format!(
        "===== {} launch: {} notification/history item(s) =====\r\n",
        stamp,
        lines.len()
    );
    for line in lines {
        buf.push_str(line);
        buf.push_str("\r\n");
    }
    let _ = std::fs::create_dir_all(settings::app_data_dir().join("logs"));
    let _ = append(&history_log_path(), &buf, 5_000_000);
}

/// Copies every stored notification and upload-history row to the history log, then removes them
/// from the database so the app starts each launch with a clean list.
pub fn archive_and_clear_activity(db: &crate::db::Db) {
    let rows = match db.all_activity() {
        Ok(rows) if rows.is_empty() => return,
        Ok(rows) => rows,
        Err(e) => {
            log(
                "warn",
                &format!("Could not read notifications/history for archiving: {}", e),
                None,
            );
            return;
        }
    };
    let clean = |s: &str| s.replace(['\r', '\n'], " ");
    let lines: Vec<String> = rows
        .iter()
        .map(|r| {
            let path_part = r
                .path
                .as_deref()
                .map(|p| format!(" | {}", clean(p)))
                .unwrap_or_default();
            format!(
                "{} [{}]{} {}",
                r.time_utc,
                r.level,
                path_part,
                clean(&r.message)
            )
        })
        .collect();
    append_history(&lines);
    if let Err(e) = db.clear_activity() {
        log(
            "warn",
            &format!("Could not clear notifications/history: {}", e),
            None,
        );
    }
}

fn debug_path() -> PathBuf {
    std::env::temp_dir().join("megasyncunlocked_debug.txt")
}

fn append(path: &PathBuf, line: &str, max: u64) -> bool {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.len() >= max {
            let rotated = path.with_extension("log.1");
            let _ = std::fs::remove_file(&rotated);
            let _ = std::fs::rename(path, &rotated);
        }
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        return file.write_all(line.as_bytes()).is_ok();
    }
    false
}

pub fn log(level: &str, message: &str, path: Option<&str>) {
    let stamp = Utc::now().format("%Y-%m-%d %H:%M:%S%.3f");
    let path_part = path
        .map(|p| format!("|{}", p.replace(['\r', '\n'], " ")))
        .unwrap_or_default();
    let line = format!("{} [{}]{} {}\r\n", stamp, level, path_part, message);
    let _guard = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _ = std::fs::create_dir_all(settings::app_data_dir());
    if !append(&log_path(), &line, 2_000_000) {
        let _ = append(&debug_path(), &line, 5_000_000);
    }
    let _ = append(&debug_path(), &line, 5_000_000);
}

pub fn activity(level: &str, message: &str, path: Option<&str>) -> Value {
    log(level, message, path);
    json!({
        "level": level,
        "message": message,
        "path": path,
        "timeUtc": Utc::now().to_rfc3339()
    })
}
