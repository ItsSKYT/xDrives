pub mod backend;
pub mod cache;
pub mod keepalive;
pub mod types;

pub use backend::{BackendHandle, VfsBackend};
pub use cache::SmartCache;
pub use keepalive::KeepAliveBackend;
pub use types::*;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use parking_lot::Mutex;

use crate::error::{AppError, Result};
use crate::models::{ConnectionConfig, DriveStatus, DriveSnapshot};

pub struct InodeMap {
    by_ino: HashMap<u64, String>,
    by_path: HashMap<String, u64>,
    next: AtomicU64,
}

impl InodeMap {
    pub fn new() -> Self {
        let mut by_ino = HashMap::new();
        let mut by_path = HashMap::new();
        by_ino.insert(ROOT_INO, "/".to_string());
        by_path.insert("/".to_string(), ROOT_INO);
        Self {
            by_ino,
            by_path,
            next: AtomicU64::new(2),
        }
    }

    pub fn intern(&mut self, path: &str) -> u64 {
        let path = normalize_path(path);
        if let Some(ino) = self.by_path.get(&path) {
            return *ino;
        }
        let ino = self.next.fetch_add(1, Ordering::Relaxed);
        self.by_path.insert(path.clone(), ino);
        self.by_ino.insert(ino, path);
        ino
    }

    pub fn path_of(&self, ino: u64) -> Option<String> {
        self.by_ino.get(&ino).cloned()
    }

    pub fn forget(&mut self, path: &str) {
        let path = normalize_path(path);
        if let Some(ino) = self.by_path.remove(&path) {
            self.by_ino.remove(&ino);
        }
    }

    pub fn rename(&mut self, from: &str, to: &str) {
        let from = normalize_path(from);
        let to = normalize_path(to);
        if let Some(ino) = self.by_path.remove(&from) {
            self.by_path.insert(to.clone(), ino);
            self.by_ino.insert(ino, to);
        }
    }
}

pub struct CachedBackend {
    inner: Arc<KeepAliveBackend>,
    cache: SmartCache,
    inodes: Mutex<InodeMap>,
    chunk_size: u64,
    config: ConnectionConfig,
}

impl CachedBackend {
    pub fn wrap(
        raw: BackendHandle,
        cache: SmartCache,
        config: ConnectionConfig,
        keepalive_secs: u64,
        max_backoff: u64,
    ) -> Arc<Self> {
        let ka = KeepAliveBackend::new(raw, keepalive_secs, max_backoff);
        ka.start();
        let chunk_size = config
            .extra
            .chunk_size
            .unwrap_or(DEFAULT_CHUNK_SIZE)
            .max(64 * 1024);
        Arc::new(Self {
            inner: ka,
            cache,
            inodes: Mutex::new(InodeMap::new()),
            chunk_size,
            config,
        })
    }

    pub fn config(&self) -> &ConnectionConfig {
        &self.config
    }

    pub fn keepalive(&self) -> Arc<KeepAliveBackend> {
        self.inner.clone()
    }

    pub fn snapshot(&self, status: DriveStatus) -> DriveSnapshot {
        let (bin, bout) = self.inner.io_rates();
        DriveSnapshot {
            id: self.config.id,
            name: self.config.name.clone(),
            protocol: self.config.protocol,
            mount_point: self.config.mount_point.clone(),
            status,
            error: self.inner.last_error(),
            used_bytes: 0,
            total_bytes: 0,
            bytes_in_per_sec: bin,
            bytes_out_per_sec: bout,
            autostart: self.config.autostart,
            readonly: self.config.readonly,
            endpoint: self.config.endpoint_label(),
        }
    }

    pub fn intern(&self, path: &str) -> u64 {
        self.inodes.lock().intern(path)
    }

    pub fn path_of(&self, ino: u64) -> Result<String> {
        self.inodes
            .lock()
            .path_of(ino)
            .ok_or_else(|| AppError::NotFound(format!("ino {ino}")))
    }

    async fn fill_ino(&self, path: &str, mut attr: VfsAttr) -> VfsAttr {
        attr.ino = self.intern(path);
        self.cache.put_attr(path, attr.clone());
        attr
    }

    pub async fn cached_getattr(&self, path: &str) -> Result<VfsAttr> {
        let path = normalize_path(path);
        if let Some(attr) = self.cache.get_attr(&path) {
            return Ok(attr);
        }
        let attr = self.inner.getattr(&path).await?;
        Ok(self.fill_ino(&path, attr).await)
    }

    pub async fn cached_readdir(&self, path: &str) -> Result<Vec<DirEntry>> {
        let path = normalize_path(path);
        if let Some(names) = self.cache.get_dir(&path) {
            let mut out = Vec::with_capacity(names.len());
            for name in names {
                let child = join_path(&path, &name)?;
                let attr = self.cached_getattr(&child).await?;
                out.push(DirEntry { name, attr });
            }
            return Ok(out);
        }
        let entries = self.inner.readdir(&path).await?;
        let mut names = Vec::with_capacity(entries.len());
        let mut out = Vec::with_capacity(entries.len());
        for mut entry in entries {
            let child = join_path(&path, &entry.name)?;
            entry.attr = self.fill_ino(&child, entry.attr).await;
            names.push(entry.name.clone());
            out.push(entry);
        }
        self.cache.put_dir(&path, names);
        Ok(out)
    }

    pub async fn cached_read(&self, path: &str, offset: u64, size: u32) -> Result<Bytes> {
        let path = normalize_path(path);
        if size == 0 {
            return Ok(Bytes::new());
        }
        let chunk_size = self.chunk_size;
        let start = offset;
        let end = offset.saturating_add(u64::from(size));
        let mut buf = Vec::with_capacity(size as usize);
        let mut cursor = start;
        while cursor < end {
            let idx = cursor / chunk_size;
            let inner_off = (cursor % chunk_size) as usize;
            let chunk = if let Some(cached) = self.cache.get_chunk(&path, idx) {
                cached
            } else {
                let fetch_off = idx * chunk_size;
                let data = self
                    .inner
                    .read(&path, fetch_off, chunk_size as u32)
                    .await?;
                let bytes = data.to_vec();
                let _ = self.cache.put_chunk(&path, idx, &bytes);
                bytes
            };
            if chunk.is_empty() {
                break;
            }
            if inner_off >= chunk.len() {
                break;
            }
            let take = (end - cursor) as usize;
            let available = chunk.len() - inner_off;
            let n = take.min(available);
            buf.extend_from_slice(&chunk[inner_off..inner_off + n]);
            cursor += n as u64;
            if n < available && cursor >= end {
                break;
            }
            if (n as u64) < chunk_size.saturating_sub(inner_off as u64)
                && chunk.len() < chunk_size as usize
            {
                break;
            }
        }
        Ok(Bytes::from(buf))
    }

    pub async fn cached_write(&self, path: &str, offset: u64, data: &[u8]) -> Result<u32> {
        let path = normalize_path(path);
        let n = self.inner.write(&path, offset, data).await?;
        self.cache.invalidate_path(&path);
        Ok(n)
    }

    pub async fn cached_mkdir(&self, path: &str) -> Result<VfsAttr> {
        let path = normalize_path(path);
        let attr = self.inner.mkdir(&path).await?;
        self.cache.invalidate_path(&path_parent(&path));
        Ok(self.fill_ino(&path, attr).await)
    }

    pub async fn cached_create(&self, path: &str, flags: OpenFlags) -> Result<VfsAttr> {
        let path = normalize_path(path);
        let attr = self.inner.create(&path, flags).await?;
        self.cache.invalidate_path(&path);
        Ok(self.fill_ino(&path, attr).await)
    }

    pub async fn cached_unlink(&self, path: &str) -> Result<()> {
        let path = normalize_path(path);
        self.inner.unlink(&path).await?;
        self.inodes.lock().forget(&path);
        self.cache.invalidate_path(&path);
        Ok(())
    }

    pub async fn cached_rmdir(&self, path: &str) -> Result<()> {
        let path = normalize_path(path);
        self.inner.rmdir(&path).await?;
        self.inodes.lock().forget(&path);
        self.cache.invalidate_path(&path);
        Ok(())
    }

    pub async fn cached_rename(&self, from: &str, to: &str) -> Result<()> {
        let from = normalize_path(from);
        let to = normalize_path(to);
        self.inner.rename(&from, &to).await?;
        self.inodes.lock().rename(&from, &to);
        self.cache.invalidate_path(&from);
        self.cache.invalidate_path(&to);
        Ok(())
    }

    pub async fn cached_truncate(&self, path: &str, size: u64) -> Result<()> {
        let path = normalize_path(path);
        self.inner.truncate(&path, size).await?;
        self.cache.invalidate_path(&path);
        Ok(())
    }

    pub async fn cached_setattr(&self, path: &str, attr: SetAttr) -> Result<VfsAttr> {
        let path = normalize_path(path);
        if let Some(size) = attr.size {
            self.inner.truncate(&path, size).await?;
        }
        let out = self.inner.setattr(&path, attr).await?;
        self.cache.invalidate_path(&path);
        Ok(self.fill_ino(&path, out).await)
    }

    pub async fn cached_statfs(&self) -> Result<StatFs> {
        self.inner.statfs().await
    }

    pub async fn stop(&self) {
        self.inner.stop().await;
        self.cache.invalidate_all();
    }

    pub fn is_dir_attr(attr: &VfsAttr) -> bool {
        attr.kind == FileKind::Directory
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_dotdot_interns_parent_not_root() {
        let mut map = InodeMap::new();
        let child = map.intern("/root/AniWorld.pl");
        let parent = map.intern(&path_parent("/root/AniWorld.pl"));
        assert_ne!(child, ROOT_INO);
        assert_ne!(parent, ROOT_INO);
        assert_eq!(map.path_of(parent).as_deref(), Some("/root"));
        assert_eq!(map.intern("/"), ROOT_INO);
    }
}
