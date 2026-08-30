use std::fs;
use std::sync::Mutex;

use crate::error::Result;
use crate::models::{ConnectionConfig, StoredConfig};
use crate::security::crypto::{
    config_path, decrypt_bytes, encrypt_bytes, machine_key, read_all, write_atomic,
};

pub struct ConfigStore {
    inner: Mutex<StoredConfig>,
}

impl ConfigStore {
    pub fn load() -> Result<Self> {
        let path = config_path()?;
        let cfg = if path.exists() {
            let blob = read_all(&path)?;
            if looks_like_json(&blob) {
                serde_json::from_slice(&blob)?
            } else {
                let key = machine_key()?;
                let plain = decrypt_bytes(&blob, &key)?;
                serde_json::from_slice(&plain)?
            }
        } else {
            StoredConfig::default()
        };
        Ok(Self {
            inner: Mutex::new(cfg),
        })
    }

    pub fn get(&self) -> StoredConfig {
        self.inner.lock().expect("config lock").clone()
    }

    pub fn save(&self) -> Result<()> {
        let cfg = self.get();
        let json = serde_json::to_vec_pretty(&cfg)?;
        let key = machine_key()?;
        let blob = encrypt_bytes(&json, &key)?;
        write_atomic(&config_path()?, &blob)
    }

    pub fn update<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut StoredConfig) -> Result<T>,
    {
        let result = {
            let mut g = self.inner.lock().expect("config lock");
            f(&mut g)?
        };
        self.save()?;
        Ok(result)
    }

    pub fn upsert_connection(&self, conn: ConnectionConfig) -> Result<ConnectionConfig> {
        self.update(|cfg| {
            if let Some(existing) = cfg.connections.iter_mut().find(|c| c.id == conn.id) {
                *existing = conn.clone();
            } else {
                cfg.connections.push(conn.clone());
            }
            Ok(conn)
        })
    }

    pub fn remove_connection(&self, id: uuid::Uuid) -> Result<bool> {
        self.update(|cfg| {
            let before = cfg.connections.len();
            cfg.connections.retain(|c| c.id != id);
            Ok(cfg.connections.len() != before)
        })
    }

    pub fn connection(&self, id: uuid::Uuid) -> Option<ConnectionConfig> {
        self.get().connections.into_iter().find(|c| c.id == id)
    }

    pub fn export_plain_backup(&self, dest: &std::path::Path) -> Result<()> {
        let json = serde_json::to_vec_pretty(&self.get())?;
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(dest, json)?;
        Ok(())
    }
}

fn looks_like_json(blob: &[u8]) -> bool {
    let trimmed = blob.iter().skip_while(|b| b.is_ascii_whitespace());
    matches!(trimmed.clone().next(), Some(b'{') | Some(b'['))
}
