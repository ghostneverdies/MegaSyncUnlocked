use std::io::Cursor;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context};
use chrono::Utc;
use serde::Serialize;
use serde_json::Value;

use crate::db::Db;
use crate::settings::{self, AppSettings};
use crate::util::{now_iso, parse_iso, version_compare};

const REPO: &str = "ghostneverdies/MegaSyncUnlocked";
const API: &str = "https://api.github.com/repos/ghostneverdies/MegaSyncUnlocked/releases/latest";
const CHECK_INTERVAL_HOURS: i64 = 12;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateState {
    pub available: bool,
    pub version: Option<String>,
    pub current: String,
    pub release_url: Option<String>,
    pub installer_url: Option<String>,
    pub portable_url: Option<String>,
    pub installed: bool,
    pub portable: bool,
    pub configured: bool,
    pub error: Option<String>,
}

pub fn current_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

pub fn installed() -> bool {
    std::env::current_exe()
        .map(|p| p.parent().map(|d| d.join("install.mutex").exists()).unwrap_or(false))
        .unwrap_or(false)
}

pub fn is_due(last: Option<&str>) -> bool {
    match parse_iso(last) {
        None => true,
        Some(at) => {
            at > Utc::now()
                || Utc::now()
                    .signed_duration_since(at)
                    .num_hours()
                    >= CHECK_INTERVAL_HOURS
        }
    }
}

pub fn cached(settings: &AppSettings) -> UpdateState {
    let current = current_version();
    let version = settings.update_version.clone().filter(|v| {
        !v.trim().is_empty() && version_compare(v, &current) == std::cmp::Ordering::Greater
    });
    UpdateState {
        available: version.is_some(),
        version,
        current,
        release_url: settings.update_release_url.clone(),
        installer_url: settings.update_installer_url.clone(),
        portable_url: settings.update_portable_url.clone(),
        installed: installed(),
        portable: !installed(),
        configured: true,
        error: None,
    }
}

pub async fn check(db: &Db, settings: &Arc<std::sync::Mutex<AppSettings>>, force: bool) -> UpdateState {
    let current = current_version();
    let snapshot = {
        let guard = settings.lock().unwrap_or_else(|e| e.into_inner());
        guard.clone()
    };
    if !force && !is_due(snapshot.last_update_check_utc.as_deref()) {
        return cached(&snapshot);
    }

    let result = fetch_latest(&current).await;
    match result {
        Ok(mut state) => {
            state.current = current.clone();
            state.installed = installed();
            state.portable = !state.installed;
            let mut updated = snapshot;
            updated.last_update_check_utc = Some(now_iso());
            updated.update_version = state.version.clone().filter(|_| state.available);
            updated.update_release_url = state.release_url.clone().filter(|_| state.available);
            updated.update_installer_url = state.installer_url.clone();
            updated.update_portable_url = state.portable_url.clone();
            *settings.lock().unwrap_or_else(|e| e.into_inner()) = updated.clone();
            let _ = settings::save_settings(&updated);
            let _ = settings::save_to_db(db, &updated);
            state.configured = true;
            state
        }
        Err(e) => UpdateState {
            available: false,
            version: None,
            current,
            release_url: snapshot.update_release_url.clone(),
            installer_url: snapshot.update_installer_url.clone(),
            portable_url: snapshot.update_portable_url.clone(),
            installed: installed(),
            portable: !installed(),
            configured: true,
            error: Some(e.to_string()),
        },
    }
}

async fn fetch_latest(current: &str) -> anyhow::Result<UpdateState> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(300))
        .user_agent("MegaSyncUnlocked-Updater")
        .build()?;
    let release: Value = client.get(API).send().await?.error_for_status()?.json().await?;
    let tag = release
        .get("tag_name")
        .and_then(Value::as_str)
        .context("Release has no tag")?
        .trim_start_matches('v')
        .to_string();
    let available = version_compare(&tag, current) == std::cmp::Ordering::Greater;
    let release_url = release
        .get("html_url")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("https://github.com/{}/releases/latest", REPO));
    let mut installer = None;
    let mut portable = None;
    if let Some(assets) = release.get("assets").and_then(Value::as_array) {
        for asset in assets {
            let Some(name) = asset.get("name").and_then(Value::as_str) else { continue };
            let Some(url) = asset.get("browser_download_url").and_then(Value::as_str) else { continue };
            let lower = name.to_lowercase();
            if lower.ends_with(".exe") {
                let preferred = lower.contains("setup") || lower.contains("installer")
                    || lower.starts_with("megasyncunlocked");
                if installer.is_none() || preferred {
                    installer = Some(url.to_string());
                }
            } else if lower.ends_with(".zip") {
                let preferred = lower.contains("portable") || lower.starts_with("megasyncunlocked");
                if portable.is_none() || preferred {
                    portable = Some(url.to_string());
                }
            }
        }
    }
    Ok(UpdateState {
        available,
        version: Some(tag),
        current: current.to_string(),
        release_url: Some(release_url),
        installer_url: installer,
        portable_url: portable,
        installed: installed(),
        portable: !installed(),
        configured: true,
        error: None,
    })
}

pub async fn apply(
    db: &Db,
    settings: &Arc<std::sync::Mutex<AppSettings>>,
    state: &UpdateState,
) -> anyhow::Result<()> {
    let state = if state.available {
        state.clone()
    } else {
        let snapshot = settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let cached = cached(&snapshot);
        if cached.available {
            cached
        } else {
            check(db, settings, true).await
        }
    };
    let release_url = state.release_url.clone().unwrap_or_else(|| {
        format!("https://github.com/{}/releases/latest", REPO)
    });

    // The release tag comes from the network: keep only harmless characters before using it in a
    // file name, and include the process id so a stale or planted temp file is never overwritten.
    let tag: String = state
        .version
        .clone()
        .unwrap_or_else(|| "latest".to_string())
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-' || *c == '_')
        .take(40)
        .collect();
    let tag = if tag.is_empty() { "latest".to_string() } else { tag };

    if state.installed {
        let Some(url) = state.installer_url.clone() else {
            if let Some(release_url) = state.release_url.clone() {
                open::that(&release_url)?;
                return Ok(());
            }
            anyhow::bail!("No installer URL in cached update");
        };
        let bytes = download(&url).await?;
        let temp = std::env::temp_dir().join(format!(
            "MegaSyncUnlocked-Setup-{}-{}.exe",
            tag,
            std::process::id()
        ));
        std::fs::write(&temp, bytes)?;
        let script = write_script("update.ps1", INSTALL_SCRIPT)?;
        spawn_powershell(&script, &[
            "-ProcessId".to_string(),
            std::process::id().to_string(),
            "-Installer".to_string(),
            temp.to_string_lossy().into_owned(),
            "-AppPath".to_string(),
            std::env::current_exe()?.to_string_lossy().into_owned(),
        ])?;
    } else if state.portable {
        let Some(url) = state.portable_url.clone() else {
            if let Some(release_url) = state.release_url.clone() {
                open::that(&release_url)?;
                return Ok(());
            }
            anyhow::bail!("No portable URL in cached update");
        };
        let bytes = download(&url).await?;
        let root = std::env::temp_dir().join(format!(
            "MegaSyncUnlocked-portable-{}-{}",
            tag,
            std::process::id()
        ));
        let files = root.join("files");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&files)?;
        extract_zip(&bytes, &files)?;
        let script = write_script("update-portable.ps1", PORTABLE_SCRIPT)?;
        spawn_powershell(&script, &[
            "-ProcessId".to_string(),
            std::process::id().to_string(),
            "-Source".to_string(),
            files.to_string_lossy().into_owned(),
            "-Destination".to_string(),
            std::env::current_exe()?
                .parent()
                .context("Missing app directory")?
                .to_string_lossy()
                .into_owned(),
            "-AppPath".to_string(),
            std::env::current_exe()?.to_string_lossy().into_owned(),
            "-Cleanup".to_string(),
            root.to_string_lossy().into_owned(),
        ])?;
    } else {
        open::that(&release_url)?;
    }
    Ok(())
}

async fn download(url: &str) -> anyhow::Result<Vec<u8>> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(300))
        .user_agent("MegaSyncUnlocked-Updater")
        .build()?;
    let response = client.get(url).send().await?.error_for_status()?;
    Ok(response.bytes().await?.to_vec())
}

fn extract_zip(bytes: &[u8], target: &Path) -> anyhow::Result<()> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        let Some(name) = file.enclosed_name() else { continue };
        let mut out = target.to_path_buf();
        for part in name.components() {
            match part {
                Component::Normal(p) => out.push(p),
                _ => return Err(anyhow!("Invalid path in update archive")),
            }
        }
        if file.is_dir() {
            std::fs::create_dir_all(&out)?;
        } else {
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut writer = std::fs::File::create(&out)?;
            std::io::copy(&mut file, &mut writer)?;
        }
    }
    Ok(())
}

fn write_script(name: &str, body: &str) -> anyhow::Result<PathBuf> {
    let path = std::env::temp_dir().join(name);
    std::fs::write(&path, body)?;
    Ok(path)
}

fn spawn_powershell(script: &Path, args: &[String]) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let mut cmd = std::process::Command::new("powershell.exe");
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd.args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(script)
        .args(args);
        cmd.spawn()?;
    }
    #[cfg(not(windows))]
    {
        let _ = (script, args);
    }
    Ok(())
}

const INSTALL_SCRIPT: &str = r#"
param([int]$ProcessId, [string]$Installer, [string]$AppPath)
$deadline = (Get-Date).AddMinutes(3)
while (Get-Process -Id $ProcessId -ErrorAction SilentlyContinue) {
  if ((Get-Date) -gt $deadline) { break }
  Start-Sleep -Milliseconds 250
}
Start-Sleep -Milliseconds 800
Start-Process -FilePath $Installer -ArgumentList '/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART','/CLOSEAPPLICATIONS' -Wait
Start-Process -FilePath $AppPath
"#;

const PORTABLE_SCRIPT: &str = r#"
param([int]$ProcessId, [string]$Source, [string]$Destination, [string]$AppPath, [string]$Cleanup)
$deadline = (Get-Date).AddMinutes(3)
while (Get-Process -Id $ProcessId -ErrorAction SilentlyContinue) {
  if ((Get-Date) -gt $deadline) { break }
  Start-Sleep -Milliseconds 250
}
Start-Sleep -Milliseconds 800
Get-ChildItem -Path $Source -Recurse -Force | ForEach-Object {
  $rel = $_.FullName.Substring($Source.Length).TrimStart('\','/')
  if ($rel -eq 'install.mutex' -or $rel -eq 'state.db' -or $rel -eq 'settings.json') { return }
  $target = Join-Path $Destination $rel
  if ($_.PSIsContainer) { New-Item -ItemType Directory -Path $target -Force | Out-Null }
  else { New-Item -ItemType Directory -Path (Split-Path $target) -Force | Out-Null; Copy-Item -Path $_.FullName -Destination $target -Force }
}
Start-Process -FilePath $AppPath
Remove-Item -Path $Cleanup -Recurse -Force -ErrorAction SilentlyContinue
"#;
