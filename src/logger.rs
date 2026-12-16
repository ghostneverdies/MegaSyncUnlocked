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
