//! Katalog lokalny z opcjonalnym sztucznym opóźnieniem. Służy do testów i pomiarów.
use super::*;
use crate::Error;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub struct LocalBackend {
    root: PathBuf,
    latency: Duration,
    range: bool,
    /// Gdy true, każda operacja kończy się błędem sieci.
    pub offline: Arc<AtomicBool>,
}
impl LocalBackend {
    pub fn new(root: PathBuf, latency: Duration, range: bool) -> Self {
        Self { root, latency, range, offline: Arc::default() }
    }
    fn p(&self, s: &str) -> PathBuf {
        self.root.join(s)
    }
    async fn lag(&self) -> Result<()> {
        if !self.latency.is_zero() {
            tokio::time::sleep(self.latency).await;
        }
        if self.offline.load(Ordering::SeqCst) {
            return Err(Error::Net("offline".into()));
        }
        Ok(())
    }
}
fn meta(m: &std::fs::Metadata) -> Meta {
    let d = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).unwrap_or_default();
    Meta { dir: m.is_dir(), size: if m.is_dir() { 0 } else { m.len() }, mtime: from_unix(d.as_secs() as i64, d.subsec_nanos()) }
}
fn systime(t: FileTime) -> SystemTime {
    let secs = to_unix(t).max(0) as u64;
    let nanos = ((t % 10_000_000) * 100).min(999_999_999) as u32;
    UNIX_EPOCH + Duration::new(secs, nanos)
}
/// Ustawia czas modyfikacji, jeśli program go podał.
fn stamp(f: &std::fs::File, t: FileTime) -> std::io::Result<()> {
    if t == 0 {
        return Ok(());
    }
    f.set_modified(systime(t))
}
#[async_trait]
impl Backend for LocalBackend {
    fn caps(&self) -> Caps {
        Caps { range_write: self.range, max_read: 1 << 20, read_parallel: 16, upload_parallel: 8 }
    }
    async fn connect(&self) -> Result<()> {
        self.lag().await
    }
    async fn list(&self, p: &str) -> Result<Vec<Entry>> {
        self.lag().await?;
        let mut v = vec![];
        for e in std::fs::read_dir(self.p(p))? {
            let e = e?;
            match e.metadata() {
                Ok(m) => v.push(Entry { name: e.file_name().to_string_lossy().into(), meta: meta(&m) }),
                // Plik zniknął w trakcie czytania katalogu.
                Err(x) if x.kind() == std::io::ErrorKind::NotFound => {}
                Err(x) => return Err(x.into()),
            }
        }
        Ok(v)
    }
    async fn stat(&self, p: &str) -> Result<Meta> {
        self.lag().await?;
        Ok(meta(&std::fs::metadata(self.p(p))?))
    }
    async fn read(&self, p: &str, off: u64, len: u64) -> Result<Bytes> {
        self.lag().await?;
        let f = File::open(self.p(p))?;
        let mut b = vec![0; len as usize];
        let n = crate::vfs::local::read_at(&f, &mut b, off)?;
        b.truncate(n);
        Ok(b.into())
    }
    async fn put(&self, p: &str, s: &Source) -> Result<Meta> {
        self.lag().await?;
        let f = File::create(self.p(p))?;
        let mut o = 0;
        while o < s.size {
            let b = s.read_at(o, 1 << 20)?;
            crate::vfs::local::write_at(&f, &b, o)?;
            o += b.len() as u64;
            (s.progress)(b.len() as u64);
        }
        stamp(&f, s.mtime)?;
        drop(f);
        self.stat(p).await
    }
    async fn patch(&self, p: &str, s: &Source, keep: u64, r: &[(u64, u64)]) -> Result<Meta> {
        self.lag().await?;
        let f = std::fs::OpenOptions::new().write(true).open(self.p(p))?;
        if f.metadata()?.len() > keep {
            f.set_len(keep)?;
        }
        for &(a, b) in r {
            crate::vfs::local::write_at(&f, &s.read_at(a, (b - a) as usize)?, a)?;
            (s.progress)(b - a);
        }
        f.set_len(s.size)?;
        stamp(&f, s.mtime)?;
        drop(f);
        self.stat(p).await
    }
    async fn mkdir(&self, p: &str) -> Result<()> {
        self.lag().await?;
        Ok(std::fs::create_dir(self.p(p))?)
    }
    async fn remove_file(&self, p: &str) -> Result<()> {
        self.lag().await?;
        Ok(std::fs::remove_file(self.p(p))?)
    }
    async fn remove_dir(&self, p: &str) -> Result<()> {
        self.lag().await?;
        Ok(std::fs::remove_dir(self.p(p))?)
    }
    async fn rename(&self, a: &str, b: &str, _d: bool, replace: bool) -> Result<()> {
        self.lag().await?;
        if !replace && self.p(b).exists() && a.to_lowercase() != b.to_lowercase() {
            return Err(Error::Exists(b.into()));
        }
        Ok(std::fs::rename(self.p(a), self.p(b))?)
    }
    async fn set_mtime(&self, p: &str, t: FileTime) -> Result<()> {
        self.lag().await?;
        let f = std::fs::OpenOptions::new().write(true).open(self.p(p))?;
        stamp(&f, t)?;
        Ok(())
    }
    async fn space(&self) -> Result<Option<(u64, u64)>> {
        Ok(Some((1 << 40, 1 << 39)))
    }
}
