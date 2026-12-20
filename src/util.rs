use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

use crate::settings::{AppSettings, APP_NAME};

pub fn now_iso() -> String {
    Utc::now().to_rfc3339()
}

pub fn parse_iso(value: Option<&str>) -> Option<DateTime<Utc>> {
    value.and_then(|v| DateTime::parse_from_rfc3339(v).ok()).map(|v| v.with_timezone(&Utc))
}

pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(hex::encode(hasher.finalize()))
}

pub fn short_hash(hash: &str, len: usize) -> String {
    hash.chars().take(len).collect()
}

pub fn normalize_rel(value: &str) -> String {
    value.replace('\\', "/").trim_matches('/').to_string()
}

pub fn wildcard_match(pattern: &str, name: &str) -> bool {
    let p = pattern.to_lowercase();
    let n = name.to_lowercase();
    let tokens: Vec<char> = p.chars().collect();
    let chars: Vec<char> = n.chars().collect();
    let mut pi = 0usize;
    let mut ni = 0usize;
    let mut star: Option<usize> = None;
    let mut match_i = 0usize;
    while ni < chars.len() {
        if pi < tokens.len() && (tokens[pi] == '?' || tokens[pi] == chars[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < tokens.len() && tokens[pi] == '*' {
            star = Some(pi);
            pi += 1;
            match_i = ni;
        } else if let Some(s) = star {
            pi = s + 1;
            match_i += 1;
            ni = match_i;
        } else {
            return false;
        }
    }
    while pi < tokens.len() && tokens[pi] == '*' {
        pi += 1;
    }
    pi == tokens.len()
}

pub fn is_excluded(rel: &str, settings: &AppSettings) -> bool {
    let rel = normalize_rel(rel);
    let name = rel.rsplit('/').next().unwrap_or("");
    if name.starts_with("~$") {
        return true;
    }
    let lower = rel.to_lowercase();
    for folder in &settings.exclude_folders {
        if folder.is_empty() {
            continue;
        }
        let f = normalize_rel(folder).to_lowercase();
        if lower.split('/').any(|part| part == f) {
            return true;
        }
    }
    for pattern in &settings.exclude_patterns {
        if wildcard_match(pattern, name) {
            return true;
        }
    }
    if !settings.backup_exe_dll && (name.to_lowercase().ends_with(".exe") || name.to_lowercase().ends_with(".dll")) {
        return true;
    }
    false
}

pub fn is_self_path(path: &Path) -> bool {
    let full = path.to_string_lossy().to_lowercase();
    let data = crate::settings::app_data_dir().to_string_lossy().to_lowercase();
    if full.starts_with(&data) {
        return true;
    }
    if let Ok(temp) = std::env::var("TEMP") {
        let self_dir = PathBuf::from(temp).join(APP_NAME).to_string_lossy().to_lowercase();
        if full.starts_with(&self_dir) {
            return true;
        }
    }
    path.file_name()
        .map(|n| n.to_string_lossy().eq_ignore_ascii_case("megasyncunlocked_debug.txt"))
        .unwrap_or(false)
}

pub fn safe_join(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut out = root.to_path_buf();
    for part in Path::new(&rel.replace('\\', "/")).components() {
        match part {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(out)
}

pub fn sanitize_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c })
        .collect();
    if cleaned.trim().is_empty() {
        "file".to_string()
    } else {
        cleaned
    }
}

pub fn remote_dirs(root: &str, rel: &str) -> (String, String) {
    let root = root.trim().trim_matches('/');
    let rel = normalize_rel(rel);
    let parent = rel.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
    let suffix = if parent.is_empty() {
        String::new()
    } else {
        format!("/{}", parent.replace('\\', "/"))
    };
    (
        format!("/{}/History/{}", root, rel.replace('\\', "/")),
        format!("/{}/Current{}", root, suffix),
    )
}

pub fn version_name(utc: DateTime<Utc>, hash: &str, original: &str) -> String {
    format!(
        "{}__{}__{}",
        utc.format("%Y-%m-%dT%H-%M-%SZ"),
        short_hash(hash, 12),
        sanitize_name(original.rsplit(['/', '\\']).next().unwrap_or(original))
    )
}

pub fn restart_app() -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let pid = std::process::id();

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        std::process::Command::new(exe)
            .creation_flags(CREATE_NO_WINDOW)
            .arg(format!("--wait-pid={}", pid))
            .spawn()?;
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new(exe)
            .arg(format!("--wait-pid={}", pid))
            .spawn()?;
    }
    Ok(())
}

pub fn is_legacy_remote_root(path: &str) -> bool {
    let p = path.trim().trim_matches('/').to_lowercase();
    if !p.starts_with("apps/megasync") {
        return false;
    }
    let tail = p.trim_start_matches("apps/megasync");
    tail.contains("vault") || tail.contains("vaunt")
}

pub fn version_compare(a: &str, b: &str) -> std::cmp::Ordering {
    let pa: Vec<u64> = a
        .trim_start_matches('v')
        .split('.')
        .map(|v| v.parse().unwrap_or(0))
        .collect();
    let pb: Vec<u64> = b
        .trim_start_matches('v')
        .split('.')
        .map(|v| v.parse().unwrap_or(0))
        .collect();
    for i in 0..pa.len().max(pb.len()) {
        let x = *pa.get(i).unwrap_or(&0);
        let y = *pb.get(i).unwrap_or(&0);
        match x.cmp(&y) {
            std::cmp::Ordering::Equal => {}
            other => return other,
        }
    }
    std::cmp::Ordering::Equal
}

pub fn clamp<T: Ord>(value: T, min: T, max: T) -> T {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

/// `std::fs::canonicalize` returns Windows "verbatim" paths (`\\?\C:\...`). They look odd in the UI and
/// the Windows shell APIs reject them, so strip the prefix (keeping UNC shares valid).
pub fn strip_verbatim(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{}", rest)
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.to_string()
    }
}
