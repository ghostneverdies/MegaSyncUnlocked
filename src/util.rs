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

/// Windows limits most file APIs to paths of 260 characters unless they use the "verbatim"
/// form (`\\?\C:\...` or `\\?\UNC\server\share\...`). Deeply nested backup folders routinely
/// exceed that, so every file open passes through this helper. Relative paths and other
/// platforms are returned unchanged.
pub fn long_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let Some(text) = path.to_str() else { return path.to_path_buf() };
        if text.starts_with(r"\\?\") || text.starts_with(r"\\.\") {
            return path.to_path_buf();
        }
        if let Some(rest) = text.strip_prefix(r"\\") {
            // UNC share: \\server\share\dir -> \\?\UNC\server\share\dir
            return PathBuf::from(format!(r"\\?\UNC\{}", rest));
        }
        let bytes = text.as_bytes();
        let is_drive_abs = bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/');
        if is_drive_abs {
            return PathBuf::from(format!(r"\\?\{}", text));
        }
        path.to_path_buf()
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

/// Windows error codes returned when another program (Word, Excel, a sync client, an antivirus
/// scanner, the indexer) has the file open at the moment we try to read it.
#[cfg(windows)]
fn is_transient_open_error(err: &std::io::Error) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    matches!(err.raw_os_error(), Some(ERROR_SHARING_VIOLATION) | Some(ERROR_LOCK_VIOLATION))
}

#[cfg(not(windows))]
fn is_transient_open_error(_err: &std::io::Error) -> bool {
    false
}

/// Opens a file for reading, retrying briefly when Windows reports a sharing/lock violation
/// (a file that is open in another program is often readable again a few hundred milliseconds
/// later). Long paths are handled through `long_path`.
pub fn open_for_read(path: &Path) -> std::io::Result<std::fs::File> {
    let path = long_path(path);
    let mut attempt = 0u32;
    loop {
        match std::fs::File::open(&path) {
            Ok(file) => return Ok(file),
            Err(e) if is_transient_open_error(&e) && attempt < 6 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(50 * attempt as u64));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Async variant of `open_for_read` used for uploads.
pub async fn open_for_read_async(path: &Path) -> std::io::Result<tokio::fs::File> {
    let path = long_path(path);
    let mut attempt = 0u32;
    loop {
        match tokio::fs::File::open(&path).await {
            Ok(file) => return Ok(file),
            Err(e) if is_transient_open_error(&e) && attempt < 6 => {
                attempt += 1;
                tokio::time::sleep(std::time::Duration::from_millis(50 * attempt as u64)).await;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Async metadata lookup that understands long paths.
pub async fn metadata_async(path: &Path) -> std::io::Result<std::fs::Metadata> {
    let path = long_path(path);
    tokio::fs::metadata(&path).await
}

/// Blocking metadata lookup that understands long paths.
pub fn metadata(path: &Path) -> std::io::Result<std::fs::Metadata> {
    std::fs::metadata(long_path(path))
}

pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = open_for_read(path)?;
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

/// Canonical text form for a backup folder root: trimmed, without trailing separators, while
/// keeping drive roots (`C:\`) and plain `/` intact. Used so the same folder cannot be added
/// twice with different spellings (`C:\Docs\` vs `c:\docs`).
pub fn normalize_local_root(path: &str) -> String {
    let trimmed = path.trim();
    let stripped = trimmed.trim_end_matches(['\\', '/']);
    if stripped.is_empty() {
        let starts_unc = trimmed.starts_with("\\\\");
        if starts_unc {
            trimmed.to_string()
        } else {
            "/".to_string()
        }
    } else if stripped.len() == 2 && stripped.ends_with(':') {
        format!("{}\\", stripped)
    } else {
        stripped.to_string()
    }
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
    let norm = |p: &Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    let full = norm(path);
    let data = norm(&crate::settings::app_data_dir());
    if !data.is_empty() && (full == data || full.starts_with(&format!("{}\\", data))) {
        return true;
    }
    if let Ok(temp) = std::env::var("TEMP") {
        let self_dir = norm(&PathBuf::from(temp).join(APP_NAME));
        if !self_dir.is_empty() && (full == self_dir || full.starts_with(&format!("{}\\", self_dir))) {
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

/// Canonical form of a MEGA folder path chosen as a backup destination: always starts with `/`,
/// no trailing slash, forward slashes, no empty or `.`/`..` segments. Rejects the bare root so a
/// folder's files can never be scattered across the whole MEGA drive.
pub fn normalize_remote_root(input: &str) -> anyhow::Result<String> {
    let cleaned = input.trim().replace('\\', "/");
    let stripped = cleaned.trim_matches('/');
    if stripped.is_empty() {
        anyhow::bail!("Enter a folder path inside MEGA, for example /Backups/Work");
    }
    if stripped.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..") {
        anyhow::bail!("The MEGA destination cannot contain empty, '.' or '..' path segments");
    }
    Ok(format!("/{}", stripped))
}

/// True when two remote roots are the same folder or one contains the other.
pub fn remote_roots_overlap(a: &str, b: &str) -> bool {
    let a = a.trim_matches('/').to_lowercase();
    let b = b.trim_matches('/').to_lowercase();
    a == b || a.starts_with(&format!("{}/", b)) || b.starts_with(&format!("{}/", a))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_root_normalization_and_overlap() {
        assert_eq!(normalize_remote_root(" /Backups/Work/ ").unwrap(), "/Backups/Work");
        assert_eq!(normalize_remote_root("Backups\\Work").unwrap(), "/Backups/Work");
        assert!(normalize_remote_root("/").is_err());
        assert!(normalize_remote_root("").is_err());
        assert!(normalize_remote_root("/a/../b").is_err());
        assert!(normalize_remote_root("/a//b").is_err());
        assert!(remote_roots_overlap("/Backups/Work", "/backups/work"));
        assert!(remote_roots_overlap("/Backups", "/Backups/Work"));
        assert!(remote_roots_overlap("/Backups/Work/Sub", "/Backups/Work"));
        assert!(!remote_roots_overlap("/Backups/Work", "/Backups/Play"));
    }

    #[test]
    fn long_path_keeps_relative_and_short_paths_alone() {
        // Relative paths must not get a verbatim prefix (it would change what they refer to).
        assert_eq!(long_path(Path::new("a/b/c.txt")), PathBuf::from("a/b/c.txt"));
        #[cfg(not(windows))]
        assert_eq!(long_path(Path::new("C:\\data\\x.txt")), PathBuf::from("C:\\data\\x.txt"));
    }

    #[cfg(windows)]
    #[test]
    fn long_path_adds_verbatim_prefix_on_windows() {
        assert_eq!(long_path(Path::new("C:\\data\\x.txt")), PathBuf::from(r"\\?\C:\data\x.txt"));
        assert_eq!(long_path(Path::new(r"\\server\share\x")), PathBuf::from(r"\\?\UNC\server\share\x"));
        // Already verbatim: untouched (never double-prefixed).
        assert_eq!(long_path(Path::new(r"\\?\C:\data\x.txt")), PathBuf::from(r"\\?\C:\data\x.txt"));
    }

    #[test]
    fn sha256_file_reads_long_content() {
        let dir = std::env::temp_dir().join(format!("mega-util-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("payload.bin");
        let data = vec![7u8; 1024 * 1024 + 3];
        std::fs::write(&file, &data).unwrap();
        let hash = sha256_file(&file).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let mut hasher = Sha256::new();
        hasher.update(&data);
        assert_eq!(hash, hex::encode(hasher.finalize()));
    }

    #[test]
    fn local_root_normalization() {
        assert_eq!(normalize_local_root("C:\\Docs\\"), "C:\\Docs");
        assert_eq!(normalize_local_root("  C:\\Docs  "), "C:\\Docs");
        assert_eq!(normalize_local_root("C:\\"), "C:\\");
        assert_eq!(normalize_local_root("/"), "/");
        assert_eq!(normalize_local_root("\\\\server\\share\\"), "\\\\server\\share");
    }

    #[test]
    fn wildcard_and_exclusions() {
        assert!(wildcard_match("*.tmp", "Report.TMP"));
        assert!(wildcard_match("~$*", "~$Doc.docx"));
        assert!(!wildcard_match("*.tmp", "notes.txt"));
        let settings = AppSettings::default();
        assert!(is_excluded("project/node_modules/x.js", &settings));
        assert!(is_excluded("a/b/Thumbs.db", &settings));
        assert!(is_excluded("~$budget.xlsx", &settings));
        assert!(!is_excluded("src/main.rs", &settings));
    }

    #[test]
    fn safe_join_rejects_traversal() {
        let root = Path::new("C:\\Backup");
        assert!(safe_join(root, "../evil.txt").is_none());
        assert!(safe_join(root, "a/../../evil.txt").is_none());
        // An absolute Windows path is rejected by the Prefix component; on Linux (where the tests
        // also run) "C:/..." is just a normal name, so only assert the drive case on Windows.
        #[cfg(windows)]
        assert!(safe_join(root, "C:\\Windows\\x").is_none());
        assert_eq!(safe_join(root, "a/b.txt").unwrap(), Path::new("C:\\Backup/a/b.txt"));
    }

    #[test]
    fn remote_dirs_layout() {
        let (history, current) = remote_dirs("/Apps/MegaSyncUnlocked", "sub/file.txt");
        assert_eq!(history, "/Apps/MegaSyncUnlocked/History/sub/file.txt");
        assert_eq!(current, "/Apps/MegaSyncUnlocked/Current/sub");
    }
}
