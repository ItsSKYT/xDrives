use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use chrono::{TimeZone, Utc};
use parking_lot::Mutex;
use russh::client::{self, Handler};
use russh::keys::{load_secret_key, PrivateKeyWithHashAlg};
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, FileType, OpenFlags as SftpFlags};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::Mutex as AsyncMutex;

use crate::error::{AppError, Result};
use crate::models::{ConnectionConfig, SecretBundle};
use crate::vfs::backend::VfsBackend;
use crate::vfs::types::{DirEntry, FileKind, OpenFlags, SetAttr, StatFs, VfsAttr};

pub(crate) struct IgnoreHost;

impl Handler for IgnoreHost {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _server_public_key: &russh::keys::PublicKey,
    ) -> std::result::Result<bool, Self::Error> {
        Ok(true)
    }
}

pub(crate) async fn open_handle(
    cfg: &ConnectionConfig,
    secrets: &SecretBundle,
    inactivity: Option<Duration>,
) -> Result<client::Handle<IgnoreHost>> {
    let host = cfg
        .host
        .clone()
        .ok_or_else(|| AppError::Invalid("SFTP host required".into()))?;
    let port = cfg.port.unwrap_or(22);
    let user = cfg
        .username
        .clone()
        .ok_or_else(|| AppError::Invalid("SFTP username required".into()))?;
    let mut config = client::Config::default();
    config.inactivity_timeout = inactivity;
    let mut handle = client::connect(Arc::new(config), (host.as_str(), port), IgnoreHost)
        .await
        .map_err(|e| AppError::Connection(e.to_string()))?;

    let mut ok = false;
    if let Some(ref key_data) = secrets.private_key {
        let pass = secrets.passphrase.as_deref();
        let tmp = tempfile_key(key_data)?;
        let key = load_secret_key(&tmp, pass)
            .or_else(|_| {
                if let Some(path) = &cfg.extra.private_key_path {
                    load_secret_key(path, pass)
                } else {
                    Err(russh::keys::Error::KeyIsEncrypted)
                }
            })
            .map_err(|e| AppError::Auth(e.to_string()))?;
        let pk = PrivateKeyWithHashAlg::new(Arc::new(key), None);
        ok = handle
            .authenticate_publickey(&user, pk)
            .await
            .map_err(|e| AppError::Auth(e.to_string()))?
            .success();
        let _ = std::fs::remove_file(tmp);
    } else if let Some(path) = &cfg.extra.private_key_path {
        let pass = secrets.passphrase.as_deref();
        let key = load_secret_key(path, pass).map_err(|e| AppError::Auth(e.to_string()))?;
        let pk = PrivateKeyWithHashAlg::new(Arc::new(key), None);
        ok = handle
            .authenticate_publickey(&user, pk)
            .await
            .map_err(|e| AppError::Auth(e.to_string()))?
            .success();
    }
    if !ok {
        let password = secrets
            .password
            .clone()
            .ok_or_else(|| AppError::Auth("password or key required".into()))?;
        ok = handle
            .authenticate_password(&user, password)
            .await
            .map_err(|e| AppError::Auth(e.to_string()))?
            .success();
    }
    if !ok {
        return Err(AppError::Auth("SSH authentication rejected".into()));
    }
    Ok(handle)
}

struct Live {
    _handle: client::Handle<IgnoreHost>,
    sftp: SftpSession,
}

pub struct SftpBackend {
    cfg: ConnectionConfig,
    secrets: SecretBundle,
    live: AsyncMutex<Option<Live>>,
    last_ok: Mutex<bool>,
}

impl SftpBackend {
    pub fn new(cfg: ConnectionConfig, secrets: SecretBundle) -> Self {
        Self {
            cfg,
            secrets,
            live: AsyncMutex::new(None),
            last_ok: Mutex::new(false),
        }
    }

    fn remote(&self, path: &str) -> String {
        crate::vfs::types::join_remote(&self.cfg.remote_path, path)
    }

    async fn session(&self) -> Result<tokio::sync::MutexGuard<'_, Option<Live>>> {
        let g = self.live.lock().await;
        if g.is_some() {
            Ok(g)
        } else {
            drop(g);
            self.connect().await?;
            Ok(self.live.lock().await)
        }
    }

    async fn with_sftp<F, T>(&self, f: F) -> Result<T>
    where
        F: for<'a> FnOnce(&'a SftpSession) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<T>> + Send + 'a>>
            + Send,
        T: Send,
    {
        let g = self.session().await?;
        let live = g.as_ref().ok_or(AppError::NotConnected)?;
        f(&live.sftp).await
    }
}

fn attr_from(meta: &FileAttributes, fallback_dir: bool) -> VfsAttr {
    let perm_raw = meta.permissions.unwrap_or(0);
    let kind = match meta.file_type() {
        FileType::Dir => FileKind::Directory,
        FileType::Symlink => FileKind::Symlink,
        FileType::File | FileType::Other
            if fallback_dir || (perm_raw & 0o170000) == 0o040000 =>
        {
            FileKind::Directory
        }
        FileType::File | FileType::Other => FileKind::File,
    };
    let size = meta.size.unwrap_or(0);
    let mtime = meta
        .mtime
        .and_then(|t| Utc.timestamp_opt(i64::from(t), 0).single())
        .unwrap_or_else(Utc::now);
    let atime = meta
        .atime
        .and_then(|t| Utc.timestamp_opt(i64::from(t), 0).single())
        .unwrap_or(mtime);
    let perm = meta.permissions.unwrap_or(if kind == FileKind::Directory {
        0o755
    } else {
        0o644
    }) as u16
        & 0o7777;
    VfsAttr {
        ino: 0,
        kind,
        size,
        blocks: size.div_ceil(512),
        atime,
        mtime,
        ctime: mtime,
        crtime: mtime,
        perm,
        nlink: if kind == FileKind::Directory { 2 } else { 1 },
        uid: meta.uid.unwrap_or(0),
        gid: meta.gid.unwrap_or(0),
    }
}

#[async_trait]
impl VfsBackend for SftpBackend {
    fn name(&self) -> &str {
        "sftp"
    }

    async fn connect(&self) -> Result<()> {
        let handle = open_handle(&self.cfg, &self.secrets, Some(Duration::from_secs(120))).await?;
        let channel = handle
            .channel_open_session()
            .await
            .map_err(|e| AppError::Connection(e.to_string()))?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|e| AppError::Connection(e.to_string()))?;
        let sftp = SftpSession::new(channel.into_stream())
            .await
            .map_err(|e| AppError::Connection(e.to_string()))?;
        *self.live.lock().await = Some(Live {
            _handle: handle,
            sftp,
        });
        *self.last_ok.lock() = true;
        Ok(())
    }

    async fn disconnect(&self) -> Result<()> {
        if let Some(live) = self.live.lock().await.take() {
            let _ = live.sftp.close().await;
        }
        *self.last_ok.lock() = false;
        Ok(())
    }

    async fn is_connected(&self) -> bool {
        self.live.lock().await.is_some()
    }

    async fn keepalive(&self) -> Result<()> {
        let path = self.remote("/");
        self.with_sftp(|s| {
            Box::pin(async move {
                s.metadata(path)
                    .await
                    .map(|_| ())
                    .map_err(|e| AppError::Connection(e.to_string()))
            })
        })
        .await
    }

    async fn getattr(&self, path: &str) -> Result<VfsAttr> {
        let remote = self.remote(path);
        self.with_sftp(|s| {
            Box::pin(async move {
                let meta = s
                    .metadata(&remote)
                    .await
                    .map_err(|e| map_sftp(e, &remote))?;
                Ok(attr_from(&meta, remote.ends_with('/')))
            })
        })
        .await
    }

    async fn setattr(&self, path: &str, attr: SetAttr) -> Result<VfsAttr> {
        if let Some(size) = attr.size {
            self.truncate(path, size).await?;
        }
        self.getattr(path).await
    }

    async fn readdir(&self, path: &str) -> Result<Vec<DirEntry>> {
        let remote = self.remote(path);
        self.with_sftp(|s| {
            Box::pin(async move {
                let mut out = Vec::new();
                let dir = s
                    .read_dir(&remote)
                    .await
                    .map_err(|e| map_sftp(e, &remote))?;
                for entry in dir {
                    let name = entry.file_name();
                    if name == "." || name == ".." {
                        continue;
                    }
                    let meta = entry.metadata();
                    out.push(DirEntry {
                        name,
                        attr: attr_from(&meta, false),
                    });
                }
                Ok(out)
            })
        })
        .await
    }

    async fn mkdir(&self, path: &str) -> Result<VfsAttr> {
        let remote = self.remote(path);
        self.with_sftp(|s| {
            Box::pin(async move {
                s.create_dir(&remote)
                    .await
                    .map_err(|e| map_sftp(e, &remote))?;
                let meta = s
                    .metadata(&remote)
                    .await
                    .map_err(|e| map_sftp(e, &remote))?;
                Ok(attr_from(&meta, true))
            })
        })
        .await
    }

    async fn create(&self, path: &str, flags: OpenFlags) -> Result<VfsAttr> {
        let remote = self.remote(path);
        self.with_sftp(|s| {
            Box::pin(async move {
                let mut sf = SftpFlags::CREATE | SftpFlags::WRITE | SftpFlags::READ;
                if flags.truncate {
                    sf |= SftpFlags::TRUNCATE;
                }
                if flags.exclusive {
                    sf |= SftpFlags::EXCLUDE;
                }
                let file = s
                    .open_with_flags(&remote, sf)
                    .await
                    .map_err(|e| map_sftp(e, &remote))?;
                drop(file);
                let meta = s
                    .metadata(&remote)
                    .await
                    .map_err(|e| map_sftp(e, &remote))?;
                Ok(attr_from(&meta, false))
            })
        })
        .await
    }

    async fn unlink(&self, path: &str) -> Result<()> {
        let remote = self.remote(path);
        self.with_sftp(|s| {
            Box::pin(async move {
                s.remove_file(&remote)
                    .await
                    .map_err(|e| map_sftp(e, &remote))
            })
        })
        .await
    }

    async fn rmdir(&self, path: &str) -> Result<()> {
        let remote = self.remote(path);
        self.with_sftp(|s| {
            Box::pin(async move {
                s.remove_dir(&remote)
                    .await
                    .map_err(|e| map_sftp(e, &remote))
            })
        })
        .await
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        let a = self.remote(from);
        let b = self.remote(to);
        self.with_sftp(|s| {
            Box::pin(async move {
                s.rename(&a, &b).await.map_err(|e| map_sftp(e, &a))
            })
        })
        .await
    }

    async fn read(&self, path: &str, offset: u64, size: u32) -> Result<Bytes> {
        let remote = self.remote(path);
        self.with_sftp(|s| {
            Box::pin(async move {
                let mut file = s.open(&remote).await.map_err(|e| map_sftp(e, &remote))?;
                file.seek(std::io::SeekFrom::Start(offset))
                    .await
                    .map_err(AppError::from)?;
                let mut buf = vec![0u8; size as usize];
                let n = file.read(&mut buf).await.map_err(AppError::from)?;
                buf.truncate(n);
                Ok(Bytes::from(buf))
            })
        })
        .await
    }

    async fn write(&self, path: &str, offset: u64, data: &[u8]) -> Result<u32> {
        let remote = self.remote(path);
        let owned = data.to_vec();
        self.with_sftp(|s| {
            Box::pin(async move {
                let mut file = s
                    .open_with_flags(&remote, SftpFlags::WRITE | SftpFlags::CREATE | SftpFlags::READ)
                    .await
                    .map_err(|e| map_sftp(e, &remote))?;
                file.seek(std::io::SeekFrom::Start(offset))
                    .await
                    .map_err(AppError::from)?;
                file.write_all(&owned).await.map_err(AppError::from)?;
                file.flush().await.map_err(AppError::from)?;
                Ok(owned.len() as u32)
            })
        })
        .await
    }

    async fn truncate(&self, path: &str, size: u64) -> Result<()> {
        let remote = self.remote(path);
        self.with_sftp(|s| {
            Box::pin(async move {
                let mut attrs = FileAttributes::default();
                attrs.size = Some(size);
                s.set_metadata(&remote, attrs)
                    .await
                    .map_err(|e| map_sftp(e, &remote))
            })
        })
        .await
    }

    async fn statfs(&self) -> Result<StatFs> {
        let remote = self.remote("/");
        match self
            .with_sftp(|s| {
                Box::pin(async move {
                    s.fs_info(&remote)
                        .await
                        .map_err(|e| AppError::msg(e.to_string()))
                })
            })
            .await
        {
            Ok(Some(info)) => {
                let unit = [info.fragment_size, info.block_size]
                    .into_iter()
                    .find(|n| *n > 0)
                    .unwrap_or(4096);
                let bsize = u32::try_from(unit).unwrap_or(4096).max(1);
                Ok(StatFs {
                    blocks: info.blocks,
                    bfree: info.blocks_free,
                    bavail: info.blocks_avail,
                    files: info.inodes,
                    ffree: info.inodes_free,
                    bsize,
                    namelen: 255,
                })
            }
            _ => Ok(StatFs {
                blocks: 0,
                bfree: 0,
                bavail: 0,
                files: 0,
                ffree: 0,
                bsize: 4096,
                namelen: 255,
            }),
        }
    }
}

fn map_sftp(err: russh_sftp::client::error::Error, path: &str) -> AppError {
    let s = err.to_string();
    let low = s.to_ascii_lowercase();
    if low.contains("no such") || low.contains("not found") || low.contains("noent") {
        AppError::NotFound(path.into())
    } else if low.contains("permission") || low.contains("denied") {
        AppError::PermissionDenied(path.into())
    } else if low.contains("exist") {
        AppError::AlreadyExists(path.into())
    } else {
        AppError::Message(s)
    }
}

fn tempfile_key(pem: &str) -> Result<std::path::PathBuf> {
    let dir = std::env::temp_dir();
    let path = dir.join(format!("xdrives-{}.pem", uuid::Uuid::new_v4()));
    std::fs::write(&path, pem)?;
    Ok(path)
}
