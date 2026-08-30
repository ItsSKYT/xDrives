use keyring::Entry;
use uuid::Uuid;

use crate::error::{AppError, Result};
use crate::models::SecretBundle;

const SERVICE: &str = "dev.xdrives.app";

fn entry(id: Uuid) -> Result<Entry> {
    Entry::new(SERVICE, &id.to_string()).map_err(|e| AppError::Keyring(e.to_string()))
}

pub fn store_secrets(id: Uuid, secrets: &SecretBundle) -> Result<()> {
    let json = serde_json::to_string(secrets)?;
    entry(id)?
        .set_password(&json)
        .map_err(|e| AppError::Keyring(e.to_string()))
}

pub fn load_secrets(id: Uuid) -> Result<SecretBundle> {
    match entry(id)?.get_password() {
        Ok(json) => {
            let bundle: SecretBundle = serde_json::from_str(&json)?;
            Ok(bundle)
        }
        Err(keyring::Error::NoEntry) => Ok(SecretBundle::default()),
        Err(err) => Err(AppError::Keyring(err.to_string())),
    }
}

pub fn delete_secrets(id: Uuid) -> Result<()> {
    match entry(id)?.delete_credential() {
        Ok(()) => Ok(()),
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(err) => Err(AppError::Keyring(err.to_string())),
    }
}

pub fn store_app_secret(account: &str, value: &str) -> Result<()> {
    Entry::new(SERVICE, account)
        .map_err(|e| AppError::Keyring(e.to_string()))?
        .set_password(value)
        .map_err(|e| AppError::Keyring(e.to_string()))
}

pub fn load_app_secret(account: &str) -> Result<Option<String>> {
    match Entry::new(SERVICE, account)
        .map_err(|e| AppError::Keyring(e.to_string()))?
        .get_password()
    {
        Ok(v) => Ok(Some(v)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(AppError::Keyring(err.to_string())),
    }
}
