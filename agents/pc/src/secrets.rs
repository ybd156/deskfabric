//! Device-token storage protected with Windows DPAPI (`CryptProtectData`, CurrentUser
//! scope). The ciphertext is only readable by the same Windows user on the same machine.

use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

const MAGIC: &[u8; 8] = b"RDPCDP01";
const MAX_TOKEN_BYTES: usize = 4096;

fn empty_blob() -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    }
}

fn blob_of(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr() as *mut u8,
    }
}

fn protect_bytes(plain: &[u8]) -> Result<Vec<u8>, String> {
    unsafe {
        let input = blob_of(plain);
        let mut output = empty_blob();
        CryptProtectData(
            &input,
            PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("CryptProtectData failed: {e}"))?;
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(output.pbData as *mut core::ffi::c_void)));
        Ok(bytes)
    }
}

fn unprotect_bytes(cipher: &[u8]) -> Result<Vec<u8>, String> {
    unsafe {
        let input = blob_of(cipher);
        let mut output = empty_blob();
        CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut output)
            .map_err(|e| format!("CryptUnprotectData failed: {e}"))?;
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(output.pbData as *mut core::ffi::c_void)));
        Ok(bytes)
    }
}

/// Encrypt `token` and write `MAGIC || dpapi_blob` to `path` (creating parent dirs).
pub fn save_token(path: &Path, token: &str) -> Result<(), String> {
    if token.is_empty() {
        return Err("refusing to save an empty token".into());
    }
    if token.len() > MAX_TOKEN_BYTES {
        return Err("token too large".into());
    }
    let blob = protect_bytes(token.as_bytes())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let mut file_bytes = Vec::with_capacity(MAGIC.len() + blob.len());
    file_bytes.extend_from_slice(MAGIC);
    file_bytes.extend_from_slice(&blob);
    std::fs::write(path, file_bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Load and decrypt the stored token. `Ok(None)` when the file does not exist.
pub fn load_token(path: &Path) -> Result<Option<String>, String> {
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    if data.len() <= MAGIC.len() || &data[..MAGIC.len()] != MAGIC {
        return Err(format!(
            "token file {} is not a DPAPI token (bad header)",
            path.display()
        ));
    }
    let plain = unprotect_bytes(&data[MAGIC.len()..])?;
    let token = String::from_utf8(plain).map_err(|_| "decrypted token is not UTF-8".to_string())?;
    if token.is_empty() {
        return Err("decrypted token is empty".into());
    }
    Ok(Some(token))
}

/// Remove the stored token; missing file is fine.
pub fn delete_token(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot remove {}: {e}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_roundtrip_and_no_plaintext() {
        let dir = std::env::temp_dir().join(format!("rd-pc-agent-test-dpapi-{}", std::process::id()));
        let path = dir.join("token.dpapi");
        let _ = std::fs::remove_file(&path);
        assert_eq!(load_token(&path).unwrap(), None);

        let token = "rdt_TestToken_0123456789abcdef";
        save_token(&path, token).unwrap();
        let raw = std::fs::read(&path).unwrap();
        assert_eq!(&raw[..8], MAGIC);
        assert!(
            !raw.windows(token.len()).any(|w| w == token.as_bytes()),
            "plaintext token leaked into the token file"
        );
        assert_eq!(load_token(&path).unwrap().as_deref(), Some(token));

        delete_token(&path).unwrap();
        delete_token(&path).unwrap(); // idempotent
        assert_eq!(load_token(&path).unwrap(), None);

        // Corrupt header is rejected.
        std::fs::write(&path, b"NOTMAGICxxxx").unwrap();
        assert!(load_token(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_token_rejected() {
        let path = std::env::temp_dir().join("rd-pc-agent-never-written.dpapi");
        assert!(save_token(&path, "").is_err());
    }
}
