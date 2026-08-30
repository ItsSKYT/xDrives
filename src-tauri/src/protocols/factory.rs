use std::sync::Arc;
use std::time::Duration;

use crate::error::{AppError, Result};
use crate::models::{ConnectionConfig, Protocol, SecretBundle, TestConnectionResult};
use crate::security::crypto::cache_root;
use crate::vfs::backend::BackendHandle;
use crate::vfs::cache::SmartCache;
use crate::vfs::CachedBackend;

use super::dropbox::DropboxBackend;
use super::ftp::FtpBackend;
use super::gdrive::GDriveBackend;
use super::onedrive::OneDriveBackend;
use super::s3::S3Backend;
use super::sftp::SftpBackend;
use super::smb::SmbBackend;
use super::webdav::WebDavBackend;

pub fn build_raw(cfg: &ConnectionConfig, secrets: SecretBundle) -> Result<BackendHandle> {
    let backend: BackendHandle = match cfg.protocol {
        Protocol::Sftp => Arc::new(SftpBackend::new(cfg.clone(), secrets)),
        Protocol::Webdav => Arc::new(WebDavBackend::new(cfg.clone(), secrets)?),
        Protocol::Ftp | Protocol::Ftps => Arc::new(FtpBackend::new(cfg.clone(), secrets)),
        Protocol::Smb => Arc::new(SmbBackend::new(cfg.clone(), secrets)),
        Protocol::S3 => Arc::new(S3Backend::new(cfg.clone(), secrets)?),
        Protocol::GoogleDrive => Arc::new(GDriveBackend::new(cfg.clone(), secrets)?),
        Protocol::OneDrive => Arc::new(OneDriveBackend::new(cfg.clone(), secrets)?),
        Protocol::Dropbox => Arc::new(DropboxBackend::new(cfg.clone(), secrets)?),
    };
    Ok(backend)
}

pub fn build_cached(
    cfg: &ConnectionConfig,
    secrets: SecretBundle,
    keepalive_secs: u64,
    max_backoff: u64,
    default_cache_mb: u64,
) -> Result<Arc<CachedBackend>> {
    let raw = build_raw(cfg, secrets)?;
    let cache_dir = cache_root()?.join(cfg.id.to_string());
    let max_bytes = cfg
        .extra
        .cache_size_mb
        .unwrap_or(default_cache_mb)
        .saturating_mul(1024 * 1024)
        .max(1024 * 1024);
    let ttl = Duration::from_millis(cfg.extra.cache_ttl_ms.unwrap_or(2000));
    let cache = SmartCache::new(cache_dir, max_bytes, ttl)?;
    Ok(CachedBackend::wrap(
        raw,
        cache,
        cfg.clone(),
        keepalive_secs,
        max_backoff,
    ))
}

pub async fn test_connection(
    cfg: &ConnectionConfig,
    secrets: SecretBundle,
) -> Result<TestConnectionResult> {
    let started = std::time::Instant::now();
    let raw = build_raw(cfg, secrets)?;
    raw.connect().await?;
    let listing = match raw.readdir("/").await {
        Ok(entries) => entries.into_iter().take(12).map(|e| e.name).collect(),
        Err(_) => Vec::new(),
    };
    let _ = raw.disconnect().await;
    Ok(TestConnectionResult {
        ok: true,
        message: "Connection succeeded".into(),
        latency_ms: started.elapsed().as_millis(),
        listing,
    })
}

pub fn map_test_err(err: AppError) -> TestConnectionResult {
    TestConnectionResult {
        ok: false,
        message: err.to_string(),
        latency_ms: 0,
        listing: Vec::new(),
    }
}
