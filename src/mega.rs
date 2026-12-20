use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, Context};
use chrono::{DateTime, Utc};
use mega::LastModified;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio_util::compat::TokioAsyncReadCompatExt;

use crate::{logger, security, settings};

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

pub struct MegaClient {
    inner: Mutex<Option<mega::Client>>,
    credentials: Mutex<SavedCredentials>,
    expired: Mutex<bool>,
    sent: Arc<std::sync::Mutex<u64>>,
    progress: Mutex<Option<Arc<dyn Fn(u64) + Send + Sync>>>,
}

impl MegaClient {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(None),
            credentials: Mutex::new(SavedCredentials::default()),
            expired: Mutex::new(false),
            sent: Arc::new(std::sync::Mutex::new(0)),
            progress: Mutex::new(None),
        }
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

    pub async fn login(&self, email: &str, password: &str) -> anyhow::Result<()> {
        let mut client = Self::new_client()?;
        if let Err(e) = client.login(email, password, None).await {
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
                ErrorCode::EMFAREQUIRED => "This account has two-factor authentication enabled, which this app does not support yet.".to_string(),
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
            credentials.email = email.map(str::to_string).or_else(|| credentials.email.clone());
            credentials.session = Some(session.to_string());
            if let Err(e) = Self::save_credentials(&credentials) {
                logger::log("warn", &format!("Signed in, but could not save the session for next launch: {}", e), None);
            }
        }
        *self.expired.lock().await = false;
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
        let credentials = self.credentials.lock().await.clone();
        let Some(password) = credentials.password.clone() else {
            return Ok(false);
        };
        let email = credentials.email.clone().context("Missing saved email")?;
        self.login(&email, &password).await?;
        Ok(true)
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
        *self.sent.lock().unwrap() = 0;
        let _ = std::fs::remove_file(Self::credentials_path());
        logger::log("info", "Signed out of MEGA", None);
    }

    pub async fn is_signed_in(&self) -> bool {
        self.inner.lock().await.is_some()
    }

    pub async fn status(&self) -> MegaStatus {
        let credentials = self.credentials.lock().await.clone();
        let signed_in = self.is_signed_in().await;
        let mut out = MegaStatus {
            signed_in,
            session_expired: *self.expired.lock().await,
            email: None,
            saved_email: credentials.email.clone(),
            storage_total: 0,
            storage_used: 0,
            storage_sent: *self.sent.lock().unwrap(),
        };
        if !signed_in {
            return out;
        }
        let guard = self.inner.lock().await;
        let Some(client) = guard.as_ref() else {
            return out;
        };
        match client.get_current_user_info().await {
            Ok(info) => out.email = Some(info.email),
            Err(e) => {
                logger::log("warn", &format!("MEGA account lookup failed: {}", e), None);
                *self.expired.lock().await = true;
                out.session_expired = true;
            }
        }
        match client.get_storage_quotas().await {
            Ok(quotas) => {
                out.storage_total = quotas.memory_total;
                out.storage_used = quotas.memory_used;
            }
            Err(e) => logger::log("warn", &format!("MEGA quota lookup failed: {}", e), None),
        }
        out
    }

    pub async fn mark_expired(&self) {
        *self.expired.lock().await = true;
        *self.inner.lock().await = None;
    }

    pub async fn clear_expired(&self) {
        *self.expired.lock().await = false;
    }

    /// Installs (or clears) a per-upload progress hook. It is called with the number of bytes
    /// read since the previous call, not a running total.
    pub async fn set_progress_callback(&self, callback: Option<Arc<dyn Fn(u64) + Send + Sync>>) {
        *self.progress.lock().await = callback;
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
        let nodes = client
            .fetch_own_nodes()
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
        let path = Self::normalize_path(path);
        Ok(Self::node_at(&nodes, &path).map(|n| n.handle().to_string()))
    }

    async fn ensure_dir(client: &mega::Client, path: &str) -> anyhow::Result<String> {
        let path = Self::normalize_path(path);
        if path == "/" {
            let nodes = client
                .fetch_own_nodes()
                .await
                .map_err(|e| anyhow!(e.to_string()))?;
            return nodes
                .cloud_drive()
                .map(|n| n.handle().to_string())
                .context("MEGA cloud drive root is missing");
        }
        let mut current = String::new();
        for segment in path.trim_start_matches('/').split('/') {
            let next = if current.is_empty() {
                format!("/{}", segment)
            } else {
                format!("{}/{}", current, segment)
            };
            let nodes = client
                .fetch_own_nodes()
                .await
                .map_err(|e| anyhow!(e.to_string()))?;
            if let Some(node) = Self::node_at(&nodes, &next) {
                if !node.kind().is_folder() {
                    return Err(anyhow!("MEGA path is not a folder: {}", next));
                }
                current = next;
                continue;
            }
            let parent_path = if current.is_empty() { "/" } else { &current };
            let parent = Self::node_at(&nodes, parent_path)
                .context("MEGA parent folder is missing")?;
            client
                .create_folder(parent, segment)
                .await
                .map_err(|e| anyhow!(e.to_string()))?;
            current = next;
        }
        Self::find_handle(client, &path)
            .await?
            .context("Could not resolve MEGA folder")
    }

    pub async fn ensure_root(&self, path: &str) -> anyhow::Result<()> {
        let guard = self.inner.lock().await;
        let client = guard
            .as_ref()
            .context("Sign in to MEGA before backing up files")?;
        Self::ensure_dir(client, path).await?;
        Ok(())
    }

    pub async fn upload_file(
        &self,
        remote_dir: &str,
        name: &str,
        local_path: &Path,
        modified: DateTime<Utc>,
    ) -> anyhow::Result<u64> {
        let guard = self.inner.lock().await;
        let client = guard
            .as_ref()
            .context("Sign in to MEGA before backing up files")?;
        let parent_handle = Self::ensure_dir(client, remote_dir).await?;
        let file = tokio::fs::File::open(local_path).await?;
        let size = file.metadata().await?.len();
        let nodes = client
            .fetch_own_nodes()
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
        let parent = nodes
            .get_node_by_handle(&parent_handle)
            .context("MEGA destination folder is missing")?;
        let progress = self.progress.lock().await.clone();
        let sent = self.sent.clone();
        let reader = ProgressReader {
            inner: file.compat(),
            on_progress: Box::new(move |delta| {
                let total = {
                    let mut total = sent.lock().unwrap();
                    *total += delta;
                    *total
                };
                let _ = total;
                if let Some(callback) = &progress {
                    callback(delta);
                }
            }),
        };
        client
            .upload_node(parent, name, size, reader, LastModified::Set(modified))
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
        Ok(size)
    }

    async fn find_child_handle(client: &mega::Client, dir: &str, name: &str) -> anyhow::Result<Option<String>> {
        let dir_handle = Self::find_handle(client, dir).await?;
        let Some(dir_handle) = dir_handle else {
            return Ok(None);
        };
        let nodes = client
            .fetch_own_nodes()
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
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

    pub async fn download_file(&self, remote_path: &str, local_path: &Path) -> anyhow::Result<()> {
        let guard = self.inner.lock().await;
        let client = guard
            .as_ref()
            .context("Sign in to MEGA before restoring files")?;
        let handle = Self::find_handle(client, remote_path)
            .await?
            .context("Version is no longer available on MEGA")?;
        let nodes = client
            .fetch_own_nodes()
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
        let node = nodes
            .get_node_by_handle(&handle)
            .context("MEGA version node is missing")?;
        if let Some(parent) = local_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let tmp = local_path.with_extension("tmp");
        let file = std::fs::File::create(&tmp)?;
        let mut writer = futures::io::AllowStdIo::new(file);
        client
            .download_node(node, &mut writer)
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
        drop(writer);
        match std::fs::rename(&tmp, local_path) {
            Ok(()) => Ok(()),
            Err(_) => {
                let _ = std::fs::remove_file(local_path);
                std::fs::rename(&tmp, local_path).map_err(Into::into)
            }
        }
    }

    pub async fn delete_file(&self, remote_path: &str) -> anyhow::Result<()> {
        let guard = self.inner.lock().await;
        let client = guard.as_ref().context("Sign in to MEGA")?;
        let handle = Self::find_handle(client, remote_path)
            .await?
            .context("MEGA file is missing")?;
        let nodes = client
            .fetch_own_nodes()
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
        let node = nodes
            .get_node_by_handle(&handle)
            .context("MEGA node is missing")?;
        client
            .delete_node(node)
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
        Ok(())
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
        let nodes = client
            .fetch_own_nodes()
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
        let node = nodes
            .get_node_by_handle(&handle)
            .context("MEGA node is missing")?;
        let name = new_path.trim_matches('/').rsplit('/').next().unwrap_or("");
        client
            .rename_node(node, name)
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
        Ok(true)
    }

    pub async fn list_children(&self, remote_path: &str) -> anyhow::Result<Vec<(String, bool, u64)>> {
        let guard = self.inner.lock().await;
        let client = guard.as_ref().context("Sign in to MEGA")?;
        let handle = Self::find_handle(client, remote_path)
            .await?
            .context("MEGA folder is missing")?;
        let nodes = client
            .fetch_own_nodes()
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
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

struct ProgressReader<R> {
    inner: R,
    /// Called with the number of bytes read by each successful poll (a delta, not a running total).
    on_progress: Box<dyn Fn(u64) + Send + Sync>,
}

impl<R: futures::io::AsyncRead + Unpin> futures::io::AsyncRead for ProgressReader<R> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut [u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let this = &mut *self;
        let pinned = std::pin::Pin::new(&mut this.inner);
        match pinned.poll_read(cx, buf) {
            std::task::Poll::Ready(Ok(n)) => {
                if n > 0 {
                    (this.on_progress)(n as u64);
                }
                std::task::Poll::Ready(Ok(n))
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::io::AsyncReadExt;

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
            on_progress: Box::new(move |d| {
                s.fetch_add(d, Ordering::SeqCst);
                c.fetch_add(1, Ordering::SeqCst);
            }),
        };
        let mut out = Vec::new();
        futures::executor::block_on(reader.read_to_end(&mut out)).unwrap();
        assert_eq!(out.len(), 10_000);
        assert_eq!(seen.load(Ordering::SeqCst), 10_000); // sum of deltas == file size
    }
}
