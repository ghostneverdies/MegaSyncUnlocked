use std::collections::HashMap;

use anyhow::Result;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use cbc::cipher::{BlockEncryptMut, KeyIvInit};
use serde::Deserialize;

use crate::mega_api::NodeResp;
use crate::mega_crypto::{aes128_cbc_decrypt, b64u_dec, b64u_enc, decrypt_node_key, split_file_key};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind { File, Folder, Root, Inbox, Trash, Unknown(i64) }
impl NodeKind {
    pub fn from_i64(v: i64) -> Self {
        match v { 0 => Self::File, 1 => Self::Folder, 2 => Self::Root, 3 => Self::Inbox, 4 => Self::Trash, x => Self::Unknown(x) }
    }
    pub fn is_file(self) -> bool { matches!(self, Self::File) }
    pub fn is_folder(self) -> bool { matches!(self, Self::Folder | Self::Root | Self::Inbox | Self::Trash) }
}

#[derive(Debug, Clone, Default, Deserialize)]
struct Attrs {
    #[serde(default)]
    n: String,
    #[serde(default)]
    c: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Node {
    pub handle: String,
    pub parent: Option<String>,
    pub kind: NodeKind,
    pub name: String,
    #[allow(dead_code)]
    pub fingerprint: Option<String>,
    pub size: u64,
    #[allow(dead_code)]
    pub ts: i64,
    #[allow(dead_code)]
    pub key: Option<[u8; 32]>,
    pub aes_key: Option<[u8; 16]>,
    pub aes_iv: Option<[u8; 8]>,
    pub meta_mac: Option<[u8; 8]>,
}

#[derive(Debug, Clone, Default)]
pub struct Nodes {
    nodes: HashMap<String, Node>,
    children: HashMap<String, Vec<String>>,
    root: Option<String>,
    #[allow(dead_code)]
    inbox: Option<String>,
    #[allow(dead_code)]
    trash: Option<String>,
}

impl Nodes {
    pub fn get(&self, handle: &str) -> Option<&Node> { self.nodes.get(handle) }
    pub fn cloud_drive(&self) -> Option<&Node> { self.root.as_deref().and_then(|h| self.nodes.get(h)) }
    pub fn children_of(&self, handle: &str) -> impl Iterator<Item = &Node> {
        self.children.get(handle).into_iter().flat_map(|v| v.iter()).filter_map(|h| self.nodes.get(h))
    }

    pub fn build(
        items: Vec<NodeResp>,
        master_key: &[u8; 16],
        share_keys: &HashMap<String, [u8; 16]>,
    ) -> Self {
        let mut out = Nodes::default();

        for n in items {
            let kind = NodeKind::from_i64(n.t);
            let mut node = Node {
                handle: n.h.clone(),
                parent: n.p.clone().filter(|p| !p.is_empty()),
                kind,
                name: String::new(),
                fingerprint: None,
                size: n.s.unwrap_or(0),
                ts: n.ts.unwrap_or(0),
                key: None,
                aes_key: None,
                aes_iv: None,
                meta_mac: None,
            };

            if let Some(kraw) = n.k.as_deref() {
                if let Some(dec) = decrypt_node_key(kraw, master_key, share_keys) {
                    if kind.is_file() && dec.len() == 32 {
                        node.key = Some(dec);
                        let (aes, iv, mac) = split_file_key(&dec);
                        node.aes_key = Some(aes);
                        node.aes_iv = Some(iv);
                        node.meta_mac = Some(mac);
                    } else if dec.len() >= 16 {
                        let mut k16 = [0u8; 16];
                        k16.copy_from_slice(&dec[..16]);
                        let mut k32 = [0u8; 32];
                        k32[..16].copy_from_slice(&k16);
                        node.key = Some(k32);
                        node.aes_key = Some(k16);
                    }
                }
            }

            if let Some(a) = n.a.as_deref() {
                if let Some(attrs) = decrypt_attrs(node.aes_key.as_ref(), a) {
                    node.name = attrs.n;
                    node.fingerprint = attrs.c;
                }
            }

            match kind {
                NodeKind::Root => out.root = Some(node.handle.clone()),
                NodeKind::Inbox => out.inbox = Some(node.handle.clone()),
                NodeKind::Trash => out.trash = Some(node.handle.clone()),
                _ => {}
            }
            out.nodes.insert(node.handle.clone(), node);
        }

        let parents: Vec<(String, String)> = out
            .nodes
            .iter()
            .filter_map(|(h, n)| n.parent.clone().map(|p| (p, h.clone())))
            .collect();
        for (p, h) in parents {
            out.children.entry(p).or_default().push(h);
        }
        out
    }

    pub fn resolve_path(&self, path: &str) -> Option<&Node> {
        let normalized = normalize_path(path);
        if normalized == "/" {
            return self.cloud_drive();
        }
        let mut cur = self.cloud_drive()?;
        for seg in normalized.trim_start_matches('/').split('/').filter(|s| !s.is_empty()) {
            let next = self.children_of(&cur.handle).find(|n| n.name == seg)?;
            cur = next;
        }
        Some(cur)
    }

    #[allow(dead_code)]
    pub fn child_by_name(&self, parent: &str, name: &str) -> Option<&Node> {
        self.children_of(parent).find(|n| n.name == name)
    }
}

fn decrypt_attrs(aes_key: Option<&[u8; 16]>, attr_b64: &str) -> Option<Attrs> {
    let key = aes_key?;
    let mut buf = b64u_dec(attr_b64).ok()?;
    let pad = (16 - (buf.len() % 16)) % 16;
    buf.extend(std::iter::repeat(0u8).take(pad));
    let dec = aes128_cbc_decrypt(key, &[0u8; 16], buf);
    let s = std::str::from_utf8(&dec).ok()?;
    let s = s.strip_prefix("MEGA")?;
    let end = s.find('\0').unwrap_or(s.len());
    serde_json::from_str::<Attrs>(&s[..end]).ok()
}

fn encrypt_attrs_inner(name: &str, key: &[u8; 16], fingerprint: Option<&str>) -> Result<String> {
    let mut buf = b"MEGA".to_vec();
    match fingerprint {
        Some(fp) => serde_json::to_writer(&mut buf, &serde_json::json!({"n": name, "c": fp}))?,
        None => serde_json::to_writer(&mut buf, &serde_json::json!({"n": name}))?,
    }
    let pad = (16 - (buf.len() % 16)) % 16;
    buf.extend(std::iter::repeat(0u8).take(pad));
    let mut encipher = cbc::Encryptor::<aes::Aes128>::new(key.into(), (&[0u8; 16]).into());
    for chunk in buf.chunks_exact_mut(16) {
        encipher.encrypt_block_mut(chunk.into());
    }
    Ok(URL_SAFE_NO_PAD.encode(&buf))
}

pub fn encrypt_attrs(name: &str, key: &[u8; 16]) -> Result<String> {
    encrypt_attrs_inner(name, key, None)
}

pub fn encrypt_attrs_with_fingerprint(name: &str, key: &[u8; 16], fingerprint: &str) -> Result<String> {
    encrypt_attrs_inner(name, key, Some(fingerprint))
}

pub fn normalize_path(path: &str) -> String {
    let unified = path.trim().replace('\\', "/");
    let parts: Vec<&str> = unified.trim_matches('/').split('/').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() { "/".to_string() } else { format!("/{}", parts.join("/")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attrs_roundtrip_with_fingerprint() {
        let key = [0x42u8; 16];
        let fp = "fp-value-123";
        let enc = encrypt_attrs_with_fingerprint("My File (1).txt", &key, fp).unwrap();
        let attrs = decrypt_attrs(Some(&key), &enc).unwrap();
        assert_eq!(attrs.n, "My File (1).txt");
        assert_eq!(attrs.c.as_deref(), Some(fp));

        let enc_folder = encrypt_attrs("Folder", &key).unwrap();
        let attrs_folder = decrypt_attrs(Some(&key), &enc_folder).unwrap();
        assert_eq!(attrs_folder.n, "Folder");
        assert_eq!(attrs_folder.c, None);
    }
}

#[allow(dead_code)]
pub fn decrypt_share_keys(value: &str, master_key: &[u8; 16]) -> Option<HashMap<String, [u8; 16]>> {
    use aes_gcm::{aead::Aead, Aes128Gcm, KeyInit as GcmKeyInit};
    use hkdf::Hkdf;
    use sha2::Sha256;

    let hkdf = Hkdf::<Sha256>::new(None, master_key);
    let mut derived = [0u8; 16];
    hkdf.expand(&[1], &mut derived).ok()?;
    let raw = b64u_dec(value).ok()?;
    if raw.len() < 15 || raw[0] != 20 {
        return None;
    }
    let (iv, data) = raw[2..].split_at(12);
    let gcm = Aes128Gcm::new(&derived.into());
    let plain = gcm.decrypt(iv.into(), data).ok()?;

    let mut keys = HashMap::new();
    let mut cursor = 0usize;
    while cursor + 4 <= plain.len() {
        let tag = plain[cursor];
        let len = (usize::from(plain[cursor + 1]) << 16)
            + (usize::from(plain[cursor + 2]) << 8)
            + usize::from(plain[cursor + 3]);
        cursor += 4;
        if cursor + len > plain.len() {
            break;
        }
        if tag == 48 {
            for chunk in plain[cursor..cursor + len].chunks_exact(23) {
                let handle = b64u_enc(&chunk[..6]);
                let mut key = [0u8; 16];
                key.copy_from_slice(&chunk[6..22]);
                keys.insert(handle, key);
            }
        }
        cursor += len;
    }
    Some(keys)
}
