use std::collections::HashMap;
use std::future::Future;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::task::Context as TaskContext;
use tokio::sync::Mutex;

use crate::mega_api::{self, Api, ErrorCode, Session};
use crate::mega_crypto::{self, b64u_dec, b64u_enc, rsa::RsaPrivateKey};
use crate::mega_node::{self, Node, Nodes};
use crate::{logger, security, settings};

#[derive(Debug)]
pub struct SessionExpired;
impl std::fmt::Display for SessionExpired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "MEGA session expired. Sign in again.") }
}
impl std::error::Error for SessionExpired {}

#[derive(Debug)]
pub struct MfaRequired;
impl std::fmt::Display for MfaRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "Two-factor verification code required.") }
}
impl std::error::Error for MfaRequired {}

pub fn is_mfa_required(e: &anyhow::Error) -> bool { e.chain().any(|c| c.is::<MfaRequired>()) }
pub fn is_session_error(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.is::<SessionExpired>() || c.downcast_ref::<mega_api::ApiError>().map(|a| matches!(a.code, ErrorCode::BadSession | ErrorCode::Access)).unwrap_or(false))
}

fn map_api_error(e: anyhow::Error, allow_enoent: bool) -> anyhow::Error {
    if let Some(code) = mega_api::err_code(&e) {
        match code {
            ErrorCode::BadSession => return anyhow::Error::new(SessionExpired),
            ErrorCode::MfaRequired => return anyhow::Error::new(MfaRequired),
            ErrorCode::NotFound if allow_enoent => return e,
            ErrorCode::OverQuota | ErrorCode::GoingOverquota | ErrorCode::Paywall =>
                return anyhow!("MEGA storage quota exceeded. Free up space or upgrade your account."),
            ErrorCode::TooManyConnections | ErrorCode::TooMany | ErrorCode::RateLimit =>
                return anyhow!("MEGA is limiting transfers right now. Try again in a moment."),
            ErrorCode::Expired => return anyhow!("MEGA transfer link expired. Try again."),
            _ => {}
        }
    }
    e
}

#[derive(Clone, Default)]
struct AccountSnapshot { email: Option<String>, storage_total: u64, storage_used: u64 }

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

pub struct RateLimiter {
    bytes_per_sec: AtomicU64,
    next_slot: std::sync::Mutex<Instant>,
}
impl RateLimiter {
    pub fn new() -> Self { Self { bytes_per_sec: AtomicU64::new(0), next_slot: std::sync::Mutex::new(Instant::now()) } }
    pub fn set_kbps(&self, kbps: u32) { self.bytes_per_sec.store(kbps as u64 * 1024, AtomicOrdering::SeqCst); }
    #[allow(dead_code)]
    pub fn limit_kbps(&self) -> u32 { (self.bytes_per_sec.load(AtomicOrdering::SeqCst) / 1024) as u32 }
    pub fn reserve(&self, bytes: u64) -> Duration { self.reserve_at(bytes, Instant::now()) }
    fn reserve_at(&self, bytes: u64, now: Instant) -> Duration {
        let bps = self.bytes_per_sec.load(AtomicOrdering::SeqCst);
        if bps == 0 || bytes == 0 { return Duration::ZERO; }
        let cost = Duration::from_secs_f64(bytes as f64 / bps as f64);
        let mut next = self.next_slot.lock().unwrap_or_else(|e| e.into_inner());
        let start = if *next > now { *next } else { now };
        let slot_end = start + cost;
        *next = slot_end;
        slot_end.saturating_duration_since(now)
    }
}

pub struct MegaClient {
    api: Arc<Api>,
    credentials: Mutex<SavedCredentials>,
    expired: Mutex<bool>,
    sent: Arc<std::sync::Mutex<u64>>,
    upload_limiter: Arc<RateLimiter>,
    download_limiter: Arc<RateLimiter>,
    reauth: Mutex<()>,
    account: Mutex<Option<(Instant, AccountSnapshot)>>,
    account_refresh: Mutex<()>,
    nodes_cache: Mutex<Option<(Instant, Nodes)>>,
}

const ACCOUNT_TTL: Duration = Duration::from_secs(30);
const NODES_TTL: Duration = Duration::from_secs(20);
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

impl MegaClient {
    pub fn new() -> Self {
        let api = Api::new(Duration::from_secs(30), 4).expect("http client");
        Self {
            api: Arc::new(api),
            credentials: Mutex::new(SavedCredentials::default()),
            expired: Mutex::new(false),
            sent: Arc::new(std::sync::Mutex::new(0)),
            upload_limiter: Arc::new(RateLimiter::new()),
            download_limiter: Arc::new(RateLimiter::new()),
            reauth: Mutex::new(()),
            account: Mutex::new(None),
            account_refresh: Mutex::new(()),
            nodes_cache: Mutex::new(None),
        }
    }

    pub fn set_upload_limit_kbps(&self, kbps: u32) { self.upload_limiter.set_kbps(kbps); }
    pub fn set_download_limit_kbps(&self, kbps: u32) { self.download_limiter.set_kbps(kbps); }

    fn credentials_path() -> PathBuf { settings::app_data_dir().join("credentials.json") }

    fn load_credentials() -> SavedCredentials {
        let Ok(text) = std::fs::read_to_string(Self::credentials_path()) else { return SavedCredentials::default(); };
        let Ok(raw) = serde_json::from_str::<SavedCredentials>(&text) else { return SavedCredentials::default(); };
        SavedCredentials {
            email: raw.email,
            password: raw.password.and_then(|v| security::unprotect_string(&v).ok()),
            session: raw.session.and_then(|v| security::unprotect_string(&v).ok()),
        }
    }

    fn save_credentials(credentials: &SavedCredentials) -> anyhow::Result<()> {
        let path = Self::credentials_path();
        if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
        let protected = SavedCredentials {
            email: credentials.email.clone(),
            password: credentials.password.as_ref().map(|v| security::protect_string(v)).transpose().map_err(|e| anyhow!(e))?,
            session: credentials.session.as_ref().map(|v| security::protect_string(v)).transpose().map_err(|e| anyhow!(e))?,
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

    pub async fn login(&self, email: &str, password: &str, mfa: Option<&str>) -> anyhow::Result<()> {
        let email_lc = email.trim().to_lowercase();
        let password = password.to_string();
        let mfa = mfa.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());

        let pre = self.api.command_noauth(serde_json::json!({"a":"us0","user": email_lc})).await
            .map_err(|e| map_api_error(e, false))
            .map_err(|e| self.friendly_login_error(e, &email_lc))?;
        let pre = mega_api::parse_prelogin(&pre).map_err(|e| self.friendly_login_error(e, &email_lc))?;

        let (key, uh) = if pre.v == 2 {
            let salt = b64u_dec(pre.s.as_deref().unwrap_or("")).map_err(|_| anyhow!("MEGA login failed: missing salt"))?;
            mega_crypto::derive_v2(password.as_bytes(), &salt)
        } else {
            let k = mega_crypto::prepare_key_v1(password.as_bytes());
            let uh = mega_crypto::stringhash(&email_lc, &k);
            (k, uh)
        };

        let sek: [u8; 16] = mega_crypto::random_bytes();
        let mut cmd = serde_json::json!({"a":"us", "user": email_lc, "uh": uh, "sek": b64u_enc(&sek)});
        if let Some(mfa) = &mfa { cmd["mfa"] = serde_json::json!(mfa); }
        let resp = self.api.command_noauth(cmd).await.map_err(|e| {
            let e = map_api_error(e, false);
            if is_mfa_required(&e) {
                if mfa.is_some() { logger::log("info", "MEGA rejected the two-factor code", Some(&email_lc)); }
                else { logger::log("info", "MEGA asked for a two-factor code", Some(&email_lc)); }
                return anyhow::Error::new(MfaRequired);
            }
            self.friendly_login_error(e, &email_lc)
        })?;
        let login = mega_api::parse_login(&resp).map_err(|e| self.friendly_login_error(e, &email_lc))?;

        let (sid, master_key) = self.finish_login(&login, &key).await.map_err(|e| self.friendly_login_error(e, &email_lc))?;
        let sek = login.sek.as_deref().and_then(|s| b64u_dec(s).ok()).and_then(|b| b.try_into().ok()).unwrap_or(sek);
        let session = Session { sid, master_key, user_handle: login.u.clone().unwrap_or_default(), sek: Some(sek) };
        self.api.set_session(Some(session.clone())).await;

        {
            let mut credentials = self.credentials.lock().await;
            credentials.email = Some(email_lc.clone());
            credentials.password = Some(password);
            credentials.session = Some(session.serialize());
            if let Err(e) = Self::save_credentials(&credentials) { logger::log("warn", &format!("Signed in, but could not save credentials: {}", e), None); }
        }
        *self.expired.lock().await = false;
        *self.account.lock().await = None;
        *self.nodes_cache.lock().await = None;
        logger::log("info", "Signed in to MEGA", Some(&email_lc));
        Ok(())
    }

    async fn finish_login(&self, login: &mega_api::LoginResp, password_key: &[u8; 16]) -> anyhow::Result<(String, [u8; 16])> {
        let mut master = b64u_dec(login.k.as_deref().ok_or_else(|| anyhow!("MEGA login response missing key"))?)?;
        if master.len() < 16 { return Err(anyhow!("MEGA login response key invalid")); }
        mega_crypto::aes128_ecb_decrypt_in_place(password_key, &mut master);
        let master_key: [u8;16] = master[..16].try_into().unwrap();

        if let Some(csid) = &login.csid {
            let mut privk = b64u_dec(login.privk.as_deref().ok_or_else(|| anyhow!("MEGA login response missing private key"))?)?;
            mega_crypto::aes128_ecb_decrypt_in_place(&master_key, &mut privk);
            let rsa = RsaPrivateKey::from_mpi_bytes(&privk)?;
            let csid_bytes = b64u_dec(csid)?;
            let (m, _) = mega_crypto::mpi_decode(&csid_bytes)?;
            let sid_bytes = rsa.decrypt(m)?;
            if sid_bytes.len() < 43 {
                return Err(anyhow!("MEGA login returned a malformed session id"));
            }
            let sid = b64u_enc(&sid_bytes[..43]);
            return Ok((sid, master_key));
        }
        if let Some(tsid) = &login.tsid {
            return Ok((tsid.clone(), master_key));
        }
        Err(anyhow!("MEGA login response missing session id"))
    }

    fn friendly_login_error(&self, e: anyhow::Error, _email: &str) -> anyhow::Error {
        if is_mfa_required(&e) { return e; }
        if let Some(code) = mega_api::err_code(&e) {
            let msg = match code {
                ErrorCode::NotFound => "Incorrect email or password.".to_string(),
                ErrorCode::BadArgs => "MEGA rejected the request. Check that the email address is valid.".to_string(),
                ErrorCode::MfaRequired => "Two-factor verification code required.".to_string(),
                ErrorCode::Blocked => "This MEGA account is blocked.".to_string(),
                ErrorCode::RateLimit | ErrorCode::TooMany | ErrorCode::TryAgain => "MEGA is rate limiting sign-ins. Wait a few minutes and try again.".to_string(),
                ErrorCode::TempUnavailable => "MEGA is temporarily unavailable. Try again shortly.".to_string(),
                other => format!("MEGA refused the sign-in: {}.", other.as_i64()),
            };
            return anyhow!(msg);
        }
        let msg = e.to_string();
        if msg.contains("timeout") || msg.contains("dns") || msg.contains("connection") {
            return anyhow!("Could not reach MEGA. Check your internet connection. ({})", msg);
        }
        anyhow!("Sign-in failed: {}", msg)
    }

    pub async fn login_session(&self, session: &str, email: Option<&str>) -> anyhow::Result<()> {
        self.resume_session_inner(session).await?;
        {
            let mut credentials = self.credentials.lock().await;
            credentials.password = None;
            if let Some(email) = email { credentials.email = Some(email.to_string()); }
            if let Some(s) = self.api.get_session().await { credentials.session = Some(s.serialize()); }
            if let Err(e) = Self::save_credentials(&credentials) { logger::log("warn", &format!("Signed in, but could not save the session: {}", e), None); }
        }
        *self.expired.lock().await = false;
        *self.account.lock().await = None;
        *self.nodes_cache.lock().await = None;
        logger::log("info", "Signed in to MEGA with a session", None);
        Ok(())
    }

    async fn resume_session_inner(&self, token: &str) -> anyhow::Result<()> {
        let session = if let Some((sid, key_enc)) = Session::deserialize_legacy(token) {
            // Legacy mega-rs v1 session: master key is encrypted with a SEK we exchange with MEGA.
            let sek = mega_crypto::random_bytes::<16>();
            let resp = self.api.command_with_sid(serde_json::json!({"a":"us", "sek": b64u_enc(&sek)}), &sid).await
                .map_err(|e| map_api_error(e, false))?;
            let login = mega_api::parse_login(&resp)?;
            let resp_sek: [u8; 16] = b64u_dec(login.sek.as_deref().ok_or_else(|| anyhow!("MEGA session response missing sek"))?)?
                .try_into().map_err(|_| anyhow!("MEGA session response sek invalid"))?;
            let mut key = key_enc;
            mega_crypto::aes128_ecb_decrypt_in_place(&resp_sek, &mut key);
            Session { sid, master_key: key, user_handle: login.u.unwrap_or_default(), sek: Some(resp_sek) }
        } else {
            Session::deserialize(token).context("That session token was not accepted")?
        };
        self.api.set_session(Some(session.clone())).await;
        match self.api.command(serde_json::json!({"a":"ug"})).await {
            Ok(_) => Ok(()),
            Err(e) => {
                self.api.set_session(None).await;
                Err(map_api_error(e, false))
            }
        }
    }

    pub async fn resume_session(&self, session: &str) -> anyhow::Result<()> {
        match self.resume_session_inner(session).await {
            Ok(()) => { *self.expired.lock().await = false; Ok(()) }
            Err(e) => { *self.expired.lock().await = true; Err(e) }
        }
    }

    pub async fn reauthenticate(&self) -> anyhow::Result<bool> {
        let _guard = self.reauth.lock().await;
        if self.is_signed_in().await { *self.expired.lock().await = false; return Ok(true); }
        let credentials = self.credentials.lock().await.clone();
        let Some(password) = credentials.password.clone() else { return Ok(false); };
        let Some(email) = credentials.email.clone() else { return Ok(false); };
        match self.login(&email, &password, None).await {
            Ok(()) => Ok(true),
            Err(e) if is_mfa_required(&e) => { logger::log("info", "Session expired; two-factor sign-in required", Some(&email)); Ok(false) }
            Err(e) => Err(e),
        }
    }

    pub async fn logout(&self) {
        let _ = self.api.command(serde_json::json!({"a":"sml"})).await;
        self.api.set_session(None).await;
        *self.credentials.lock().await = SavedCredentials::default();
        *self.expired.lock().await = false;
        *self.account.lock().await = None;
        *self.nodes_cache.lock().await = None;
        *self.sent.lock().unwrap_or_else(|e| e.into_inner()) = 0;
        let _ = std::fs::remove_file(Self::credentials_path());
        logger::log("info", "Signed out of MEGA", None);
    }

    pub async fn is_signed_in(&self) -> bool { self.api.get_session().await.is_some() }

    pub async fn cached_status(&self) -> MegaStatus {
        let credentials = self.credentials.lock().await.clone();
        let snapshot = self.account.lock().await.clone();
        MegaStatus {
            signed_in: self.api.get_session().await.is_some(),
            session_expired: *self.expired.lock().await,
            email: snapshot.as_ref().and_then(|(_, s)| s.email.clone()),
            saved_email: credentials.email.clone(),
            storage_total: snapshot.as_ref().map(|(_, s)| s.storage_total).unwrap_or(0),
            storage_used: snapshot.as_ref().map(|(_, s)| s.storage_used).unwrap_or(0),
            storage_sent: *self.sent.lock().unwrap_or_else(|e| e.into_inner()),
        }
    }

    pub async fn status(&self) -> MegaStatus {
        let mut out = self.cached_status().await;
        if !out.signed_in { return out; }
        let snapshot = self.account.lock().await.clone();
        let fresh = snapshot.as_ref().map(|(at, _)| at.elapsed() < ACCOUNT_TTL).unwrap_or(false);
        if fresh { return out; }
        let Ok(_refresh) = self.account_refresh.try_lock() else { return out; };
        let snapshot = self.account.lock().await.clone();
        if snapshot.as_ref().map(|(at, _)| at.elapsed() < ACCOUNT_TTL).unwrap_or(false) { return out; }

        let mut snap = snapshot.map(|(_, s)| s).unwrap_or_default();
        match self.api.command(serde_json::json!({"a":"ug"})).await {
            Ok(v) => { if let Ok(u) = mega_api::parse_user(&v) { snap.email = u.email; } }
            Err(e) => {
                logger::log("warn", &format!("MEGA account lookup failed: {}", e), None);
                if is_session_error(&e) { *self.expired.lock().await = true; out.session_expired = true; }
            }
        }
        match self.api.command(serde_json::json!({"a":"uq","strg":1,"xfer":1,"pro":0})).await {
            Ok(v) => { if let Ok(q) = mega_api::parse_quota(&v) { snap.storage_total = q.mstrg.unwrap_or(0); snap.storage_used = q.cstrg.unwrap_or(0); } }
            Err(e) => logger::log("warn", &format!("MEGA quota lookup failed: {}", e), None),
        }
        *self.account.lock().await = Some((Instant::now(), snap.clone()));
        out.email = snap.email.clone();
        out.storage_total = snap.storage_total;
        out.storage_used = snap.storage_used;
        out
    }

    pub async fn mark_expired(&self) {
        *self.expired.lock().await = true;
        self.api.set_session(None).await;
        *self.account.lock().await = None;
        *self.nodes_cache.lock().await = None;
    }
    #[allow(dead_code)]
    pub async fn clear_expired(&self) { *self.expired.lock().await = false; }

    fn normalize_path(path: &str) -> String { mega_node::normalize_path(path) }

    async fn fetch_nodes(&self, force: bool) -> anyhow::Result<Nodes> {
        if !force {
            if let Some((at, nodes)) = self.nodes_cache.lock().await.clone() {
                if at.elapsed() < NODES_TTL { return Ok(nodes); }
            }
        }
        let session = self.api.get_session().await.ok_or_else(|| anyhow!("Sign in to MEGA before backing up files"))?;
        let v = self.api.command(serde_json::json!({"a":"f","c":1})).await.map_err(|e| map_api_error(e, false))?;
        let resp = mega_api::parse_fetch_nodes(&v)?;
        let mut share_keys: HashMap<String, [u8; 16]> = HashMap::new();
        if !session.user_handle.is_empty() {
            let cmd = serde_json::json!({"a":"uga", "u": session.user_handle, "ua": "^!keys", "v": 1});
            if let Ok(resp) = self.api.command(cmd).await {
                if let Ok(attr_v) = mega_api::parse_user_attributes(&resp) {
                    if let Some(av) = attr_v.av {
                        if let Some(keys) = mega_node::decrypt_share_keys(&av, &session.master_key) {
                            share_keys = keys;
                        }
                    }
                }
            }
        }
        let nodes = Nodes::build(resp.f, &session.master_key, &share_keys);
        *self.nodes_cache.lock().await = Some((Instant::now(), nodes.clone()));
        Ok(nodes)
    }

    async fn ensure_dir(&self, path: &str) -> anyhow::Result<Node> {
        let path = Self::normalize_path(path);
        let mut nodes = self.fetch_nodes(false).await?;
        if path == "/" { return nodes.cloud_drive().cloned().context("MEGA cloud drive root is missing"); }
        let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let mut current = String::new();
        let mut parent = nodes.cloud_drive().cloned().context("MEGA cloud drive root is missing")?;
        for seg in segments {
            current = if current.is_empty() { format!("/{}", seg) } else { format!("{}/{}", current, seg) };
            if let Some(found) = nodes.resolve_path(&current).cloned() {
                if !found.kind.is_folder() { return Err(anyhow!("MEGA path is not a folder: {}", current)); }
                parent = found;
                continue;
            }
            let created = self.create_folder_node(&parent, seg).await?;
            nodes = self.fetch_nodes(true).await?;
            parent = nodes.get(&created).cloned().or_else(|| nodes.resolve_path(&current).cloned())
                .with_context(|| format!("Could not resolve MEGA folder after creating it: {}", current))?;
        }
        Ok(parent)
    }

    async fn create_folder_node(&self, parent: &Node, name: &str) -> anyhow::Result<String> {
        let session = self.api.get_session().await.ok_or_else(|| anyhow!("Sign in to MEGA"))?;
        let key: [u8;16] = mega_crypto::random_bytes();
        let attr = mega_node::encrypt_attrs(name, &key)?;
        let mut enc_key = key;
        mega_crypto::aes128_ecb_encrypt_in_place(&session.master_key, &mut enc_key);
        let cmd = serde_json::json!({"a":"p","t": parent.handle, "n":[{"h":"xxxxxxxx","t":1,"a":attr,"k": b64u_enc(&enc_key)}], "i": mega_crypto::random_id(10)});
        let v = self.api.command(cmd).await.map_err(|e| map_api_error(e, false))?;
        let h = v.get("f").and_then(|f| f.get(0)).and_then(|n| n.get("h")).and_then(|h| h.as_str()).unwrap_or("").to_string();
        *self.nodes_cache.lock().await = None;
        if h.is_empty() { return Err(anyhow!("MEGA did not return the new folder handle")); }
        Ok(h)
    }

    #[allow(dead_code)]
    pub async fn ensure_root(&self, path: &str) -> anyhow::Result<()> { self.ensure_dir(path).await.map(|_| ()) }

    /// Uploads a file with bounded memory (<= ~6 MiB regardless of file size): reads the file
    /// in MEGA chunk sizes, computes the condensed MAC and sparse CRC fingerprint while
    /// streaming AES-128-CTR ciphertext to MEGA.
    pub async fn upload_file(
        &self,
        remote_dir: &str,
        name: &str,
        local_path: &Path,
        modified: DateTime<Utc>,
        on_progress: Option<Arc<dyn Fn(u64) -> bool + Send + Sync>>,
    ) -> anyhow::Result<u64> {
        let session = self.api.get_session().await.ok_or_else(|| anyhow!("Sign in to MEGA before backing up files"))?;
        let parent = self.ensure_dir(remote_dir).await?;

        let local_lp = crate::util::long_path(local_path);
        let meta = tokio::fs::metadata(&local_lp).await
            .with_context(|| format!("Could not read local file: {}", local_path.display()))?;
        let size = meta.len();
        let modified_ts = modified.timestamp().max(0);

        // Sparse CRC32 fingerprint reads only ~8 KiB spread over the file; run it alongside the upload.
        let sparse_path = local_lp.clone();
        let sparse_task = tokio::task::spawn_blocking(move || -> anyhow::Result<[u8; 16]> {
            let mut f = std::fs::File::open(&sparse_path)?;
            Ok(mega_crypto::sparse_checksum(&mut f, size)?)
        });

        let (aes_key, iv8, _mac, mut file_key) = mega_crypto::make_file_key();

        let up = self.api.command(serde_json::json!({"a":"u","s": size,"ssl": 2})).await.map_err(|e| map_api_error(e, false))?;
        let purl = up.get("p").and_then(|v| v.as_str()).ok_or_else(|| anyhow!("MEGA upload URL missing"))?;

        let (tx, rx) = tokio::sync::mpsc::channel::<std::result::Result<bytes::Bytes, std::io::Error>>(4);
        let producer_path = local_lp.clone();
        let producer_cb = on_progress.clone();
        let producer = tokio::task::spawn_blocking(move || -> anyhow::Result<[u8; 8]> {
            let mut file = std::fs::File::open(&producer_path)?;
            let mut condensed = mega_crypto::CondensedMac::new(&aes_key, &iv8);
            let mut buf = Vec::with_capacity(128 * 1024);
            let mut offset = 0u64;
            let mut chunk_iter = mega_crypto::chunk_sizes();
            let mut next_size = chunk_iter.next().unwrap_or(128 * 1024);
            loop {
                let chunk_size = next_size;
                next_size = chunk_iter.next().unwrap_or(1024 * 1024);
                if offset >= size { break; }
                if let Some(cb) = &producer_cb {
                    if !cb(0) {
                        let err = anyhow!("Upload cancelled");
                        let _ = tx.blocking_send(Err(std::io::Error::new(std::io::ErrorKind::Interrupted, err.to_string())));
                        return Err(err);
                    }
                }
                let want = (chunk_size.min(size - offset)) as usize;
                if buf.capacity() < want { buf.reserve(want - buf.capacity()); }
                buf.resize(want, 0);
                if let Err(e) = file.read_exact(&mut buf) {
                    let err = anyhow!("Local file changed during upload: {e}");
                    let _ = tx.blocking_send(Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, err.to_string())));
                    return Err(err);
                }
                condensed.update(&buf);
                mega_crypto::aes128_ctr_crypt(&aes_key, &iv8, offset, &mut buf);
                offset += want as u64;
                let chunk = bytes::Bytes::from(std::mem::replace(&mut buf, Vec::new()));
                buf = Vec::with_capacity(next_size.min(size.saturating_sub(offset)) as usize);
                if tx.blocking_send(Ok(chunk)).is_err() {
                    return Err(anyhow!("Upload cancelled"));
                }
            }
            Ok(condensed.finish())
        });

        let body = UploadBody { rx, limiter: self.upload_limiter.clone(), on_progress, sleep: None };
        let client = reqwest::Client::builder().timeout(Duration::from_secs(300)).build()?;
        let http = async {
            client.post(format!("{}/0", purl))
                .header("content-length", size)
                .body(reqwest::Body::wrap_stream(body))
                .send()
                .await
                .map_err(|e| anyhow!("MEGA upload failed: {e}"))
        };

        let (mac_res, http_res) = tokio::join!(producer, http);
        let condensed_mac = mac_res.context("Upload task failed")??;
        let resp = http_res?;
        let status = resp.status();
        let completion = resp.bytes().await.map_err(|e| anyhow!("MEGA upload completion failed: {e}"))?;
        if !status.is_success() {
            return Err(anyhow!("MEGA upload failed: HTTP {}", status));
        }
        let completion_handle = String::from_utf8_lossy(&completion).trim().to_string();
        if completion_handle.is_empty() || completion_handle == "-" {
            return Err(anyhow!("MEGA upload did not return a completion handle"));
        }
        let sparse_checksum = sparse_task.await.context("Checksum task failed")??;
        let fingerprint = mega_crypto::fingerprint_serialize(&sparse_checksum, modified_ts);
        let attr = mega_node::encrypt_attrs_with_fingerprint(name, &aes_key, &fingerprint)?;

        file_key[24..32].copy_from_slice(&condensed_mac);
        let enc_key = mega_crypto::encrypt_file_key_for_user(&file_key, &session.master_key);
        let cmd = serde_json::json!({"a":"p","t": parent.handle, "n":[{"h": completion_handle, "t":0, "a":attr, "k": enc_key}], "i": mega_crypto::random_id(10)});
        let _ = self.api.command(cmd).await.map_err(|e| map_api_error(e, false))?;
        *self.nodes_cache.lock().await = None;

        {
            let mut total = self.sent.lock().unwrap_or_else(|e| e.into_inner());
            *total = total.saturating_add(size);
        }
        Ok(size)
    }

    pub async fn download_file(&self, remote_path: &str, local_path: &Path, expected_sha256: Option<&str>) -> anyhow::Result<u64> {
        let expected = expected_sha256.filter(|h| !h.is_empty());
        let nodes = self.fetch_nodes(false).await?;
        let node = nodes.resolve_path(remote_path).cloned().with_context(|| format!("Version is no longer available on MEGA: {}", remote_path))?;
        let aes_key = node.aes_key.ok_or_else(|| anyhow!("MEGA node key missing"))?;
        let iv8 = node.aes_iv.ok_or_else(|| anyhow!("MEGA node IV missing"))?;
        let expected_mac = node.meta_mac;

        let dl = self.api.command(serde_json::json!({"a":"g","g":1,"n": node.handle, "ssl": 2})).await.map_err(|e| map_api_error(e, false))?;
        let url = dl.get("g").and_then(|v| v.as_str()).ok_or_else(|| anyhow!("MEGA download URL missing"))?;

        if let Some(parent) = local_path.parent() { tokio::fs::create_dir_all(crate::util::long_path(parent)).await?; }
        let file_name = local_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "download".to_string());
        let tmp = local_path.with_file_name(format!("{}.{}.{}.msu-part", file_name, std::process::id(), TMP_COUNTER.fetch_add(1, AtomicOrdering::Relaxed)));
        let tmp_lp = crate::util::long_path(&tmp);
        let dst_lp = crate::util::long_path(local_path);

        let result: anyhow::Result<u64> = async {
            let client = reqwest::Client::builder().timeout(Duration::from_secs(300)).build()?;
            let mut resp = client.get(url).send().await.map_err(|e| anyhow!("MEGA download failed: {e}"))?.error_for_status().map_err(|e| anyhow!("MEGA download failed: {e}"))?;
            let mut writer = tokio::fs::File::create(&tmp_lp).await?;
            let mut mac = mega_crypto::StreamingMac::new(&aes_key, &iv8);
            let mut offset: u64 = 0;
            let mut buf = Vec::with_capacity(256 * 1024);
            while let Some(chunk) = resp.chunk().await.map_err(|e| anyhow!("MEGA download failed: {e}"))? {
                if chunk.is_empty() { continue; }
                let wait = self.download_limiter.reserve(chunk.len() as u64);
                if !wait.is_zero() { tokio::time::sleep(wait).await; }
                buf.clear();
                buf.extend_from_slice(&chunk);
                mega_crypto::aes128_ctr_crypt(&aes_key, &iv8, offset, &mut buf);
                mac.update(&buf);
                use tokio::io::AsyncWriteExt as _;
                writer.write_all(&buf).await?;
                offset += chunk.len() as u64;
            }
            use tokio::io::AsyncWriteExt as _;
            writer.flush().await?;
            drop(writer);

            if node.size > 0 && offset != node.size {
                return Err(anyhow!("MEGA download was incomplete (expected {} bytes, got {}). Nothing was changed on disk; try again.", node.size, offset));
            }
            if let Some(expected_mac) = expected_mac {
                let actual_mac = mac.finish();
                if actual_mac != expected_mac {
                    return Err(anyhow!("The downloaded file failed MEGA's integrity check. Nothing was changed on disk; try again."));
                }
            }
            if let Some(expected) = expected {
                let tmp_for_hash = tmp.clone();
                let actual = tokio::task::spawn_blocking(move || crate::util::sha256_file(&tmp_for_hash)).await.context("Checksum task failed")??;
                if !actual.eq_ignore_ascii_case(expected) {
                    return Err(anyhow!("The downloaded file failed its integrity check (expected {}, got {}). Nothing was changed on disk; try again.", crate::util::short_hash(expected, 12), crate::util::short_hash(&actual, 12)));
                }
            }
            let size = tokio::fs::metadata(&tmp_lp).await?.len();
            if tokio::fs::rename(&tmp_lp, &dst_lp).await.is_err() {
                let bak = PathBuf::from(format!("{}.megasync-bak", dst_lp.to_string_lossy()));
                let had_dst = dst_lp.exists();
                if had_dst { let _ = tokio::fs::remove_file(&bak).await; tokio::fs::rename(&dst_lp, &bak).await?; }
                if let Err(e) = tokio::fs::rename(&tmp_lp, &dst_lp).await {
                    if had_dst { let _ = tokio::fs::rename(&bak, &dst_lp).await; }
                    return Err(e.into());
                }
                if had_dst { let _ = tokio::fs::remove_file(&bak).await; }
            }
            Ok(size)
        }.await;
        if result.is_err() { let _ = tokio::fs::remove_file(&tmp_lp).await; }
        result
    }

    pub async fn delete_file(&self, remote_path: &str) -> anyhow::Result<bool> {
        let nodes = self.fetch_nodes(false).await?;
        let Some(node) = nodes.resolve_path(remote_path).cloned() else { return Ok(false); };
        let r = self.api.command(serde_json::json!({"a":"d","n": node.handle, "i": mega_crypto::random_id(10)})).await;
        match r {
            Ok(_) => { *self.nodes_cache.lock().await = None; Ok(true) }
            Err(e) => {
                if let Some(code) = mega_api::err_code(&e) { if code == ErrorCode::NotFound { return Ok(false); } }
                Err(map_api_error(e, false))
            }
        }
    }

    pub async fn rename_folder(&self, old_path: &str, new_path: &str) -> anyhow::Result<bool> {
        let nodes = self.fetch_nodes(false).await?;
        let Some(node) = nodes.resolve_path(old_path).cloned() else { return Ok(false); };
        let old_norm = Self::normalize_path(old_path);
        let new_norm = Self::normalize_path(new_path);
        let (old_parent, _) = old_norm.rsplit_once('/').unwrap_or(("", ""));
        let (new_parent, name) = new_norm.rsplit_once('/').unwrap_or(("", ""));
        if name.is_empty() || old_parent != new_parent { return Err(anyhow!("MEGA folder rename requires the same parent folder and a non-empty name.")); }
        if nodes.resolve_path(&new_norm).is_some() { return Ok(false); }
        let Some(aes_key) = node.aes_key else { return Err(anyhow!("MEGA node key missing")); };
        let attr = mega_node::encrypt_attrs(name, &aes_key)?;
        self.api.command(serde_json::json!({"a":"a","n": node.handle, "attr": attr, "i": mega_crypto::random_id(10)})).await.map_err(|e| map_api_error(e, false))?;
        *self.nodes_cache.lock().await = None;
        Ok(true)
    }

    #[allow(dead_code)]
    pub async fn list_children(&self, remote_path: &str) -> anyhow::Result<Vec<(String, bool, u64)>> {
        let nodes = self.fetch_nodes(false).await?;
        let node = nodes.resolve_path(remote_path).cloned().context("MEGA folder is missing")?;
        let mut out = Vec::new();
        for child in nodes.children_of(&node.handle) {
            out.push((child.name.clone(), child.kind.is_folder(), child.size));
        }
        Ok(out)
    }
}

/// Bounded streaming HTTP body: consumes encrypted chunks from a producer task, applies
/// the upload rate limit and reports progress/cancellation on each chunk.
struct UploadBody {
    rx: tokio::sync::mpsc::Receiver<std::result::Result<bytes::Bytes, std::io::Error>>,
    limiter: Arc<RateLimiter>,
    on_progress: Option<Arc<dyn Fn(u64) -> bool + Send + Sync>>,
    sleep: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl futures::Stream for UploadBody {
    type Item = std::result::Result<bytes::Bytes, std::io::Error>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
        if let Some(sleep) = self.sleep.as_mut() {
            match sleep.as_mut().poll(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(()) => self.sleep = None,
            }
        }
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                let n = chunk.len() as u64;
                if let Some(cb) = &self.on_progress {
                    if !cb(n) {
                        return Poll::Ready(Some(Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "transfer cancelled"))));
                    }
                }
                let wait = self.limiter.reserve(n);
                if !wait.is_zero() {
                    let mut sleep = Box::pin(tokio::time::sleep(wait));
                    if sleep.as_mut().poll(cx).is_pending() {
                        self.sleep = Some(sleep);
                    }
                }
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(Some(Err(e))) => Poll::Ready(Some(Err(e))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}
