use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use reqwest::Client as Http;
use serde::Deserialize;
use serde_json::Value;

use crate::mega_crypto::{b64u_dec, b64u_enc, gencash, hashcash_header, parse_hashcash_challenge};

pub const API_ORIGIN: &str = "https://g.api.mega.co.nz";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    Ok,
    Internal,
    BadArgs,
    TryAgain,
    RateLimit,
    FailedPermanently,
    TooMany,
    Range,
    Expired,
    NotFound,
    Circular,
    Access,
    Exists,
    Incomplete,
    Crypto,
    BadSession,
    Blocked,
    OverQuota,
    TempUnavailable,
    TooManyConnections,
    Write,
    Read,
    AppKey,
    SSL,
    GoingOverquota,
    MfaRequired,
    MasterOnly,
    BusinessPastDue,
    Paywall,
    Other(i64),
}

impl ErrorCode {
    pub fn from_i64(v: i64) -> Self {
        match v {
            0 => Self::Ok,
            -1 => Self::Internal,
            -2 => Self::BadArgs,
            -3 => Self::TryAgain,
            -4 => Self::RateLimit,
            -5 => Self::FailedPermanently,
            -6 => Self::TooMany,
            -7 => Self::Range,
            -8 => Self::Expired,
            -9 => Self::NotFound,
            -10 => Self::Circular,
            -11 => Self::Access,
            -12 => Self::Exists,
            -13 => Self::Incomplete,
            -14 => Self::Crypto,
            -15 => Self::BadSession,
            -16 => Self::Blocked,
            -17 => Self::OverQuota,
            -18 => Self::TempUnavailable,
            -19 => Self::TooManyConnections,
            -20 => Self::Write,
            -21 => Self::Read,
            -22 => Self::AppKey,
            -23 => Self::SSL,
            -24 => Self::GoingOverquota,
            -26 => Self::MfaRequired,
            -27 => Self::MasterOnly,
            -28 => Self::BusinessPastDue,
            -29 => Self::Paywall,
            x => Self::Other(x),
        }
    }
    pub fn is_ok(self) -> bool { matches!(self, Self::Ok) }
    pub fn as_i64(self) -> i64 {
        match self {
            Self::Ok => 0, Self::Internal => -1, Self::BadArgs => -2, Self::TryAgain => -3,
            Self::RateLimit => -4, Self::FailedPermanently => -5, Self::TooMany => -6,
            Self::Range => -7, Self::Expired => -8, Self::NotFound => -9, Self::Circular => -10,
            Self::Access => -11, Self::Exists => -12, Self::Incomplete => -13, Self::Crypto => -14,
            Self::BadSession => -15, Self::Blocked => -16, Self::OverQuota => -17,
            Self::TempUnavailable => -18, Self::TooManyConnections => -19, Self::Write => -20,
            Self::Read => -21, Self::AppKey => -22, Self::SSL => -23, Self::GoingOverquota => -24,
            Self::MfaRequired => -26, Self::MasterOnly => -27, Self::BusinessPastDue => -28,
            Self::Paywall => -29, Self::Other(x) => x,
        }
    }
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "{}", self.as_i64()) }
}

#[derive(Debug)]
pub struct ApiError {
    pub code: ErrorCode,
    pub context: &'static str,
}
impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MEGA API error {} ({})", self.code.as_i64(), self.context)
    }
}
impl std::error::Error for ApiError {}

#[derive(Clone)]
pub struct Session {
    pub sid: String,
    pub master_key: [u8; 16],
    pub user_handle: String,
    /// session encryption key (v2 resume) or derived; stored for session serialization compat
    #[allow(dead_code)]
    pub sek: Option<[u8; 16]>,
}

impl Session {
    pub fn serialize(&self) -> String {
        // format v2: "msu2:" + b64u( key(16) + sid_bytes ) ; simple and self-contained
        // but also keep legacy-compatible fields for our own use.
        let mut raw = Vec::with_capacity(1 + 16 + 256);
        raw.push(2u8); // our version
        raw.extend_from_slice(&self.master_key);
        raw.push(self.user_handle.len().min(255) as u8);
        let uh = self.user_handle.as_bytes();
        let n = uh.len().min(255);
        raw.extend_from_slice(&uh[..n]);
        raw.extend_from_slice(self.sid.as_bytes());
        format!("msu2.{}", b64u_enc(&raw))
    }

    pub fn deserialize(token: &str) -> Result<Self> {
        // Our format
        if let Some(rest) = token.strip_prefix("msu2.") {
            let raw = b64u_dec(rest)?;
            if raw.len() < 18 || raw[0] != 2 { return Err(anyhow!("invalid session token")); }
            let mut master = [0u8; 16];
            master.copy_from_slice(&raw[1..17]);
            let uh_len = raw[17] as usize;
            if raw.len() < 18 + uh_len { return Err(anyhow!("invalid session token")); }
            let user_handle = String::from_utf8(raw[18..18+uh_len].to_vec()).unwrap_or_default();
            let sid = String::from_utf8(raw[18+uh_len..].to_vec()).map_err(|_| anyhow!("invalid session token"))?;
            if sid.is_empty() { return Err(anyhow!("invalid session token")); }
            return Ok(Session { sid, master_key: master, user_handle, sek: None });
        }

        // Manual "sid#base64url(master_key)" fallback.
        if let Some((sid, key_b64)) = token.split_once('#') {
            let key = b64u_dec(key_b64)?;
            if key.len() == 16 {
                let mut mk = [0u8; 16];
                mk.copy_from_slice(&key);
                return Ok(Session { sid: sid.to_string(), master_key: mk, user_handle: String::new(), sek: None });
            }
        }
        Err(anyhow!("Unsupported saved session format; please sign in again."))
    }

    /// Decodes a legacy mega-rs session blob: base64url([1][master_key encrypted with SEK (16)][sid bytes]).
    /// The SEK is exchanged with MEGA using `a=us` + `sek` before the key can be decrypted.
    pub fn deserialize_legacy(token: &str) -> Option<(String, [u8; 16])> {
        let raw = b64u_dec(token).ok()?;
        if raw.len() <= 17 || raw[0] != 1 {
            return None;
        }
        let mut key_enc = [0u8; 16];
        key_enc.copy_from_slice(&raw[1..17]);
        let sid = b64u_enc(&raw[17..]);
        if sid.is_empty() {
            return None;
        }
        Some((sid, key_enc))
    }
}

pub struct Api {
    pub http: Http,
    pub origin: String,
    id: AtomicU64,
    pub max_retries: u32,
    min_delay: Duration,
    max_delay: Duration,
    #[allow(dead_code)]
    timeout: Duration,
    pub session: tokio::sync::Mutex<Option<Session>>,
    /// Cached HTTP 402 hashcash challenge solution (token, base64url nonce).
    hashcash: std::sync::Mutex<Option<(String, String)>>,
}

impl Api {
    pub fn new(timeout: Duration, max_retries: u32) -> Result<Self> {
        let http = Http::builder()
            .http1_only()
            .user_agent("MegaSyncUnlocked/1.0")
            .connect_timeout(Duration::from_secs(10))
            .timeout(timeout)
            .pool_max_idle_per_host(8)
            .tcp_nodelay(true)
            .build()
            .context("failed to build HTTP client")?;
        Ok(Self {
            http,
            origin: API_ORIGIN.to_string(),
            id: AtomicU64::new(rand::random::<u32>() as u64),
            max_retries,
            min_delay: Duration::from_millis(250),
            max_delay: Duration::from_secs(3),
            timeout,
            session: tokio::sync::Mutex::new(None),
            hashcash: std::sync::Mutex::new(None),
        })
    }

    fn next_id(&self) -> u64 { self.id.fetch_add(1, Ordering::Relaxed) }

    pub async fn set_session(&self, s: Option<Session>) { *self.session.lock().await = s; }
    pub async fn get_session(&self) -> Option<Session> { self.session.lock().await.clone() }

    async fn post_json(&self, url: &str, body: &Value) -> Result<Value> {
        let mut delay = self.min_delay;
        let mut hc_attempts = 0;
        for attempt in 0..=self.max_retries {
            let cached = self.hashcash.lock().unwrap().clone();
            let mut req = self.http.post(url).json(body);
            if let Some((ref token, ref solution)) = cached {
                req = req.header("X-Hashcash", hashcash_header(token, solution));
            }
            let resp = req.send().await;
            match resp {
                Ok(r) => {
                    let status = r.status();
                    let headers = r.headers().clone();
                    let bytes = r.bytes().await.context("failed to read MEGA response")?;
                    if status == reqwest::StatusCode::PAYMENT_REQUIRED && hc_attempts < 2 {
                        if let Some((easiness, token)) = headers
                            .get("x-hashcash")
                            .and_then(|v| v.to_str().ok())
                            .and_then(parse_hashcash_challenge)
                        {
                            hc_attempts += 1;
                            let challenge_token = token.clone();
                            let solution = tokio::task::spawn_blocking(move || gencash(&challenge_token, easiness))
                                .await
                                .ok()
                                .flatten();
                            if let Some(solution) = solution {
                                *self.hashcash.lock().unwrap() = Some((token, solution));
                                continue;
                            }
                        }
                    }
                    if !status.is_success() {
                        let detail = String::from_utf8_lossy(&bytes[..bytes.len().min(200)]);
                        let friendly = match status.as_u16() {
                            402 | 429 => format!("MEGA is rate limiting requests right now (HTTP {}). Wait a few minutes and try again. {}", status, detail),
                            503 => "MEGA is temporarily unavailable. Try again shortly.".to_string(),
                            _ => format!("MEGA HTTP {}: {}", status, detail),
                        };
                        return Err(anyhow!(friendly));
                    }
                    let v: Value = serde_json::from_slice(&bytes).context("MEGA returned invalid JSON")?;
                    // API-level error can be integer or [-errno]
                    if let Some(code) = v.as_i64() {
                        let ec = ErrorCode::from_i64(code);
                        if ec == ErrorCode::TryAgain || ec == ErrorCode::RateLimit {
                            if attempt < self.max_retries { tokio::time::sleep(delay).await; delay = (delay * 2).min(self.max_delay); continue; }
                        }
                        if !ec.is_ok() { return Err(ApiError { code: ec, context: "request" }.into()); }
                    }
                    if let Some(arr) = v.as_array() {
                        if arr.len() == 1 {
                            if let Some(code) = arr[0].as_i64() {
                                let ec = ErrorCode::from_i64(code);
                                if ec == ErrorCode::TryAgain || ec == ErrorCode::RateLimit {
                                    if attempt < self.max_retries { tokio::time::sleep(delay).await; delay = (delay * 2).min(self.max_delay); continue; }
                                }
                                if !ec.is_ok() { return Err(ApiError { code: ec, context: "request" }.into()); }
                            }
                        }
                    }
                    return Ok(v);
                }
                Err(e) => {
                    if attempt < self.max_retries {
                        tokio::time::sleep(delay).await;
                        delay = (delay * 2).min(self.max_delay);
                        continue;
                    }
                    return Err(anyhow!("MEGA request failed: {e}"));
                }
            }
        }
        Err(anyhow!("MEGA request failed after retries"))
    }

    pub async fn command(&self, cmd: Value) -> Result<Value> {
        self.commands(vec![cmd]).await.map(|mut v| v.pop().unwrap_or(Value::Null))
    }

    /// Sends a command with an explicit `sid` (used when resuming a legacy session before
    /// our in-memory session is established).
    pub async fn command_with_sid(&self, cmd: Value, sid: &str) -> Result<Value> {
        let url = format!(
            "{}/cs?id={}&v=2&sid={}",
            self.origin,
            self.next_id(),
            urlencoding_encode(sid)
        );
        let v = self.post_json(&url, &Value::Array(vec![cmd])).await?;
        match v {
            Value::Array(mut arr) => {
                let item = arr.pop().unwrap_or(Value::Null);
                if let Some(code) = item.as_i64() {
                    let ec = ErrorCode::from_i64(code);
                    if !ec.is_ok() {
                        return Err(ApiError { code: ec, context: "command" }.into());
                    }
                }
                Ok(item)
            }
            Value::Number(n) => Err(ApiError { code: ErrorCode::from_i64(n.as_i64().unwrap_or(-1)), context: "command" }.into()),
            other => Ok(other),
        }
    }

    pub async fn commands(&self, cmds: Vec<Value>) -> Result<Vec<Value>> {
        let sid = self.get_session().await.map(|s| s.sid);
        let mut url = format!("{}/cs?id={}&v=2", self.origin, self.next_id());
        if let Some(sid) = sid {
            url.push_str("&sid=");
            url.push_str(&urlencoding_encode(&sid));
        }
        let body = Value::Array(cmds);
        let v = self.post_json(&url, &body).await?;
        match v {
            Value::Array(arr) => {
                // map per-item error codes
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    if let Some(code) = item.as_i64() {
                        let ec = ErrorCode::from_i64(code);
                        if !ec.is_ok() { return Err(ApiError { code: ec, context: "command" }.into()); }
                    }
                    out.push(item);
                }
                Ok(out)
            }
            Value::Number(n) => {
                let code = n.as_i64().unwrap_or(-1);
                Err(ApiError { code: ErrorCode::from_i64(code), context: "command" }.into())
            }
            other => Ok(vec![other]),
        }
    }

    pub async fn command_noauth(&self, cmd: Value) -> Result<Value> {
        let url = format!("{}/cs?id={}", self.origin, self.next_id());
        let body = Value::Array(vec![cmd]);
        let v = self.post_json(&url, &body).await?;
        match v {
            Value::Array(mut arr) => {
                let item = arr.pop().unwrap_or(Value::Null);
                if let Some(code) = item.as_i64() {
                    let ec = ErrorCode::from_i64(code);
                    if !ec.is_ok() { return Err(ApiError { code: ec, context: "command" }.into()); }
                }
                Ok(item)
            }
            Value::Number(n) => Err(ApiError { code: ErrorCode::from_i64(n.as_i64().unwrap_or(-1)), context: "command" }.into()),
            other => Ok(other),
        }
    }
}

fn urlencoding_encode(s: &str) -> String {
    // minimal encode for sid/base64url chars (+,/ may appear in some variants; ours uses -_)
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b'=' => { out.push_str("%3D"); }
            b'+' => { out.push_str("%2B"); }
            b'/' => { out.push_str("%2F"); }
            _ => { out.push('%'); out.push_str(&format!("{:02X}", b)); }
        }
    }
    out
}

#[derive(Debug, Deserialize)]
pub struct PreloginResp {
    pub v: i64,
    pub s: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct LoginResp {
    pub csid: Option<String>,
    pub tsid: Option<String>,
    pub privk: Option<String>,
    pub k: Option<String>,
    #[allow(dead_code)]
    pub ach: Option<i64>,
    pub sek: Option<String>,
    #[allow(dead_code)]
    pub u: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct UserResp {
    #[allow(dead_code)]
    pub u: Option<String>,
    pub email: Option<String>,
    #[allow(dead_code)]
    pub name: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct UserAttributesResp {
    #[serde(default)]
    pub av: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct QuotaResp {
    pub mstrg: Option<u64>,
    pub cstrg: Option<u64>,
    #[allow(dead_code)]
    pub cstrgn: Option<Value>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct NodeResp {
    pub h: String,
    pub p: Option<String>,
    #[allow(dead_code)]
    pub u: Option<String>,
    pub t: i64,
    pub a: Option<String>,
    pub k: Option<String>,
    pub s: Option<u64>,
    pub ts: Option<i64>,
    #[serde(default)]
    #[allow(dead_code)]
    pub su: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    pub sk: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct FetchNodesResp {
    #[serde(default)]
    pub f: Vec<NodeResp>,
    #[serde(default)]
    #[allow(dead_code)]
    pub ok: Vec<Value>,
    #[serde(default)]
    #[allow(dead_code)]
    pub u: Vec<Value>,
    #[serde(default)]
    #[allow(dead_code)]
    pub sn: Option<String>,
}

pub fn parse_prelogin(v: &Value) -> Result<PreloginResp> {
    serde_json::from_value(v.clone()).context("invalid prelogin response")
}
pub fn parse_login(v: &Value) -> Result<LoginResp> {
    serde_json::from_value(v.clone()).context("invalid login response")
}
pub fn parse_user(v: &Value) -> Result<UserResp> {
    serde_json::from_value(v.clone()).context("invalid user response")
}
pub fn parse_user_attributes(v: &Value) -> Result<UserAttributesResp> {
    serde_json::from_value(v.clone()).context("invalid user attributes response")
}
pub fn parse_quota(v: &Value) -> Result<QuotaResp> {
    serde_json::from_value(v.clone()).context("invalid quota response")
}
pub fn parse_fetch_nodes(v: &Value) -> Result<FetchNodesResp> {
    serde_json::from_value(v.clone()).context("invalid fetch nodes response")
}

pub fn err_code(e: &anyhow::Error) -> Option<ErrorCode> {
    e.downcast_ref::<ApiError>().map(|a| a.code).or_else(|| {
        // walk chain
        for cause in e.chain() {
            if let Some(a) = cause.downcast_ref::<ApiError>() { return Some(a.code); }
        }
        None
    })
}
