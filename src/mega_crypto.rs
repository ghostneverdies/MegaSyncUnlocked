use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray};
use aes::Aes128;
use anyhow::{anyhow, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use cbc::cipher::{BlockDecryptMut, KeyIvInit};
use pbkdf2::pbkdf2_hmac;
use rand::RngCore;
#[cfg(not(windows))]
use sha2::{Digest, Sha256};
use sha2::Sha512;

pub fn b64u_enc(data: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(data)
}
pub fn b64u_dec(data: &str) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(data.trim())
        .map_err(|e| anyhow!("invalid base64url: {e}"))
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    rand::thread_rng().fill_bytes(&mut out);
    out
}

pub fn aes128_ecb_encrypt_block(key: &[u8; 16], block: &mut [u8; 16]) {
    let cipher = Aes128::new(GenericArray::from_slice(key));
    cipher.encrypt_block(GenericArray::from_mut_slice(block));
}
pub fn aes128_ecb_decrypt_block(key: &[u8; 16], block: &mut [u8; 16]) {
    let cipher = Aes128::new(GenericArray::from_slice(key));
    cipher.decrypt_block(GenericArray::from_mut_slice(block));
}
pub fn aes128_ecb_encrypt_in_place(key: &[u8; 16], data: &mut [u8]) {
    for block in data.chunks_mut(16) {
        let b: &mut [u8; 16] = block.try_into().expect("16-byte block");
        aes128_ecb_encrypt_block(key, b);
    }
}
pub fn aes128_ecb_decrypt_in_place(key: &[u8; 16], data: &mut [u8]) {
    for block in data.chunks_mut(16) {
        let b: &mut [u8; 16] = block.try_into().expect("16-byte block");
        aes128_ecb_decrypt_block(key, b);
    }
}

pub fn aes128_cbc_decrypt(key: &[u8; 16], iv: &[u8; 16], mut data: Vec<u8>) -> Vec<u8> {
    let mut dec = cbc::Decryptor::<Aes128>::new(key.into(), iv.into());
    for chunk in data.chunks_exact_mut(16) {
        dec.decrypt_block_mut(chunk.into());
    }
    data
}

pub fn prepare_key_v1(password: &[u8]) -> [u8; 16] {
    let mut pkey = [0u8; 16];
    for (i, b) in password.iter().enumerate() {
        pkey[i % 16] ^= *b;
    }
    pkey
}

pub fn stringhash(email: &str, aeskey: &[u8; 16]) -> String {
    let mut s32 = [0u32; 4];
    let email = email.to_lowercase();
    for (i, b) in email.as_bytes().iter().enumerate() {
        s32[(i >> 2) & 3] ^= (*b as u32) << (24 - ((i & 3) * 8));
    }
    let mut buf = [0u8; 16];
    for i in 0..4 {
        buf[i * 4..i * 4 + 4].copy_from_slice(&s32[i].to_be_bytes());
    }
    for _ in 0..0x4000 {
        aes128_ecb_encrypt_in_place(aeskey, &mut buf);
    }
    let mut out = [0u8; 8];
    out[0..4].copy_from_slice(&buf[0..4]);
    out[4..8].copy_from_slice(&buf[8..12]);
    b64u_enc(&out)
}

pub fn prepare_key_v2(password: &[u8], salt: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2_hmac::<Sha512>(password, salt, 100_000, &mut out);
    out
}

pub fn derive_v2(password: &[u8], salt: &[u8]) -> ([u8; 16], String) {
    let derived = prepare_key_v2(password, salt);
    let mut key = [0u8; 16];
    key.copy_from_slice(&derived[0..16]);
    let uh = b64u_enc(&derived[16..32]);
    (key, uh)
}

#[allow(dead_code)]
pub fn mpi_encode(bytes: &[u8]) -> Vec<u8> {
    let mut b = bytes;
    while b.len() > 1 && b[0] == 0 {
        b = &b[1..];
    }
    let bits = if b.is_empty() {
        0u16
    } else {
        (b.len() * 8) as u16 - b[0].leading_zeros() as u16
    };
    let mut out = Vec::with_capacity(2 + b.len());
    out.extend_from_slice(&bits.to_be_bytes());
    out.extend_from_slice(b);
    out
}

pub fn mpi_decode(data: &[u8]) -> Result<(&[u8], &[u8])> {
    if data.len() < 2 {
        return Err(anyhow!("mpi too short"));
    }
    let bits = u16::from_be_bytes([data[0], data[1]]) as usize;
    let len = (bits + 7) / 8;
    if data.len() < 2 + len {
        return Err(anyhow!("mpi truncated"));
    }
    Ok((&data[2..2 + len], &data[2 + len..]))
}

pub fn random_id(len: usize) -> String {
    const ALPH: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = rand::thread_rng();
    let mut out = String::with_capacity(len);
    for _ in 0..len {
        out.push(ALPH[(rng.next_u32() as usize) % ALPH.len()] as char);
    }
    out
}

pub fn merge_key_mac(key: &mut [u8; 32]) {
    for i in 0..16 {
        key[i] ^= key[i + 16];
    }
}
pub fn unmerge_key_mac(key: &mut [u8; 32]) {
    merge_key_mac(key);
}

pub fn split_file_key(key: &[u8; 32]) -> ([u8; 16], [u8; 8], [u8; 8]) {
    let mut k = *key;
    unmerge_key_mac(&mut k);
    let mut aes = [0u8; 16];
    aes.copy_from_slice(&k[0..16]);
    let mut iv = [0u8; 8];
    iv.copy_from_slice(&k[16..24]);
    let mut mac = [0u8; 8];
    mac.copy_from_slice(&k[24..32]);
    (aes, iv, mac)
}

pub fn make_file_key() -> ([u8; 16], [u8; 8], [u8; 8], [u8; 32]) {
    let aes: [u8; 16] = random_bytes();
    let iv: [u8; 8] = random_bytes();
    let mac = [0u8; 8];
    let mut full = [0u8; 32];
    full[..16].copy_from_slice(&aes);
    full[16..24].copy_from_slice(&iv);
    (aes, iv, mac, full)
}

pub fn encrypt_file_key_for_user(file_key: &[u8; 32], master: &[u8; 16]) -> String {
    let mut k = *file_key;
    merge_key_mac(&mut k);
    aes128_ecb_encrypt_in_place(master, &mut k);
    b64u_enc(&k)
}

pub fn decrypt_file_key_with_master(enc: &[u8], master: &[u8; 16]) -> Option<[u8; 32]> {
    if enc.len() == 16 {
        let mut k = [0u8; 16];
        k.copy_from_slice(enc);
        aes128_ecb_decrypt_in_place(master, &mut k);
        let mut out = [0u8; 32];
        out[..16].copy_from_slice(&k);
        return Some(out);
    }
    if enc.len() == 32 {
        let mut k = [0u8; 32];
        k.copy_from_slice(enc);
        aes128_ecb_decrypt_in_place(master, &mut k);
        return Some(k);
    }
    None
}

pub fn decrypt_node_key(
    raw: &str,
    master: &[u8; 16],
    share_keys: &std::collections::HashMap<String, [u8; 16]>,
) -> Option<[u8; 32]> {
    for part in raw.split('/') {
        let Some((owner, key_b64)) = part.split_once(':') else { continue; };
        let Ok(bytes) = b64u_dec(key_b64) else { continue; };
        if let Some(share) = share_keys.get(owner) {
            if bytes.len() == 16 || bytes.len() == 32 {
                let mut k = vec![0u8; bytes.len()];
                k.copy_from_slice(&bytes);
                aes128_ecb_decrypt_in_place(share, &mut k);
                let mut out = [0u8; 32];
                out[..k.len()].copy_from_slice(&k);
                return Some(out);
            }
        }
        if let Some(k) = decrypt_file_key_with_master(&bytes, master) {
            return Some(k);
        }
    }
    if let Ok(bytes) = b64u_dec(raw) {
        return decrypt_file_key_with_master(&bytes, master);
    }
    None
}

pub fn chunk_sizes() -> impl Iterator<Item = u64> {
    let mut size = 128u64 * 1024;
    std::iter::from_fn(move || {
        let out = size;
        if size < 1024 * 1024 {
            size += 128 * 1024;
        }
        Some(out)
    })
}

#[allow(dead_code)]
pub fn chunk_bounds(total: u64) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let mut start = 0u64;
    for size in chunk_sizes() {
        if start >= total {
            break;
        }
        let end = (start + size).min(total);
        out.push((start, end));
        start = end;
    }
    out
}

pub fn aes128_ctr_crypt(key: &[u8; 16], iv: &[u8; 8], start: u64, data: &mut [u8]) {
    let mut nonce = [0u8; 16];
    nonce[..8].copy_from_slice(iv);
    let mut counter = start / 16;
    let mut block_off = (start % 16) as usize;
    let mut pos = 0usize;
    let cipher = Aes128::new(GenericArray::from_slice(key));
    let mut ks = [0u8; 16];
    if block_off != 0 && pos < data.len() {
        nonce[8..16].copy_from_slice(&counter.to_be_bytes());
        ks.copy_from_slice(&nonce);
        cipher.encrypt_block(GenericArray::from_mut_slice(&mut ks));
        while block_off < 16 && pos < data.len() {
            data[pos] ^= ks[block_off];
            pos += 1;
            block_off += 1;
        }
        counter += 1;
    }
    while pos + 16 <= data.len() {
        nonce[8..16].copy_from_slice(&counter.to_be_bytes());
        ks.copy_from_slice(&nonce);
        cipher.encrypt_block(GenericArray::from_mut_slice(&mut ks));
        for i in 0..16 {
            data[pos + i] ^= ks[i];
        }
        pos += 16;
        counter += 1;
    }
    if pos < data.len() {
        nonce[8..16].copy_from_slice(&counter.to_be_bytes());
        ks.copy_from_slice(&nonce);
        cipher.encrypt_block(GenericArray::from_mut_slice(&mut ks));
        let mut i = 0usize;
        while pos < data.len() {
            data[pos] ^= ks[i];
            pos += 1;
            i += 1;
        }
    }
}

/// Incremental full-coverage MEGA condensed MAC. Feeds must be in MEGA chunk sizes
/// (128 KiB, then +128 KiB up to 1 MiB) for the MAC to match MEGA's algorithm.
pub struct CondensedMac {
    aes_key: [u8; 16],
    file_iv: [u8; 16],
    meta_mac: [u8; 16],
}

impl CondensedMac {
    pub fn new(aes_key: &[u8; 16], iv: &[u8; 8]) -> Self {
        let mut file_iv = [0u8; 16];
        file_iv[..8].copy_from_slice(iv);
        file_iv[8..].copy_from_slice(iv);
        Self { aes_key: *aes_key, file_iv, meta_mac: [0u8; 16] }
    }

    pub fn update(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        let mut chunk_mac = self.file_iv;
        for block in chunk.chunks(16) {
            let mut b = [0u8; 16];
            b[..block.len()].copy_from_slice(block);
            for i in 0..16 {
                chunk_mac[i] ^= b[i];
            }
            aes128_ecb_encrypt_block(&self.aes_key, &mut chunk_mac);
        }
        for i in 0..16 {
            self.meta_mac[i] ^= chunk_mac[i];
        }
        aes128_ecb_encrypt_block(&self.aes_key, &mut self.meta_mac);
    }

    pub fn finish(&self) -> [u8; 8] {
        let mut mac = self.meta_mac;
        for i in 0..4 {
            mac[i] ^= mac[i + 4];
            mac[i + 4] = mac[i + 8] ^ mac[i + 12];
        }
        let mut out = [0u8; 8];
        out.copy_from_slice(&mac[..8]);
        out
    }
}

/// Buffers arbitrary-sized reads into MEGA's chunk sizes before feeding `CondensedMac`.
/// Peak memory is bounded by the largest MEGA chunk (1 MiB).
pub struct StreamingMac {
    cond: CondensedMac,
    buf: Vec<u8>,
    chunk_size: usize,
    filled: usize,
}

impl StreamingMac {
    pub fn new(aes_key: &[u8; 16], iv: &[u8; 8]) -> Self {
        Self {
            cond: CondensedMac::new(aes_key, iv),
            buf: vec![0u8; 128 * 1024],
            chunk_size: 128 * 1024,
            filled: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            let take = (self.chunk_size - self.filled).min(data.len());
            self.buf[self.filled..self.filled + take].copy_from_slice(&data[..take]);
            self.filled += take;
            data = &data[take..];
            if self.filled == self.chunk_size {
                self.cond.update(&self.buf[..self.filled]);
                self.filled = 0;
                if self.chunk_size < 1024 * 1024 {
                    self.chunk_size = (self.chunk_size + 128 * 1024).min(1024 * 1024);
                    self.buf.resize(self.chunk_size, 0);
                }
            }
        }
    }

    pub fn finish(mut self) -> [u8; 8] {
        if self.filled > 0 {
            self.cond.update(&self.buf[..self.filled]);
        }
        self.cond.finish()
    }
}

#[allow(dead_code)]
pub fn condensed_mac(aes_key: &[u8; 16], iv: &[u8; 8], data: &[u8]) -> [u8; 8] {
    let mut pos = 0usize;
    let mut cond = CondensedMac::new(aes_key, iv);
    for (_, e) in chunk_bounds(data.len() as u64) {
        let end = (e as usize).min(data.len());
        cond.update(&data[pos..end]);
        pos = end;
    }
    cond.finish()
}

/// MEGA's sparse CRC32 checksum (`c` attribute), computed with bounded memory and
/// sparse reads for large files.
pub fn sparse_checksum<R: Read + Seek>(reader: &mut R, size: u64) -> Result<[u8; 16]> {
    const MAXFULL: u64 = 8192;
    const CRC_SIZE: u64 = 16;
    const BLOCK_SIZE: u64 = CRC_SIZE * 4;
    const BLOCKS: u64 = MAXFULL / (BLOCK_SIZE * 4);

    let mut checksum = [0u8; 16];
    if size <= 16 {
        let mut buf = [0u8; 16];
        let mut read = 0usize;
        while read < 16 {
            let n = reader.read(&mut buf[read..])?;
            if n == 0 {
                break;
            }
            read += n;
        }
        return Ok(buf);
    }
    if size <= MAXFULL {
        let mut buf = vec![0u8; size as usize];
        reader.read_exact(&mut buf)?;
        for i in 0..4usize {
            let begin = i * buf.len() / 4;
            let end = (i + 1) * buf.len() / 4;
            let crc = crc32fast::hash(&buf[begin..end]);
            checksum[i * 4..i * 4 + 4].copy_from_slice(&crc.to_be_bytes());
        }
        return Ok(checksum);
    }

    let mut block = [0u8; BLOCK_SIZE as usize];
    let mut cursor = 0u64;
    for idx in 0..4u64 {
        let mut hasher = crc32fast::Hasher::new();
        for blk in 0..BLOCKS {
            let offset = (size - BLOCK_SIZE) * (idx * BLOCKS + blk) / (4 * BLOCKS - 1);
            let gap = offset - cursor;
            if gap > 0 {
                reader.seek(SeekFrom::Current(gap as i64))?;
            }
            reader.read_exact(&mut block)?;
            hasher.update(&block);
            cursor = offset + BLOCK_SIZE;
        }
        let crc = hasher.finalize();
        let begin = (idx * 4) as usize;
        checksum[begin..begin + 4].copy_from_slice(&crc.to_be_bytes());
    }
    Ok(checksum)
}

/// Serializes a sparse checksum plus the file's mtime into MEGA's `c` attribute format:
/// base64url( checksum(16) || mtime_byte_count(1) || mtime_le_bytes(count) ).
pub fn fingerprint_serialize(checksum: &[u8; 16], modified_at: i64) -> String {
    let mut raw = Vec::with_capacity(25);
    raw.extend_from_slice(checksum);
    let mut value = modified_at.max(0) as u64;
    let mut bytes = Vec::with_capacity(8);
    while value > 0 {
        bytes.push((value & 0xFF) as u8);
        value >>= 8;
    }
    raw.push(bytes.len() as u8);
    raw.extend_from_slice(&bytes);
    b64u_enc(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use num_bigint::BigUint;
    use std::io::Cursor;

    #[test]
    fn b64u_roundtrip() {
        let v = vec![0u8, 1, 2, 3, 250, 255];
        assert_eq!(b64u_dec(&b64u_enc(&v)).unwrap(), v);
    }

    #[test]
    fn ctr_roundtrip() {
        let key = [7u8; 16];
        let iv = [3u8; 8];
        let plain = b"hello world this is a test of ctr mode across blocks".to_vec();
        let mut enc = plain.clone();
        aes128_ctr_crypt(&key, &iv, 0, &mut enc);
        assert_ne!(enc, plain);
        let mut dec = enc.clone();
        aes128_ctr_crypt(&key, &iv, 0, &mut dec);
        assert_eq!(dec, plain);
    }

    #[test]
    fn ctr_offset_roundtrip() {
        let key = [9u8; 16];
        let iv = [1u8; 8];
        let mut whole = vec![0u8; 300000];
        for (i, b) in whole.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        let mut enc = whole.clone();
        aes128_ctr_crypt(&key, &iv, 0, &mut enc);
        let mut mid = enc[131072..200000].to_vec();
        aes128_ctr_crypt(&key, &iv, 131072, &mut mid);
        assert_eq!(mid, whole[131072..200000].to_vec());
    }

    #[test]
    fn streaming_mac_matches_whole_buffer() {
        let key = [11u8; 16];
        let iv = [5u8; 8];
        let mut data = vec![0u8; 2_500_000];
        for (i, b) in data.iter_mut().enumerate() {
            *b = (i % 193) as u8;
        }
        let expected = condensed_mac(&key, &iv, &data);
        let mut stream = StreamingMac::new(&key, &iv);
        for piece in data.chunks(7717) {
            stream.update(piece);
        }
        assert_eq!(stream.finish(), expected);
    }

    #[test]
    fn sparse_checksum_tiny_and_large() {
        let tiny = b"abc".to_vec();
        let mut out = [0u8; 16];
        out[..3].copy_from_slice(&tiny);
        assert_eq!(sparse_checksum(&mut Cursor::new(&tiny), tiny.len() as u64).unwrap(), out);

        let large: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let a = sparse_checksum(&mut Cursor::new(&large), large.len() as u64).unwrap();
        let b = sparse_checksum(&mut Cursor::new(&large), large.len() as u64).unwrap();
        assert_eq!(a, b);
        assert_ne!(a, [0u8; 16]);

        // Independent reference: same sparse 4*32*64-byte sampling pattern.
        let mut expected = [0u8; 16];
        let size = large.len() as u64;
        for idx in 0..4u64 {
            let mut hasher = crc32fast::Hasher::new();
            for blk in 0..32u64 {
                let offset = (size - 64) * (idx * 32 + blk) / 127;
                hasher.update(&large[offset as usize..(offset + 64) as usize]);
            }
            let crc = hasher.finalize();
            expected[(idx * 4) as usize..(idx * 4 + 4) as usize].copy_from_slice(&crc.to_be_bytes());
        }
        assert_eq!(a, expected);
    }

    #[test]
    fn fingerprint_layout() {
        let checksum = [0xABu8; 16];
        let fp = fingerprint_serialize(&checksum, 1_700_000_000);
        let raw = b64u_dec(&fp).unwrap();
        assert_eq!(&raw[..16], &checksum);
        let count = raw[16] as usize;
        assert_eq!(raw.len(), 17 + count);
        let mtime = raw[17..].iter().rev().fold(0u64, |acc, b| (acc << 8) | u64::from(*b));
        assert_eq!(mtime, 1_700_000_000);
    }

    #[test]
    fn rsa_decrypt_small_key() {
        // n=3233, phi=3120, e=17, d=2753, m=65 => c = 65^17 mod 3233 = 2790
        let p = BigUint::from(61u32);
        let q = BigUint::from(53u32);
        let d = BigUint::from(2753u32);
        let key = rsa::RsaPrivateKey { p, q, d };
        let cipher = BigUint::from(2790u32);
        let plain = key.decrypt(&cipher.to_bytes_be()).unwrap();
        assert_eq!(BigUint::from_bytes_be(&plain), BigUint::from(65u32));
    }
}

pub mod rsa {
    use anyhow::{anyhow, Result};
    use num_bigint::BigUint;
    use crate::mega_crypto::mpi_decode;

    #[derive(Clone, Debug)]
    pub struct RsaPrivateKey {
        pub p: BigUint,
        pub q: BigUint,
        pub d: BigUint,
    }

    impl RsaPrivateKey {
        pub fn from_mpi_bytes(data: &[u8]) -> Result<Self> {
            let (p, rest) = mpi_decode(data)?;
            let (q, rest) = mpi_decode(rest)?;
            let (d, _rest) = mpi_decode(rest)?;
            Ok(Self {
                p: BigUint::from_bytes_be(p),
                q: BigUint::from_bytes_be(q),
                d: BigUint::from_bytes_be(d),
            })
        }

        /// Plain RSA `c^d mod (p*q)`. Avoids relying on the convention of MEGA's
        /// fourth MPI (`u`), whose inverse direction is not documented.
        pub fn decrypt(&self, m: &[u8]) -> Result<Vec<u8>> {
            let c = BigUint::from_bytes_be(m);
            let n = &self.p * &self.q;
            if n == BigUint::from(0u8) {
                return Err(anyhow!("invalid RSA private key"));
            }
            Ok(c.modpow(&self.d, &n).to_bytes_be())
        }
    }
}

/// MEGA's HTTP 402 proof-of-work ("hashcash") used when an IP is rate limited.
/// Challenge header: `1:<easiness>:<timestamp>:<base64url(48-byte token)>`.
/// Solution: `X-Hashcash: 1:<token>:<base64url(4-byte nonce)>`, where
/// `u32::from_be_bytes(SHA256(nonce || token.repeat(262144))[0..4]) <= threshold(easiness)`.
pub fn parse_hashcash_challenge(header: &str) -> Option<(u8, String)> {
    let parts: Vec<&str> = header.trim().split(':').collect();
    if parts.len() != 4 || parts[0] != "1" {
        return None;
    }
    let easiness: u8 = parts[1].parse().ok()?;
    let token = parts[3].trim();
    if b64u_dec(token).ok()?.len() != 48 {
        return None;
    }
    Some((easiness, token.to_string()))
}

pub fn hashcash_header(token: &str, solution: &str) -> String {
    format!("1:{token}:{solution}")
}

pub fn hashcash_threshold(easiness: u8) -> u32 {
    let e = easiness as u32;
    (((e & 63) << 1) + 1) << ((e >> 6) * 7 + 3)
}

#[cfg(windows)]
mod cng_sha256 {
    use std::ffi::c_void;
    use std::ptr;

    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptOpenAlgorithmProvider(
            phAlgorithm: *mut *mut c_void,
            pszAlgId: *const u16,
            pszImplementation: *const u16,
            dwFlags: u32,
        ) -> i32;
        fn BCryptCloseAlgorithmProvider(hAlgorithm: *mut c_void, dwFlags: u32) -> i32;
        fn BCryptCreateHash(
            hAlgorithm: *mut c_void,
            phHash: *mut *mut c_void,
            pbHashObject: *mut u8,
            cbHashObject: u32,
            pbSecret: *const u8,
            cbSecret: u32,
            dwFlags: u32,
        ) -> i32;
        fn BCryptHashData(
            hHash: *mut c_void,
            pbInput: *const u8,
            cbInput: u32,
            dwFlags: u32,
        ) -> i32;
        fn BCryptFinishHash(
            hHash: *mut c_void,
            pbOutput: *mut u8,
            cbOutput: u32,
            dwFlags: u32,
        ) -> i32;
        fn BCryptDestroyHash(hHash: *mut c_void) -> i32;
    }

    pub struct HashAlg(*mut c_void);

    impl HashAlg {
        /// Windows CNG SHA-256 uses SHA-NI hardware acceleration, ~5x faster than
        /// the portable software implementation for MEGA's 12 MiB hashcash input.
        pub fn new() -> Option<Self> {
            let alg_id: Vec<u16> = "SHA256\0".encode_utf16().collect();
            let mut handle: *mut c_void = ptr::null_mut();
            let status = unsafe {
                BCryptOpenAlgorithmProvider(&mut handle, alg_id.as_ptr(), ptr::null(), 0)
            };
            if status < 0 || handle.is_null() {
                return None;
            }
            Some(Self(handle))
        }

        pub fn first_word_be(&self, data: &[u8]) -> Option<u32> {
            let mut hash: *mut c_void = ptr::null_mut();
            let mut digest = [0u8; 32];
            unsafe {
                if BCryptCreateHash(self.0, &mut hash, ptr::null_mut(), 0, ptr::null(), 0, 0) < 0 {
                    return None;
                }
                let ok = BCryptHashData(hash, data.as_ptr(), data.len() as u32, 0) >= 0
                    && BCryptFinishHash(hash, digest.as_mut_ptr(), digest.len() as u32, 0) >= 0;
                BCryptDestroyHash(hash);
                if !ok {
                    return None;
                }
            }
            Some(u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]))
        }
    }

    impl Drop for HashAlg {
        fn drop(&mut self) {
            unsafe { BCryptCloseAlgorithmProvider(self.0, 0) };
        }
    }
}

pub fn gencash(token: &str, easiness: u8) -> Option<String> {
    const TOKEN_BYTES: usize = 48;
    const REPEAT: usize = 262_144; // ~12 MiB, matching MEGA's SDK
    const BUF_LEN: usize = 4 + REPEAT * TOKEN_BYTES;

    let token_bin = b64u_dec(token).ok()?;
    if token_bin.len() != TOKEN_BYTES {
        return None;
    }
    let threshold = hashcash_threshold(easiness);
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);
    let mut template = vec![0u8; BUF_LEN];
    let mut filled = TOKEN_BYTES;
    template[4..4 + TOKEN_BYTES].copy_from_slice(&token_bin);
    while filled < REPEAT * TOKEN_BYTES {
        let copy = filled.min(REPEAT * TOKEN_BYTES - filled);
        let dst = 4 + filled;
        template.copy_within(4..4 + copy, dst);
        filled += copy;
    }
    let template = Arc::new(template);
    let stop = Arc::new(AtomicBool::new(false));
    let winner: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let deadline = Instant::now() + Duration::from_secs(60);

    std::thread::scope(|scope| {
        for w in 0..workers {
            let stop = Arc::clone(&stop);
            let winner = Arc::clone(&winner);
            let template = Arc::clone(&template);
            scope.spawn(move || {
                #[cfg(windows)]
                let alg = cng_sha256::HashAlg::new();
                let mut area = (*template).clone();
                let mut nonce: u32 = w as u32;
                let stride = workers as u32;
                loop {
                    if stop.load(Ordering::Relaxed) || Instant::now() >= deadline {
                        break;
                    }
                    let nonce_be = nonce.to_be_bytes();
                    area[..4].copy_from_slice(&nonce_be);
                    #[cfg(windows)]
                    let first = alg.as_ref().and_then(|a| a.first_word_be(&area)).unwrap_or(u32::MAX);
                    #[cfg(not(windows))]
                    let first = {
                        let digest = Sha256::digest(&area);
                        u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]])
                    };
                    if first <= threshold {
                        let mut guard = winner.lock().unwrap();
                        if guard.is_none() {
                            *guard = Some(b64u_enc(&nonce_be));
                            stop.store(true, Ordering::Relaxed);
                        }
                        break;
                    }
                    nonce = nonce.wrapping_add(stride);
                }
            });
        }
    });
    Arc::try_unwrap(winner)
        .ok()
        .and_then(|m| m.into_inner().ok())
        .flatten()
}

#[cfg(test)]
mod hashcash_tests {
    use super::*;

    #[test]
    fn hashcash_challenge_and_solution() {
        let token = "RUvIePV2PNO8ofg8xp1aT5ugBcKSEzwKoLBw9o4E6F_fmn44eC3oMpv388UtFl2K";
        let (easiness, parsed) = parse_hashcash_challenge(&format!("1:192:1798160160:{token}"))
            .expect("valid challenge");
        assert_eq!(easiness, 192);
        assert_eq!(parsed, token);
        assert_eq!(hashcash_threshold(192), 1 << 24);
        assert!(parse_hashcash_challenge("1:192:123:short").is_none());
    }
}
