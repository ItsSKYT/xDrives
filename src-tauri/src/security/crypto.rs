use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use directories::ProjectDirs;
use hkdf::Hkdf;
use rand::RngCore;
use sha2::Sha256;
use zeroize::Zeroize;

use crate::error::{AppError, Result};

const MAGIC: &[u8; 8] = b"xDrives1";
const NONCE_LEN: usize = 12;
const SALT_LEN: usize = 16;

pub fn data_dir() -> Result<PathBuf> {
    let dirs = ProjectDirs::from("dev", "xDrives", "xDrives")
        .ok_or_else(|| AppError::msg("cannot resolve data directory"))?;
    let path = dirs.data_dir().to_path_buf();
    fs::create_dir_all(&path)?;
    Ok(path)
}

pub fn config_path() -> Result<PathBuf> {
    Ok(data_dir()?.join("config.json.enc"))
}

pub fn cache_root() -> Result<PathBuf> {
    let path = data_dir()?.join("chunk-cache");
    fs::create_dir_all(&path)?;
    Ok(path)
}

pub fn machine_key() -> Result<[u8; 32]> {
    let host = hostname::get()
        .map(|h| h.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "unknown-host".into());
    let user = whoami::username();
    let mut seed = format!("xdrives|{host}|{user}");
    let hk = Hkdf::<Sha256>::new(Some(b"xdrives-config-v1"), seed.as_bytes());
    let mut out = [0u8; 32];
    hk.expand(b"config-key", &mut out)
        .map_err(|_| AppError::Crypto("hkdf expand failed".into()))?;
    seed.zeroize();
    Ok(out)
}

pub fn encrypt_bytes(plaintext: &[u8], key_bytes: &[u8; 32]) -> Result<Vec<u8>> {
    let key = Key::<Aes256Gcm>::from_slice(key_bytes);
    let cipher = Aes256Gcm::new(key);
    let mut salt = [0u8; SALT_LEN];
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rand::thread_rng().fill_bytes(&mut salt);
    rand::thread_rng().fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(nonce, plaintext)
        .map_err(|e| AppError::Crypto(e.to_string()))?;
    let mut out = Vec::with_capacity(MAGIC.len() + SALT_LEN + NONCE_LEN + ciphertext.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

pub fn decrypt_bytes(blob: &[u8], key_bytes: &[u8; 32]) -> Result<Vec<u8>> {
    if blob.len() < MAGIC.len() + SALT_LEN + NONCE_LEN + 16 {
        return Err(AppError::Crypto("ciphertext too short".into()));
    }
    if &blob[..MAGIC.len()] != MAGIC {
        return Err(AppError::Crypto("invalid config magic".into()));
    }
    let nonce_start = MAGIC.len() + SALT_LEN;
    let nonce_end = nonce_start + NONCE_LEN;
    let nonce = Nonce::from_slice(&blob[nonce_start..nonce_end]);
    let key = Key::<Aes256Gcm>::from_slice(key_bytes);
    let cipher = Aes256Gcm::new(key);
    cipher
        .decrypt(nonce, &blob[nonce_end..])
        .map_err(|e| AppError::Crypto(e.to_string()))
}

pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    fs::rename(tmp, path)?;
    Ok(())
}

pub fn read_all(path: &Path) -> Result<Vec<u8>> {
    let mut f = fs::File::open(path)?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_encrypt() {
        let key = machine_key().unwrap_or([7u8; 32]);
        let msg = b"{\"ok\":true}";
        let enc = encrypt_bytes(msg, &key).unwrap();
        let dec = decrypt_bytes(&enc, &key).unwrap();
        assert_eq!(dec, msg);
        assert!(decrypt_bytes(&enc[..10], &key).is_err());
    }
}
