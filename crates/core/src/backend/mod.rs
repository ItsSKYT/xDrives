//! Kontrakt, który spełnia każdy protokół zdalny.
use crate::Result;
use async_trait::async_trait;
use bytes::Bytes;
use std::fs::File;
use std::sync::Arc;

pub mod dropbox;
pub mod ftp;
pub mod gdrive;
pub mod local;
pub mod onedrive;
pub mod s3;
pub mod sftp;
pub mod ssh;
pub mod webdav;

/// Czas w jednostkach Windows FILETIME (100 ns od 1601), 0 = nieznany.
pub type FileTime = u64;
pub fn from_unix(s: i64, ns: u32) -> FileTime {
    ((s + 11_644_473_600).max(0) as u64) * 10_000_000 + (ns / 100) as u64
}
pub fn to_unix(t: FileTime) -> i64 {
    (t / 10_000_000) as i64 - 11_644_473_600
}
pub fn now() -> FileTime {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    from_unix(d.as_secs() as i64, d.subsec_nanos())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct Meta {
    pub dir: bool,
    pub size: u64,
    pub mtime: FileTime,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub meta: Meta,
}

#[derive(Debug, Clone, Copy)]
pub struct Caps {
    /// Można nadpisać fragment istniejącego pliku.
    pub range_write: bool,
    /// Największy pojedynczy odczyt.
    pub max_read: u64,
    pub read_parallel: usize,
    pub upload_parallel: usize,
}

/// Lokalne źródło danych dla wysyłki.
#[derive(Clone)]
pub struct Source {
    pub file: Option<Arc<File>>,
    pub size: u64,
    pub mtime: FileTime,
    pub progress: Arc<dyn Fn(u64) + Send + Sync>,
}
impl Source {
    pub fn read_at(&self, off: u64, len: usize) -> Result<Bytes> {
        let len = len.min(self.size.saturating_sub(off) as usize);
        let mut b = vec![0u8; len];
        if let Some(f) = &self.file {
            crate::vfs::local::read_at(f, &mut b, off)?;
        }
        Ok(b.into())
    }
}

/// Ścieżki: bez początkowego '/', "" to katalog główny dysku.
#[async_trait]
pub trait Backend: Send + Sync + 'static {
    fn caps(&self) -> Caps;
    async fn connect(&self) -> Result<()>;
    async fn list(&self, path: &str) -> Result<Vec<Entry>>;
    async fn stat(&self, path: &str) -> Result<Meta>;
    /// Zwraca dokładnie `len` bajtów, mniej tylko na końcu pliku.
    async fn read(&self, path: &str, off: u64, len: u64) -> Result<Bytes>;
    /// Zastępuje cały plik.
    async fn put(&self, path: &str, src: &Source) -> Result<Meta>;
    /// Zmienia fragmenty: najpierw obcina do `keep`, potem pisze `ranges`, na końcu ustawia rozmiar `src.size`.
    async fn patch(&self, path: &str, src: &Source, keep: u64, ranges: &[(u64, u64)]) -> Result<Meta> {
        let _ = (keep, ranges);
        self.put(path, src).await
    }
    async fn mkdir(&self, path: &str) -> Result<()>;
    async fn remove_file(&self, path: &str) -> Result<()>;
    async fn remove_dir(&self, path: &str) -> Result<()>;
    /// `replace`: cel może istnieć i ma zostać zastąpiony.
    async fn rename(&self, from: &str, to: &str, dir: bool, replace: bool) -> Result<()>;
    async fn set_mtime(&self, _path: &str, _t: FileTime) -> Result<()> {
        Ok(())
    }
    /// (całkowite, wolne) bajty
    async fn space(&self) -> Result<Option<(u64, u64)>> {
        Ok(None)
    }
    async fn close(&self) {}
}

/// To, czego backendy potrzebują od reszty programu.
pub struct Ctx {
    pub hosts: Arc<ssh::HostKeys>,
    /// Wywoływane, gdy chmura wyda nowe tokeny; trzeba je zapisać.
    pub on_tokens: Arc<dyn Fn(&crate::config::Secrets) + Send + Sync>,
}
pub fn make(c: &crate::config::Connection, s: crate::config::Secrets, ctx: Ctx) -> Result<Arc<dyn Backend>> {
    use crate::config::Protocol::*;
    Ok(match c.protocol {
        Sftp => Arc::new(sftp::Sftp::new(c.clone(), s, ctx.hosts)),
        Webdav => Arc::new(webdav::WebDav::new(c, &s)?),
        Ftp | Ftps => Arc::new(ftp::Ftp::new(c, &s)?),
        S3 => Arc::new(s3::S3::new(c, &s)?),
        // Udziały SMB montuje bezpośrednio system.
        Smb => return Err(crate::Error::Unsupported),
        GoogleDrive | OneDrive | Dropbox => {
            let api = crate::oauth::Api::new(crate::oauth::Tokens::new(c.clone(), s, ctx.on_tokens))?;
            match c.protocol {
                GoogleDrive => Arc::new(gdrive::GDrive::new(api, c.root())),
                OneDrive => Arc::new(onedrive::OneDrive::new(api, c.root())),
                _ => Arc::new(dropbox::Dropbox::new(api, c.root())),
            }
        }
    })
}
