use base64::Engine;

const ENTROPY: &[u8] = b"MegaSyncUnlocked-v1";

#[cfg(windows)]
fn blob(data: &[u8]) -> windows::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB {
    windows::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    }
}

#[cfg(windows)]
fn from_blob(blob: &windows::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB) -> Vec<u8> {
    if blob.pbData.is_null() {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(blob.pbData, blob.cbData as usize).to_vec() }
    }
}

#[cfg(windows)]
fn protect_bytes(data: &[u8]) -> Result<Vec<u8>, String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN,
    };

    unsafe {
        let input = blob(data);
        let entropy = blob(ENTROPY);
        let mut output = CRYPT_INTEGER_BLOB::default();
        CryptProtectData(
            &input,
            PCWSTR::null(),
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("DPAPI protect failed: {}", e))?;
        let bytes = from_blob(&output);
        if !output.pbData.is_null() {
            let _ = LocalFree(HLOCAL(output.pbData.cast()));
        }
        Ok(bytes)
    }
}

#[cfg(windows)]
fn unprotect_bytes(data: &[u8]) -> Result<Vec<u8>, String> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN,
    };

    unsafe {
        let input = blob(data);
        let entropy = blob(ENTROPY);
        let mut output = CRYPT_INTEGER_BLOB::default();
        CryptUnprotectData(
            &input,
            None,
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("DPAPI unprotect failed: {}", e))?;
        let bytes = from_blob(&output);
        if !output.pbData.is_null() {
            let _ = LocalFree(HLOCAL(output.pbData.cast()));
        }
        Ok(bytes)
    }
}

#[cfg(not(windows))]
fn protect_bytes(data: &[u8]) -> Result<Vec<u8>, String> {
    Ok(data.iter().zip(ENTROPY.iter().cycle()).map(|(b, k)| b ^ k).collect())
}

#[cfg(not(windows))]
fn unprotect_bytes(data: &[u8]) -> Result<Vec<u8>, String> {
    Ok(data.iter().zip(ENTROPY.iter().cycle()).map(|(b, k)| b ^ k).collect())
}

pub fn protect_string(value: &str) -> Result<String, String> {
    let blob = protect_bytes(value.as_bytes())?;
    Ok(base64::engine::general_purpose::STANDARD.encode(blob))
}

pub fn unprotect_string(value: &str) -> Result<String, String> {
    let blob = base64::engine::general_purpose::STANDARD
        .decode(value)
        .map_err(|e| format!("Invalid saved secret: {}", e))?;
    String::from_utf8(unprotect_bytes(&blob)?).map_err(|e| format!("Invalid saved secret: {}", e))
}
