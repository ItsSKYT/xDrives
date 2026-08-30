use std::net::ToSocketAddrs;

use async_std::io::{Cursor, ReadExt};
use async_trait::async_trait;
use bytes::Bytes;
use chrono::Utc;
use suppaftp::async_native_tls::TlsConnector;
use suppaftp::list::File as FtpListFile;
use suppaftp::types::FileType;
use suppaftp::{AsyncFtpStream, AsyncNativeTlsConnector, AsyncNativeTlsFtpStream};
use tokio::sync::Mutex;

use crate::error::{AppError, Result};
use crate::models::{ConnectionConfig, Protocol, SecretBundle};
use crate::vfs::backend::VfsBackend;
use crate::vfs::types::{
    normalize_path, path_name, DirEntry, FileKind, OpenFlags, SetAttr, StatFs, VfsAttr,
};

enum LiveFtp {
    Plain(AsyncFtpStream),
    Tls(AsyncNativeTlsFtpStream),
}

impl LiveFtp {
    async fn login(&mut self, user: &str, pass: &str) -> Result<()> {
        match self {
            Self::Plain(s) => s.login(user, pass).await,
            Self::Tls(s) => s.login(user, pass).await,
        }
        .map_err(|e| AppError::Auth(e.to_string()))
    }

    async fn transfer_type(&mut self, kind: FileType) -> Result<()> {
        match self {
            Self::Plain(s) => s.transfer_type(kind).await,
            Self::Tls(s) => s.transfer_type(kind).await,
        }
        .map_err(|e| AppError::Connection(e.to_string()))
    }

    async fn quit(&mut self) {
        match self {
            Self::Plain(s) => {
                let _ = s.quit().await;
            }
            Self::Tls(s) => {
                let _ = s.quit().await;
            }
        }
    }

    async fn noop(&mut self) -> Result<()> {
        match self {
            Self::Plain(s) => s.noop().await,
            Self::Tls(s) => s.noop().await,
        }
        .map_err(|e| AppError::Connection(e.to_string()))
    }

    async fn mkdir(&mut self, path: &str) -> Result<()> {
        match self {
            Self::Plain(s) => s.mkdir(path).await,
            Self::Tls(s) => s.mkdir(path).await,
        }
        .map_err(|e| AppError::Message(e.to_string()))
    }

    async fn rm(&mut self, path: &str) -> Result<()> {
        match self {
            Self::Plain(s) => s.rm(path).await,
            Self::Tls(s) => s.rm(path).await,
        }
        .map_err(|e| AppError::Message(e.to_string()))
    }

    async fn rmdir(&mut self, path: &str) -> Result<()> {
        match self {
            Self::Plain(s) => s.rmdir(path).await,
            Self::Tls(s) => s.rmdir(path).await,
        }
        .map_err(|e| AppError::Message(e.to_string()))
    }

    async fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        match self {
            Self::Plain(s) => s.rename(from, to).await,
            Self::Tls(s) => s.rename(from, to).await,
        }
        .map_err(|e| AppError::Message(e.to_string()))
    }

    async fn cwd(&mut self, path: &str) -> Result<()> {
        match self {
            Self::Plain(s) => s.cwd(path).await,
            Self::Tls(s) => s.cwd(path).await,
        }
        .map_err(|e| AppError::NotFound(e.to_string()))
    }

    async fn list(&mut self) -> Result<Vec<String>> {
        match self {
            Self::Plain(s) => s.list(None).await,
            Self::Tls(s) => s.list(None).await,
        }
        .map_err(|e| AppError::Message(e.to_string()))
    }

    async fn retr(&mut self, path: &str, offset: u64) -> Result<Vec<u8>> {
        if offset > 0 {
            match self {
                Self::Plain(s) => s.resume_transfer(offset as usize).await,
                Self::Tls(s) => s.resume_transfer(offset as usize).await,
            }
            .map_err(|e| AppError::Message(e.to_string()))?;
        }
        let mut buf = Vec::new();
        match self {
            Self::Plain(s) => {
                let mut stream = s
                    .retr_as_stream(path)
                    .await
                    .map_err(|e| AppError::Message(e.to_string()))?;
                stream
                    .read_to_end(&mut buf)
                    .await
                    .map_err(|e| AppError::Message(e.to_string()))?;
                let _ = s.finalize_retr_stream(stream).await;
            }
            Self::Tls(s) => {
                let mut stream = s
                    .retr_as_stream(path)
                    .await
                    .map_err(|e| AppError::Message(e.to_string()))?;
                stream
                    .read_to_end(&mut buf)
                    .await
                    .map_err(|e| AppError::Message(e.to_string()))?;
                let _ = s.finalize_retr_stream(stream).await;
            }
        }
        Ok(buf)
    }

    async fn put(&mut self, path: &str, data: Vec<u8>) -> Result<()> {
        let mut cursor = Cursor::new(data);
        match self {
            Self::Plain(s) => s.put_file(path, &mut cursor).await,
            Self::Tls(s) => s.put_file(path, &mut cursor).await,
        }
        .map(|_| ())
        .map_err(|e| AppError::Message(e.to_string()))
    }
}

pub struct FtpBackend {
    cfg: ConnectionConfig,
    secrets: SecretBundle,
    ftps: bool,
    stream: Mutex<Option<LiveFtp>>,
}

impl FtpBackend {
    pub fn new(cfg: ConnectionConfig, secrets: SecretBundle) -> Self {
        let ftps = cfg.protocol == Protocol::Ftps;
        Self {
            cfg,
            secrets,
            ftps,
            stream: Mutex::new(None),
        }
    }

    fn remote(&self, path: &str) -> String {
        let base = normalize_path(&self.cfg.remote_path);
        let rel = normalize_path(path);
        if base == "/" {
            rel
        } else if rel == "/" {
            base
        } else {
            format!("{base}{rel}")
        }
    }

    async fn connect_stream(&self) -> Result<LiveFtp> {
        let host = self
            .cfg
            .host
            .clone()
            .ok_or_else(|| AppError::Invalid("FTP host required".into()))?;
        let port = self.cfg.port.unwrap_or(21);
        let addr = (host.as_str(), port)
            .to_socket_addrs()
            .map_err(|e| AppError::Connection(e.to_string()))?
            .next()
            .ok_or_else(|| AppError::Connection("DNS failed".into()))?;
        let mut live = if self.ftps {
            let tls = TlsConnector::new();
            let stream = AsyncNativeTlsFtpStream::connect(addr)
                .await
                .map_err(|e| AppError::Connection(e.to_string()))?;
            let secured = stream
                .into_secure(AsyncNativeTlsConnector::from(tls), &host)
                .await
                .map_err(|e| AppError::Connection(e.to_string()))?;
            LiveFtp::Tls(secured)
        } else {
            let plain = AsyncFtpStream::connect(addr)
                .await
                .map_err(|e| AppError::Connection(e.to_string()))?;
            LiveFtp::Plain(plain)
        };
        let user = self.cfg.username.clone().unwrap_or_else(|| "anonymous".into());
        let pass = self
            .secrets
            .password
            .clone()
            .unwrap_or_else(|| "anonymous@".into());
        live.login(&user, &pass).await?;
        live.transfer_type(FileType::Binary).await?;
        Ok(live)
    }

    async fn with_stream<F, T>(&self, f: F) -> Result<T>
    where
        F: for<'a> FnOnce(
                &'a mut LiveFtp,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<T>> + Send + 'a>>
            + Send,
        T: Send,
    {
        let mut g = self.stream.lock().await;
        if g.is_none() {
            *g = Some(self.connect_stream().await?);
        }
        let stream = g.as_mut().unwrap();
        match f(stream).await {
            Ok(v) => Ok(v),
            Err(err) => {
                *g = None;
                Err(err)
            }
        }
    }
}

fn datetime_utc(t: std::time::SystemTime) -> chrono::DateTime<Utc> {
    chrono::DateTime::<Utc>::from(t)
}

#[async_trait]
impl VfsBackend for FtpBackend {
    fn name(&self) -> &str {
        if self.ftps {
            "ftps"
        } else {
            "ftp"
        }
    }

    async fn connect(&self) -> Result<()> {
        let s = self.connect_stream().await?;
        *self.stream.lock().await = Some(s);
        Ok(())
    }

    async fn disconnect(&self) -> Result<()> {
        if let Some(mut s) = self.stream.lock().await.take() {
            s.quit().await;
        }
        Ok(())
    }

    async fn is_connected(&self) -> bool {
        self.stream.lock().await.is_some()
    }

    async fn keepalive(&self) -> Result<()> {
        self.with_stream(|s| Box::pin(async move { s.noop().await }))
            .await
    }

    async fn getattr(&self, path: &str) -> Result<VfsAttr> {
        let remote = self.remote(path);
        if remote == "/" {
            return Ok(VfsAttr::dir());
        }
        let parent = crate::vfs::types::path_parent(&remote);
        let name = path_name(&remote).to_string();
        let entries = self.readdir_remote(&parent).await?;
        entries
            .into_iter()
            .find(|e| e.name == name)
            .map(|e| e.attr)
            .ok_or_else(|| AppError::NotFound(remote))
    }

    async fn setattr(&self, path: &str, attr: SetAttr) -> Result<VfsAttr> {
        if let Some(size) = attr.size {
            self.truncate(path, size).await?;
        }
        self.getattr(path).await
    }

    async fn readdir(&self, path: &str) -> Result<Vec<DirEntry>> {
        self.readdir_remote(&self.remote(path)).await
    }

    async fn mkdir(&self, path: &str) -> Result<VfsAttr> {
        let remote = self.remote(path);
        self.with_stream(|s| Box::pin(async move { s.mkdir(&remote).await }))
            .await?;
        Ok(VfsAttr::dir())
    }

    async fn create(&self, path: &str, _flags: OpenFlags) -> Result<VfsAttr> {
        self.write(path, 0, &[]).await?;
        Ok(VfsAttr::file(0))
    }

    async fn unlink(&self, path: &str) -> Result<()> {
        let remote = self.remote(path);
        self.with_stream(|s| Box::pin(async move { s.rm(&remote).await }))
            .await
    }

    async fn rmdir(&self, path: &str) -> Result<()> {
        let remote = self.remote(path);
        self.with_stream(|s| Box::pin(async move { s.rmdir(&remote).await }))
            .await
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        let a = self.remote(from);
        let b = self.remote(to);
        self.with_stream(|s| Box::pin(async move { s.rename(&a, &b).await }))
            .await
    }

    async fn read(&self, path: &str, offset: u64, size: u32) -> Result<Bytes> {
        let remote = self.remote(path);
        let data = self
            .with_stream(|s| Box::pin(async move { s.retr(&remote, offset).await }))
            .await?;
        let take = (size as usize).min(data.len());
        Ok(Bytes::copy_from_slice(&data[..take]))
    }

    async fn write(&self, path: &str, offset: u64, data: &[u8]) -> Result<u32> {
        let remote = self.remote(path);
        let payload = if offset == 0 {
            data.to_vec()
        } else {
            let mut existing = match self.read(path, 0, u32::MAX).await {
                Ok(b) => b.to_vec(),
                Err(_) => Vec::new(),
            };
            let need = offset as usize + data.len();
            if existing.len() < need {
                existing.resize(need, 0);
            }
            existing[offset as usize..offset as usize + data.len()].copy_from_slice(data);
            existing
        };
        let n = payload.len() as u32;
        self.with_stream(|s| Box::pin(async move { s.put(&remote, payload).await }))
            .await?;
        Ok(if offset == 0 { n } else { data.len() as u32 })
    }

    async fn truncate(&self, path: &str, size: u64) -> Result<()> {
        let mut buf = match self.read(path, 0, u32::MAX).await {
            Ok(b) => b.to_vec(),
            Err(_) => Vec::new(),
        };
        buf.resize(size as usize, 0);
        self.write(path, 0, &buf).await?;
        Ok(())
    }

    async fn statfs(&self) -> Result<StatFs> {
        Ok(StatFs::default())
    }
}

impl FtpBackend {
    async fn readdir_remote(&self, remote: &str) -> Result<Vec<DirEntry>> {
        let path = remote.to_string();
        self.with_stream(|s| {
            Box::pin(async move {
            let _ = s.cwd(&path).await;
            let list = s.list().await?;
            let mut out = Vec::new();
            for line in list {
                if let Ok(f) = line.parse::<FtpListFile>() {
                    let name = f.name().to_string();
                    if name == "." || name == ".." {
                        continue;
                    }
                    let kind = if f.is_directory() {
                        FileKind::Directory
                    } else {
                        FileKind::File
                    };
                    let mut attr = if kind == FileKind::Directory {
                        VfsAttr::dir()
                    } else {
                        VfsAttr::file(f.size() as u64)
                    };
                    attr.mtime = datetime_utc(f.modified());
                    attr.kind = kind;
                    out.push(DirEntry { name, attr });
                }
            }
            Ok(out)
            })
        })
        .await
    }
}
