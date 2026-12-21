use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context};
use chrono::{DateTime, Utc};
use futures::io::AsyncWriteExt as _;
use mega::LastModified;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

use crate::{logger, security, settings};

/// Marker error for "the MEGA session is no longer valid", so callers can tell an expired session
/// apart from a transient failure (network hiccup, quota, missing node, ...) without matching on
/// error text.
#[derive(Debug)]
pub struct SessionExpired;

impl std::fmt::Display for SessionExpired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MEGA session expired. Sign in again.")
    }
}

impl std::error::Error for SessionExpired {}

/// Marker error for "MEGA wants the 6-digit two-factor code" (account has 2FA enabled and no
/// code was supplied, or the supplied code was not accepted).
#[derive(Debug)]
pub struct MfaRequired;

impl std::fmt::Display for MfaRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Two-factor verification code required.")
    }
}

impl std::error::Error for MfaRequired {}

/// True when `e` (or anything in its cause chain) is MEGA's EMFAREQUIRED answer.
pub fn is_mfa_required(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| cause.is::<MfaRequired>())
}

/// True when `e` (or anything in its cause chain) means the MEGA session is no longer valid.
pub fn is_session_error(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| cause.is::<SessionExpired>())
}

/// MEGA API codes that mean "this session id is no longer accepted".
fn is_session_code(code: mega::ErrorCode) -> bool {
    matches!(code, mega::ErrorCode::ESID)
}

fn is_session_mega_error(e: &mega::Error, allow_enoent: bool) -> bool {
    match e {
        mega::Error::MissingUserSession | mega::Error::InvalidSessionKind => true,
        mega::Error::MegaError { code, .. } => {
            is_session_code(*code) || (allow_enoent && *code == mega::ErrorCode::ENOENT)
        }
        _ => false,
    }
}

/// Converts a mega-rs error into an `anyhow::Error`, tagging session failures so the sync engine
/// can react to them specifically.
fn map_mega_error(e: mega::Error) -> anyhow::Error {
    if is_session_mega_error(&e, false) {
        anyhow::Error::new(SessionExpired)
    } else {
        anyhow!(e)
    }
}

#[derive(Clone, Default)]
struct AccountSnapshot {
    email: Option<String>,
    storage_total: u64,
    storage_used: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedCredentials {
    pub email: Option<String>,
    pub password: Option<String>,
    pub session: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MegaStatus {
    pub signed_in: bool,
    pub session_expired: bool,
    pub email: Option<String>,
    pub saved_email: Option<String>,
    pub storage_total: u64,
    pub storage_used: u64,
    pub storage_sent: u64,
}

/// Shared rate limiter for transfers: callers reserve bytes and are told how long to wait before
/// sending them. A limit of 0 KB/s means unlimited. One limiter is shared by all uploads (and one
/// by all downloads), so the limit applies to the total bandwidth, not per file.
pub struct RateLimiter {
    bytes_per_sec: AtomicU64,
    next_slot: std::sync::Mutex<Instant>,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self {
            bytes_per_sec: AtomicU64::new(0),
            next_slot: std::sync::Mutex::new(Instant::now()),
        }
    }

    /// Sets the limit in KB/s (1 KB = 1024 bytes); 0 removes the limit.
    pub fn set_kbps(&self, kbps: u32) {
        self.bytes_per_sec.store(kbps as u64 * 1024, AtomicOrdering::SeqCst);
    }

    pub fn limit_kbps(&self) -> u32 {
        (self.bytes_per_sec.load(AtomicOrdering::SeqCst) / 1024) as u32
    }

    /// Reserves `bytes` and returns how long the caller should pause before transferring them.
    pub fn reserve(&self, bytes: u64) -> Duration {
        self.reserve_at(bytes, Instant::now())
    }

    fn reserve_at(&self, bytes: u64, now: Instant) -> Duration {
        let bps = self.bytes_per_sec.load(AtomicOrdering::SeqCst);
        if bps == 0 || bytes == 0 {
            return Duration::ZERO;
        }
        let cost = Duration::from_secs_f64(bytes as f64 / bps as f64);
        let mut next = self.next_slot.lock().unwrap_or_else(|e| e.into_inner());
        // When the connection was idle, start the schedule at "now" instead of building up credit;
        // the first chunk still waits its own transfer time so the average rate stays at the limit.
        let start = if *next > now { *next } else { now };
        let slot_end = start + cost;
        *next = slot_end;
        slot_end.saturating_duration_since(now)
    }
}

pub struct MegaClient {
    inner: Mutex<Option<mega::Client>>,
    credentials: Mutex<SavedCredentials>,
    expired: Mutex<bool>,
    sent: Arc<std::sync::Mutex<u64>>,
    /// Global upload and download rate limiters (0 = unlimited).
    upload_limiter: Arc<RateLimiter>,
    download_limiter: Arc<RateLimiter>,
    /// Serialises automatic re-authentication so parallel upload failures trigger a single login.
    reauth: Mutex<()>,
    /// Cached account info (email + quota). Refreshed at most every `ACCOUNT_TTL`; also lets
    /// `status()` answer while an upload holds the client lock.
    account: Mutex<Option<(Instant, AccountSnapshot)>>,
}

const ACCOUNT_TTL: Duration = Duration::from_secs(30);

/// Counter for unique temporary names when several downloads finish at once.
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

impl MegaClient {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(None),
            credentials: Mutex::new(SavedCredentials::default()),
            expired: Mutex::new(false),
            sent: Arc::new(std::sync::Mutex::new(0)),
            upload_limiter: Arc::new(RateLimiter::new()),
            download_limiter: Arc::new(RateLimiter::new()),
            reauth: Mutex::new(()),
            account: Mutex::new(None),
        }
    }

    /// Applies the upload speed limit (KB/s, 0 = unlimited) to every upload, including ones that
    /// are already running.
    pub fn set_upload_limit_kbps(&self, kbps: u32) {
        self.upload_limiter.set_kbps(kbps);
    }

    /// Applies the download speed limit (KB/s, 0 = unlimited) to restores and version downloads.
    pub fn set_download_limit_kbps(&self, kbps: u32) {
        self.download_limiter.set_kbps(kbps);
    }

    fn credentials_path() -> PathBuf {
        settings::app_data_dir().join("credentials.json")
    }

    fn load_credentials() -> SavedCredentials {
        let Ok(text) = std::fs::read_to_string(Self::credentials_path()) else {
            return SavedCredentials::default();
        };
        let Ok(raw) = serde_json::from_str::<SavedCredentials>(&text) else {
            return SavedCredentials::default();
        };
        SavedCredentials {
            email: raw.email,
            password: raw.password.and_then(|v| security::unprotect_string(&v).ok()),
            session: raw.session.and_then(|v| security::unprotect_string(&v).ok()),
        }
    }

    fn save_credentials(credentials: &SavedCredentials) -> anyhow::Result<()> {
        let path = Self::credentials_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let protected = SavedCredentials {
            email: credentials.email.clone(),
            password: credentials
                .password
                .as_ref()
                .map(|v| security::protect_string(v))
                .transpose()
                .map_err(|e| anyhow!(e))?,
            session: credentials
                .session
                .as_ref()
                .map(|v| security::protect_string(v))
                .transpose()
                .map_err(|e| anyhow!(e))?,
        };
        std::fs::write(path, serde_json::to_string_pretty(&protected)?)?;
        Ok(())
    }

    pub async fn restore(&self) -> anyhow::Result<()> {
        let saved = Self::load_credentials();
        let session = saved.session.clone();
        *self.credentials.lock().await = saved;
        if let Some(session) = session {
            if let Err(e) = self.resume_session(&session).await {
                logger::log("warn", &format!("Saved session could not be restored: {}", e), None);
            }
        }
        Ok(())
    }

    fn new_client() -> anyhow::Result<mega::Client> {
        mega::Client::builder()
            .build(reqwest::Client::new())
            .map_err(|e| anyhow!(e.to_string()))
    }

    /// Signs in with email and password. `mfa` is the current 6-digit two-factor code (or a
    /// recovery code) for accounts that have 2FA enabled; when it is missing or rejected the
    /// error is a `MfaRequired` marker so the UI can ask for the code.
    pub async fn login(&self, email: &str, password: &str, mfa: Option<&str>) -> anyhow::Result<()> {
        let mut client = Self::new_client()?;
        let mfa = mfa.map(str::trim).filter(|c| !c.is_empty());
        if let Err(e) = client.login(email, password, mfa).await {
            if matches!(e, mega::Error::MegaError { code: mega::ErrorCode::EMFAREQUIRED, .. }) {
                logger::log(
                    "info",
                    if mfa.is_some() {
                        "MEGA rejected the two-factor code"
                    } else {
                        "MEGA asked for a two-factor code"
                    },
                    Some(email),
                );
                return Err(anyhow::Error::new(MfaRequired));
            }
            let friendly = Self::friendly_login_error(&e);
            logger::log("error", &format!("MEGA login failed: {} ({})", friendly, e), Some(email));
            if matches!(e, mega::Error::MaxRetriesReached) {
                // mega-rs hides why every attempt failed; ask MEGA directly and log the answer.
                let probe = Self::probe_mega_api(email).await;
                logger::log("error", &format!("MEGA API probe: {}", probe), None);
                return Err(anyhow!("{} Details: {}", friendly, probe));
            }
            return Err(anyhow!(friendly));
        }
        let session = match client.serialize_session().await {
            Ok(s) => s,
            Err(e) => {
                logger::log("error", &format!("MEGA login succeeded but the session could not be serialized: {}", e), Some(email));
                return Err(anyhow!("Signed in, but the session could not be read: {}", e));
            }
        };
        {
            let mut credentials = self.credentials.lock().await;
            credentials.email = Some(email.to_string());
            credentials.password = Some(password.to_string());
            credentials.session = Some(session);
            // Failing to persist credentials (e.g. DPAPI trouble) must not undo a successful login.
            if let Err(e) = Self::save_credentials(&credentials) {
                logger::log("warn", &format!("Signed in, but could not save credentials for next launch: {}", e), None);
            }
        }
        *self.expired.lock().await = false;
        *self.account.lock().await = None;
        *self.inner.lock().await = Some(client);
        logger::log("info", "Signed in to MEGA", Some(email));
        Ok(())
    }

    /// Sends the plain (password-free) prelogin request straight to MEGA and describes the outcome.
    /// mega-rs retries silently and only reports "maximum retries", which hides whether the cause is
    /// the network, TLS, an HTTP status, or a MEGA error code.
    async fn probe_mega_api(email: &str) -> String {
        let body = serde_json::json!([{ "a": "us0", "user": email.to_lowercase() }]);
        let client = match reqwest::Client::builder().timeout(std::time::Duration::from_secs(15)).build() {
            Ok(c) => c,
            Err(e) => return format!("could not build HTTP client: {}", e),
        };
        match client.post("https://g.api.mega.co.nz/cs?id=0").json(&body).send().await {
            Err(e) => format!("request failed before reaching MEGA: {}", e),
            Ok(resp) => {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                let text: String = text.chars().take(300).collect();
                format!("HTTP {} from MEGA, body: {}", status, text)
            }
        }
    }

    /// Turn mega-rs errors into something a person can act on.
    fn friendly_login_error(e: &mega::Error) -> String {
        use mega::ErrorCode;
        match e {
            mega::Error::MegaError { code, .. } => match code {
                ErrorCode::ENOENT => "Incorrect email or password.".to_string(),
                ErrorCode::EARGS => "MEGA rejected the request. Check that the email address is valid.".to_string(),
                ErrorCode::EMFAREQUIRED => "Two-factor verification code required.".to_string(),
                ErrorCode::EBLOCKED => "This MEGA account is blocked.".to_string(),
                ErrorCode::ERATELIMIT | ErrorCode::ETOOMANY | ErrorCode::EAGAIN => {
                    "MEGA is rate limiting sign-ins. Wait a few minutes and try again.".to_string()
                }
                ErrorCode::ETEMPUNAVAIL => "MEGA is temporarily unavailable. Try again shortly.".to_string(),
                other => format!("MEGA refused the sign-in: {}.", other),
            },
            mega::Error::ReqwestError { .. } => {
                format!("Could not reach MEGA. Check your internet connection. ({})", e)
            }
            other => format!("Sign-in failed: {}", other),
        }
    }

    pub async fn login_session(&self, session: &str, email: Option<&str>) -> anyhow::Result<()> {
        let mut client = Self::new_client()?;
        if let Err(e) = client.resume_session(session).await {
            logger::log("error", &format!("Session sign-in failed: {}", e), None);
            return Err(anyhow!("That session token was not accepted: {}", e));
        }
        {
            let mut credentials = self.credentials.lock().await;
            // A session sign-in does not prove the password of the previously signed-in account,
            // so never keep an old password around for automatic re-authentication.
            credentials.password = None;
            credentials.email = email.map(str::to_string);
            credentials.session = Some(session.to_string());
            if let Err(e) = Self::save_credentials(&credentials) {
                logger::log("warn", &format!("Signed in, but could not save the session for next launch: {}", e), None);
            }
        }
        *self.expired.lock().await = false;
        *self.account.lock().await = None;
        *self.inner.lock().await = Some(client);
        logger::log("info", "Signed in to MEGA with a session", None);
        Ok(())
    }

    pub async fn resume_session(&self, session: &str) -> anyhow::Result<()> {
        let mut client = Self::new_client()?;
        match client.resume_session(session).await {
            Ok(()) => {
                *self.expired.lock().await = false;
                *self.inner.lock().await = Some(client);
                Ok(())
            }
            Err(e) => {
                *self.expired.lock().await = true;
                Err(anyhow!(e.to_string()))
            }
        }
    }

    pub async fn reauthenticate(&self) -> anyhow::Result<bool> {
        let _guard = self.reauth.lock().await;
        // Another task may have re-authenticated while this one waited for the lock.
        if self.is_signed_in().await {
            *self.expired.lock().await = false;
            return Ok(true);
        }
        let credentials = self.credentials.lock().await.clone();
        let Some(password) = credentials.password.clone() else {
            return Ok(false);
        };
        let email = credentials.email.clone().context("Missing saved email")?;
        match self.login(&email, &password, None).await {
            Ok(()) => Ok(true),
            // Accounts with 2FA cannot re-authenticate silently: the user must type the code.
            Err(e) if is_mfa_required(&e) => {
                logger::log("info", "Session expired; two-factor sign-in required", Some(&email));
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    pub async fn logout(&self) {
        {
            let mut guard = self.inner.lock().await;
            if let Some(client) = guard.as_mut() {
                let _ = client.logout().await;
            }
            *guard = None;
        }
        *self.credentials.lock().await = SavedCredentials::default();
        *self.expired.lock().await = false;
        *self.account.lock().await = None;
        *self.sent.lock().unwrap_or_else(|e| e.into_inner()) = 0;
        let _ = std::fs::remove_file(Self::credentials_path());
        logger::log("info", "Signed out of MEGA", None);
    }

    pub async fn is_signed_in(&self) -> bool {
        self.inner.lock().await.is_some()
    }

    pub async fn status(&self) -> MegaStatus {
        let credentials = self.credentials.lock().await.clone();
        let signed_in = self.is_signed_in().await;
        let mut snapshot = self.account.lock().await.clone().map(|(at, snap)| (at, snap));
        let mut out = MegaStatus {
            signed_in,
            session_expired: *self.expired.lock().await,
            email: snapshot.as_ref().and_then(|(_, s)| s.email.clone()),
            saved_email: credentials.email.clone(),
            storage_total: snapshot.as_ref().map(|(_, s)| s.storage_total).unwrap_or(0),
            storage_used: snapshot.as_ref().map(|(_, s)| s.storage_used).unwrap_or(0),
            storage_sent: *self.sent.lock().unwrap_or_else(|e| e.into_inner()),
        };
        if !signed_in {
            return out;
        }
        let fresh = snapshot
            .as_ref()
            .map(|(at, _)| at.elapsed() < ACCOUNT_TTL)
            .unwrap_or(false);
        if fresh {
            return out;
        }
        // Never wait for an upload to release the client just to refresh the account card: serve
        // the cached values and try again on the next status call.
        let Ok(guard) = self.inner.try_lock() else {
            return out;
        };
        let Some(client) = guard.as_ref() else {
            return out;
        };
        let mut snap = snapshot.take().map(|(_, s)| s).unwrap_or_default();
        let mut changed = false;
        match client.get_current_user_info().await {
            Ok(info) => {
                snap.email = Some(info.email);
                changed = true;
            }
            Err(e) => {
                logger::log("warn", &format!("MEGA account lookup failed: {}", e), None);
                if is_session_mega_error(&e, false) {
                    *self.expired.lock().await = true;
                    out.session_expired = true;
                }
            }
        }
        if snap.storage_total == 0 || changed {
            match client.get_storage_quotas().await {
                Ok(quotas) => {
                    snap.storage_total = quotas.memory_total;
                    snap.storage_used = quotas.memory_used;
                    changed = true;
                }
                Err(e) => logger::log("warn", &format!("MEGA quota lookup failed: {}", e), None),
            }
        }
        if changed {
            *self.account.lock().await = Some((Instant::now(), snap.clone()));
        }
        out.email = snap.email.clone();
        out.storage_total = snap.storage_total;
        out.storage_used = snap.storage_used;
        out
    }

    pub async fn mark_expired(&self) {
        *self.expired.lock().await = true;
        *self.inner.lock().await = None;
        *self.account.lock().await = None;
    }

    pub async fn clear_expired(&self) {
        *self.expired.lock().await = false;
    }

    fn normalize_path(path: &str) -> String {
        let unified = path.trim().replace('\\', "/");
        let parts: Vec<&str> = unified
            .trim_matches('/')
            .split('/')
            .filter(|p| !p.is_empty())
            .collect();
        if parts.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", parts.join("/"))
        }
    }

    /// Resolves a path such as `/Backups/Docs` starting from the Cloud Drive root.
    ///
    /// mega-rs's own `Nodes::get_node_by_path` treats the *first* segment as the name of a root node
    /// (the Cloud Drive root is literally named "Root"), so a plain `/Backups/Docs` never matches and
    /// even `/` resolves to nothing. That made every lookup fail with "parent folder is missing"
    /// before a folder could be created.
    fn node_at<'a>(nodes: &'a mega::Nodes, path: &str) -> Option<&'a mega::Node> {
        let mut node = nodes.cloud_drive()?;
        for segment in path.split('/').filter(|s| !s.is_empty()) {
            node = node.children().iter().find_map(|handle| {
                let child = nodes.get_node_by_handle(handle)?;
                (child.name() == segment).then_some(child)
            })?;
        }
        Some(node)
    }

    async fn find_handle(client: &mega::Client, path: &str) -> anyhow::Result<Option<String>> {
        let nodes = client.fetch_own_nodes().await.map_err(map_mega_error)?;
        let path = Self::normalize_path(path);
        Ok(Self::node_at(&nodes, &path).map(|n| n.handle().to_string()))
    }

    /// Resolves `path`, creating any missing folders. The whole tree is fetched once; only when a
    /// folder has to be created does the tree get re-read (the next call then sees it) — instead
    /// of fetching the full node list once per path segment.
    async fn ensure_dir(client: &mega::Client, path: &str) -> anyhow::Result<String> {
        let path = Self::normalize_path(path);
        if path == "/" {
            let nodes = client.fetch_own_nodes().await.map_err(map_mega_error)?;
            return nodes
                .cloud_drive()
                .map(|n| n.handle().to_string())
                .context("MEGA cloud drive root is missing");
        }
        let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let max_attempts = segments.len() + 3;
        for _ in 0..max_attempts {
            let nodes = client.fetch_own_nodes().await.map_err(map_mega_error)?;
            let mut current = String::new();
            let mut handle = String::new();
            let mut missing_from = None;
            for (i, segment) in segments.iter().enumerate() {
                let next = if current.is_empty() {
                    format!("/{}", segment)
                } else {
                    format!("{}/{}", current, segment)
                };
                match Self::node_at(&nodes, &next) {
                    Some(node) => {
                        if !node.kind().is_folder() {
                            return Err(anyhow!("MEGA path is not a folder: {}", next));
                        }
                        handle = node.handle().to_string();
                        current = next;
                    }
                    None => {
                        missing_from = Some(i);
                        break;
                    }
                }
            }
            if let Some(i) = missing_from {
                let parent_path = if current.is_empty() { "/".to_string() } else { current.clone() };
                let parent = Self::node_at(&nodes, &parent_path)
                    .with_context(|| format!("MEGA parent folder is missing: {}", parent_path))?;
                client
                    .create_folder(parent, segments[i])
                    .await
                    .map_err(map_mega_error)?;
                continue;
            }
            return Ok(handle);
        }
        Err(anyhow!("Could not verify MEGA folder path after creating it: {}", path))
    }

    pub async fn ensure_root(&self, path: &str) -> anyhow::Result<()> {
        let guard = self.inner.lock().await;
        let client = guard
            .as_ref()
            .context("Sign in to MEGA before backing up files")?;
        Self::ensure_dir(client, path).await?;
        Ok(())
    }

    /// Uploads `local_path` as `name` inside `remote_dir`. `on_progress` (optional) is called with
    /// the number of bytes read since the previous call, so several uploads can report their own
    /// progress independently.
    pub async fn upload_file(
        &self,
        remote_dir: &str,
        name: &str,
        local_path: &Path,
        modified: DateTime<Utc>,
        on_progress: Option<Arc<dyn Fn(u64) -> bool + Send + Sync>>,
    ) -> anyhow::Result<u64> {
        let guard = self.inner.lock().await;
        let client = guard
            .as_ref()
            .context("Sign in to MEGA before backing up files")?;
        let parent_handle = Self::ensure_dir(client, remote_dir).await?;
        // Long paths and files another program briefly holds open are handled by the helper.
        let file = crate::util::open_for_read_async(local_path).await?;
        let size = file.metadata().await?.len();
        let nodes = client.fetch_own_nodes().await.map_err(map_mega_error)?;
        let parent = nodes
            .get_node_by_handle(&parent_handle)
            .context("MEGA destination folder is missing")?;
        let sent = self.sent.clone();
        let reader = ProgressReader {
            inner: file.compat(),
            limiter: Some(self.upload_limiter.clone()),
            delay: None,
            on_progress: Box::new(move |delta| {
                {
                    let mut total = sent.lock().unwrap_or_else(|e| e.into_inner());
                    *total = total.saturating_add(delta);
                }
                // Returning `false` aborts the upload (the user cancelled this transfer).
                match &on_progress {
                    Some(callback) => callback(delta),
                    None => true,
                }
            }),
        };
        client
            .upload_node(parent, name, size, reader, LastModified::Set(modified))
            .await
            .map_err(map_mega_error)?;
        Ok(size)
    }

    async fn find_child_handle(client: &mega::Client, dir: &str, name: &str) -> anyhow::Result<Option<String>> {
        let dir_handle = Self::find_handle(client, dir).await?;
        let Some(dir_handle) = dir_handle else {
            return Ok(None);
        };
        let nodes = client.fetch_own_nodes().await.map_err(map_mega_error)?;
        let Some(parent) = nodes.get_node_by_handle(&dir_handle) else {
            return Ok(None);
        };
        Ok(parent
            .children()
            .iter()
            .filter_map(|h| nodes.get_node_by_handle(h))
            .find(|n| n.name() == name)
            .map(|n| n.handle().to_string()))
    }

    /// Downloads the node at `remote_path` to `local_path` through a temporary file in the same
    /// folder, so an interrupted download never leaves a truncated file under the final name.
    /// When `expected_sha256` is given the downloaded content is verified against it.
    pub async fn download_file(
        &self,
        remote_path: &str,
        local_path: &Path,
        expected_sha256: Option<&str>,
    ) -> anyhow::Result<u64> {
        let expected = expected_sha256.filter(|h| !h.is_empty());
        let guard = self.inner.lock().await;
        let client = guard
            .as_ref()
            .context("Sign in to MEGA before restoring files")?;
        let handle = Self::find_handle(client, remote_path)
            .await?
            .with_context(|| format!("Version is no longer available on MEGA: {}", remote_path))?;
        let nodes = client.fetch_own_nodes().await.map_err(map_mega_error)?;
        let node = nodes
            .get_node_by_handle(&handle)
            .context("MEGA version node is missing")?;
        if let Some(parent) = local_path.parent() {
            tokio::fs::create_dir_all(crate::util::long_path(parent)).await?;
        }
        let file_name = local_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "download".to_string());
        let tmp = local_path.with_file_name(format!(
            "{}.{}.{}.msu-part",
            file_name,
            std::process::id(),
            TMP_COUNTER.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        let tmp_lp = crate::util::long_path(&tmp);
        let dst_lp = crate::util::long_path(local_path);
        let result: anyhow::Result<u64> = async {
            let file = tokio::fs::File::create(&tmp_lp).await?;
            let mut writer = ThrottledWriter {
                inner: file.compat_write(),
                limiter: self.download_limiter.clone(),
                delay: None,
            };
            client
                .download_node(node, &mut writer)
                .await
                .map_err(map_mega_error)?;
            writer.flush().await?;
            drop(writer);
            if let Some(expected) = expected {
                let tmp_for_hash = tmp.clone();
                let actual = tokio::task::spawn_blocking(move || crate::util::sha256_file(&tmp_for_hash))
                    .await
                    .context("Checksum task failed")??;
                if !actual.eq_ignore_ascii_case(expected) {
                    return Err(anyhow!(
                        "The downloaded file failed its integrity check (expected {}, got {}). Nothing was changed on disk; try again.",
                        crate::util::short_hash(expected, 12),
                        crate::util::short_hash(&actual, 12)
                    ));
                }
            }
            let size = tokio::fs::metadata(&tmp_lp).await?.len();
            // Windows refuses to rename over an existing file; keep a backup so the original
            // file is restored if replacing it fails.
            if tokio::fs::rename(&tmp_lp, &dst_lp).await.is_err() {
                let bak = PathBuf::from(format!("{}.megasync-bak", dst_lp.to_string_lossy()));
                let had_dst = dst_lp.exists();
                if had_dst {
                    let _ = tokio::fs::remove_file(&bak).await;
                    tokio::fs::rename(&dst_lp, &bak).await?;
                }
                if let Err(e) = tokio::fs::rename(&tmp_lp, &dst_lp).await {
                    if had_dst {
                        let _ = tokio::fs::rename(&bak, &dst_lp).await;
                    }
                    return Err(e.into());
                }
                if had_dst {
                    let _ = tokio::fs::remove_file(&bak).await;
                }
            }
            Ok(size)
        }
        .await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(&tmp_lp).await;
        }
        result
    }

    /// Deletes the file or folder at `remote_path`. Returns `Ok(false)` when it is already gone
    /// from MEGA (so callers can clean up their bookkeeping), `Ok(true)` when it was deleted now.
    pub async fn delete_file(&self, remote_path: &str) -> anyhow::Result<bool> {
        let guard = self.inner.lock().await;
        let client = guard.as_ref().context("Sign in to MEGA")?;
        let Some(handle) = Self::find_handle(client, remote_path).await? else {
            return Ok(false);
        };
        let nodes = client.fetch_own_nodes().await.map_err(map_mega_error)?;
        let Some(node) = nodes.get_node_by_handle(&handle) else {
            return Ok(false);
        };
        match client.delete_node(node).await {
            Ok(()) => Ok(true),
            Err(mega::Error::MegaError { code: mega::ErrorCode::ENOENT, .. }) => Ok(false),
            Err(e) => Err(map_mega_error(e)),
        }
    }

    pub async fn rename_folder(&self, old_path: &str, new_path: &str) -> anyhow::Result<bool> {
        let guard = self.inner.lock().await;
        let client = guard.as_ref().context("Sign in to MEGA")?;
        let handle = match Self::find_handle(client, old_path).await? {
            Some(handle) => handle,
            None => return Ok(false),
        };
        if Self::find_handle(client, new_path).await?.is_some() {
            return Ok(false);
        }
        let nodes = client.fetch_own_nodes().await.map_err(map_mega_error)?;
        let node = nodes
            .get_node_by_handle(&handle)
            .context("MEGA node is missing")?;
        let old_norm = Self::normalize_path(old_path);
        let new_norm = Self::normalize_path(new_path);
        let (old_parent, _) = old_norm.rsplit_once('/').unwrap_or(("", ""));
        let (new_parent, name) = new_norm.rsplit_once('/').unwrap_or(("", ""));
        if name.is_empty() || old_parent != new_parent {
            return Err(anyhow!("MEGA folder rename requires the same parent folder and a non-empty name."));
        }
        client
            .rename_node(node, name)
            .await
            .map_err(map_mega_error)?;
        Ok(true)
    }

    pub async fn list_children(&self, remote_path: &str) -> anyhow::Result<Vec<(String, bool, u64)>> {
        let guard = self.inner.lock().await;
        let client = guard.as_ref().context("Sign in to MEGA")?;
        let handle = Self::find_handle(client, remote_path)
            .await?
            .context("MEGA folder is missing")?;
        let nodes = client.fetch_own_nodes().await.map_err(map_mega_error)?;
        let node = nodes
            .get_node_by_handle(&handle)
            .context("MEGA folder node is missing")?;
        let mut out = Vec::new();
        for child_handle in node.children() {
            if let Some(child) = nodes.get_node_by_handle(child_handle) {
                out.push((
                    child.name().to_string(),
                    child.kind().is_folder(),
                    child.size(),
                ));
            }
        }
        Ok(out)
    }
}

/// A pending speed-limit pause. Boxed because `tokio::time::Sleep` is not `Unpin`.
type Delay = std::pin::Pin<Box<tokio::time::Sleep>>;

/// Polls the pending speed-limit pause, if any. Returns `Pending` while the pause is still active.
fn poll_delay(delay: &mut Option<Delay>, cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
    if let Some(sleep) = delay.as_mut() {
        match std::future::Future::poll(sleep.as_mut(), cx) {
            std::task::Poll::Ready(()) => *delay = None,
            std::task::Poll::Pending => return std::task::Poll::Pending,
        }
    }
    std::task::Poll::Ready(())
}

/// Starts a pause of `wait` and registers `cx`'s waker so the task wakes when it ends.
fn schedule_delay(slot: &mut Option<Delay>, wait: Duration, cx: &mut std::task::Context<'_>) {
    if wait.is_zero() {
        return;
    }
    let mut sleep: Delay = Box::pin(tokio::time::sleep(wait));
    if std::future::Future::poll(sleep.as_mut(), cx).is_pending() {
        *slot = Some(sleep);
    }
}

struct ProgressReader<R> {
    inner: R,
    /// Optional speed limiter polled after every chunk.
    limiter: Option<Arc<RateLimiter>>,
    delay: Option<Delay>,
    /// Called with the number of bytes read by each successful poll (a delta, not a running total).
    /// Returning `false` stops the transfer with an `Interrupted` I/O error.
    on_progress: Box<dyn Fn(u64) -> bool + Send + Sync>,
}

impl<R: futures::io::AsyncRead + Unpin> futures::io::AsyncRead for ProgressReader<R> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut [u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let this = &mut *self;
        // Throttle: while the speed-limit pause is running, do not read the next chunk yet.
        if poll_delay(&mut this.delay, cx).is_pending() {
            return std::task::Poll::Pending;
        }
        let pinned = std::pin::Pin::new(&mut this.inner);
        match pinned.poll_read(cx, buf) {
            std::task::Poll::Ready(Ok(n)) => {
                if n > 0 {
                    if !(this.on_progress)(n as u64) {
                        return std::task::Poll::Ready(Err(std::io::Error::new(
                            std::io::ErrorKind::Interrupted,
                            "transfer cancelled",
                        )));
                    }
                    if let Some(limiter) = &this.limiter {
                        let wait = limiter.reserve(n as u64);
                        schedule_delay(&mut this.delay, wait, cx);
                    }
                }
                std::task::Poll::Ready(Ok(n))
            }
            other => other,
        }
    }
}

/// Wrapper around the download writer that pauses between chunks to honour the download speed
/// limit.
struct ThrottledWriter<W> {
    inner: W,
    limiter: Arc<RateLimiter>,
    delay: Option<Delay>,
}

impl<W: futures::io::AsyncWrite + Unpin> futures::io::AsyncWrite for ThrottledWriter<W> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let this = &mut *self;
        if poll_delay(&mut this.delay, cx).is_pending() {
            return std::task::Poll::Pending;
        }
        let res = std::pin::Pin::new(&mut this.inner).poll_write(cx, buf);
        if let std::task::Poll::Ready(Ok(n)) = &res {
            let wait = this.limiter.reserve(*n as u64);
            schedule_delay(&mut this.delay, wait, cx);
        }
        res
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = &mut *self;
        if poll_delay(&mut this.delay, cx).is_pending() {
            return std::task::Poll::Pending;
        }
        std::pin::Pin::new(&mut this.inner).poll_flush(cx)
    }

    fn poll_close(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = &mut *self;
        if poll_delay(&mut this.delay, cx).is_pending() {
            return std::task::Poll::Pending;
        }
        std::pin::Pin::new(&mut this.inner).poll_close(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn normalize_path_handles_separators() {
        assert_eq!(MegaClient::normalize_path(" \\a\\b/ "), "/a/b");
        assert_eq!(MegaClient::normalize_path("//"), "/");
    }

    #[test]
    fn progress_reader_reports_deltas() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let seen = Arc::new(AtomicU64::new(0));
        let calls = Arc::new(AtomicU64::new(0));
        let (s, c) = (seen.clone(), calls.clone());
        let mut reader = ProgressReader {
            inner: futures::io::Cursor::new(vec![7u8; 10_000]),
            limiter: None,
            delay: None,
            on_progress: Box::new(move |d| {
                s.fetch_add(d, Ordering::SeqCst);
                c.fetch_add(1, Ordering::SeqCst);
                true
            }),
        };
        let mut out = Vec::new();
        futures::executor::block_on(reader.read_to_end(&mut out)).unwrap();
        assert_eq!(out.len(), 10_000);
        assert_eq!(seen.load(Ordering::SeqCst), 10_000); // sum of deltas == file size
    }

    #[test]
    fn progress_reader_stops_when_callback_returns_false() {
        let mut reader = ProgressReader {
            inner: futures::io::Cursor::new(vec![1u8; 64]),
            limiter: None,
            delay: None,
            on_progress: Box::new(|_| false),
        };
        let mut out = Vec::new();
        let err = futures::executor::block_on(reader.read_to_end(&mut out)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
        assert!(out.is_empty());
    }

    #[test]
    fn rate_limiter_is_unlimited_by_default_and_paces_bytes() {
        let limiter = RateLimiter::new();
        assert_eq!(limiter.limit_kbps(), 0);
        assert_eq!(limiter.reserve(1_000_000), Duration::ZERO);

        limiter.set_kbps(100); // 100 KB/s = 102_400 bytes/s
        assert_eq!(limiter.limit_kbps(), 100);
        let t0 = Instant::now();
        // First chunk: the schedule starts "now", so it waits one chunk's worth.
        let first = limiter.reserve_at(102_400, t0);
        assert!((first.as_millis() as i64 - 1000).abs() <= 2, "{:?}", first);
        // A second chunk reserved immediately is queued behind the first: 1 s + 1 s.
        let second = limiter.reserve_at(102_400, t0);
        assert!((second.as_millis() as i64 - 2000).abs() <= 2, "{:?}", second);
        // After the connection sat idle longer than the schedule, it starts fresh.
        let later = limiter.reserve_at(102_400, t0 + Duration::from_secs(30));
        assert!((later.as_millis() as i64 - 1000).abs() <= 2, "{:?}", later);
        // Zero removes the limit again.
        limiter.set_kbps(0);
        assert_eq!(limiter.reserve_at(1_000_000, t0), Duration::ZERO);
    }

    #[tokio::test]
    async fn throttled_reader_and_writer_slow_transfers_down() {
        // 64 KB/s: reading 32 KB must take roughly half a second.
        let limiter = Arc::new(RateLimiter::new());
        limiter.set_kbps(64);
        let mut reader = ProgressReader {
            inner: futures::io::Cursor::new(vec![0u8; 32 * 1024]),
            limiter: Some(limiter.clone()),
            delay: None,
            on_progress: Box::new(|_| true),
        };
        let start = Instant::now();
        let mut out = Vec::new();
        reader.read_to_end(&mut out).await.unwrap();
        let read_elapsed = start.elapsed();
        assert_eq!(out.len(), 32 * 1024);
        assert!(read_elapsed >= Duration::from_millis(400), "read took {:?}", read_elapsed);

        // Same for a throttled download writer.
        let mut writer = ThrottledWriter {
            inner: Vec::new(),
            limiter,
            delay: None,
        };
        let start = Instant::now();
        for _ in 0..8 {
            writer.write_all(&[1u8; 4096]).await.unwrap();
        }
        writer.flush().await.unwrap();
        let write_elapsed = start.elapsed();
        assert_eq!(writer.inner.len(), 32 * 1024);
        assert!(write_elapsed >= Duration::from_millis(400), "write took {:?}", write_elapsed);
    }
}

#[cfg(test)]
mod error_tests {
    use super::*;

    #[test]
    fn session_errors_are_typed_not_text_matched() {
        let expired = map_mega_error(mega::Error::MegaError { code: mega::ErrorCode::ESID });
        assert!(is_session_error(&expired));
        let missing = map_mega_error(mega::Error::MegaError { code: mega::ErrorCode::ENOENT });
        assert!(!is_session_error(&missing));
        // A path that merely contains "-15" or "session" must not be treated as an expired session.
        let text = anyhow!("size-1500-session-file.txt failed");
        assert!(!is_session_error(&text));
    }
}
