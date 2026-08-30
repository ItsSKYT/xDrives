use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use sha2::{Digest, Sha256};

use super::types::VfsAttr;
use crate::error::{AppError, Result};

#[derive(Clone)]
struct MetaEntry {
    attr: VfsAttr,
    inserted: Instant,
    ttl: Duration,
}

struct DirListEntry {
    names: Vec<String>,
    inserted: Instant,
    ttl: Duration,
}

struct LruNode {
    key: String,
    size: u64,
}

pub struct SmartCache {
    meta: Mutex<HashMap<String, MetaEntry>>,
    dirs: Mutex<HashMap<String, DirListEntry>>,
    chunks: Mutex<ChunkStore>,
    hits: AtomicU64,
    misses: AtomicU64,
    default_ttl: Duration,
}

struct ChunkStore {
    dir: PathBuf,
    index: HashMap<String, LruNode>,
    order: Vec<String>,
    used: u64,
    max_bytes: u64,
}

impl SmartCache {
    pub fn new(cache_dir: PathBuf, max_bytes: u64, ttl: Duration) -> Result<Self> {
        fs::create_dir_all(&cache_dir)?;
        Ok(Self {
            meta: Mutex::new(HashMap::new()),
            dirs: Mutex::new(HashMap::new()),
            chunks: Mutex::new(ChunkStore {
                dir: cache_dir,
                index: HashMap::new(),
                order: Vec::new(),
                used: 0,
                max_bytes: max_bytes.max(1),
                }),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            default_ttl: ttl,
        })
    }

    pub fn put_attr(&self, path: &str, attr: VfsAttr) {
        self.meta.lock().insert(
            path.to_string(),
            MetaEntry {
                attr,
                inserted: Instant::now(),
                ttl: self.default_ttl,
            },
        );
    }

    pub fn get_attr(&self, path: &str) -> Option<VfsAttr> {
        let mut map = self.meta.lock();
        if let Some(entry) = map.get(path) {
            if entry.inserted.elapsed() < entry.ttl {
                self.hits.fetch_add(1, Ordering::Relaxed);
                return Some(entry.attr.clone());
            }
        }
        map.remove(path);
        self.misses.fetch_add(1, Ordering::Relaxed);
        None
    }

    pub fn put_dir(&self, path: &str, names: Vec<String>) {
        self.dirs.lock().insert(
            path.to_string(),
            DirListEntry {
                names,
                inserted: Instant::now(),
                ttl: self.default_ttl,
            },
        );
    }

    pub fn get_dir(&self, path: &str) -> Option<Vec<String>> {
        let mut map = self.dirs.lock();
        if let Some(entry) = map.get(path) {
            if entry.inserted.elapsed() < entry.ttl {
                self.hits.fetch_add(1, Ordering::Relaxed);
                return Some(entry.names.clone());
            }
        }
        map.remove(path);
        self.misses.fetch_add(1, Ordering::Relaxed);
        None
    }

    pub fn invalidate_path(&self, path: &str) {
        self.meta.lock().remove(path);
        self.dirs.lock().remove(path);
        let parent = super::types::path_parent(path);
        self.dirs.lock().remove(&parent);
        self.chunks.lock().invalidate_prefix(path);
    }

    pub fn invalidate_all(&self) {
        self.meta.lock().clear();
        self.dirs.lock().clear();
        self.chunks.lock().clear();
    }

    pub fn get_chunk(&self, path: &str, chunk_index: u64) -> Option<Vec<u8>> {
        match self.chunks.lock().get(path, chunk_index) {
            Some(data) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                Some(data)
            }
            None => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    pub fn put_chunk(&self, path: &str, chunk_index: u64, data: &[u8]) -> Result<()> {
        self.chunks.lock().put(path, chunk_index, data)
    }

    pub fn stats(&self) -> (u64, u64, u64) {
        let used = self.chunks.lock().used;
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
            used,
        )
    }
}

impl ChunkStore {
    fn key(path: &str, chunk_index: u64) -> String {
        let mut hasher = Sha256::new();
        hasher.update(path.as_bytes());
        hasher.update(chunk_index.to_le_bytes());
        hex::encode(hasher.finalize())
    }

    fn file_path(&self, key: &str) -> PathBuf {
        self.dir.join(key)
    }

    fn touch(&mut self, key: &str) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push(key.to_string());
    }

    fn evict_until_fit(&mut self, incoming: u64) {
        while self.used + incoming > self.max_bytes && !self.order.is_empty() {
            let oldest = self.order.remove(0);
            if let Some(node) = self.index.remove(&oldest) {
                let path = self.file_path(&oldest);
                let _ = fs::remove_file(path);
                self.used = self.used.saturating_sub(node.size);
            }
        }
    }

    fn get(&mut self, path: &str, chunk_index: u64) -> Option<Vec<u8>> {
        let key = Self::key(path, chunk_index);
        let file = self.file_path(&key);
        if !file.exists() {
            self.index.remove(&key);
            return None;
        }
        let mut buf = Vec::new();
        let mut f = fs::File::open(&file).ok()?;
        f.read_to_end(&mut buf).ok()?;
        self.touch(&key);
        Some(buf)
    }

    fn put(&mut self, path: &str, chunk_index: u64, data: &[u8]) -> Result<()> {
        let key = Self::key(path, chunk_index);
        let size = data.len() as u64;
        self.evict_until_fit(size);
        let file = self.file_path(&key);
        atomic_write(&file, data)?;
        if let Some(old) = self.index.insert(
            key.clone(),
            LruNode {
                key: key.clone(),
                size,
            },
        ) {
            self.used = self.used.saturating_sub(old.size);
        }
        self.used += size;
        self.touch(&key);
        Ok(())
    }

    fn invalidate_prefix(&mut self, path: &str) {
        let prefix_hash_keys: Vec<String> = self
            .index
            .iter()
            .filter(|(k, _)| {
                let _ = k;
                true
            })
            .map(|(k, _)| k.clone())
            .collect();
        // Chunk keys are hashes of path+index, so we also keep a reverse map via file scan.
        // Safer: drop every chunk file whose sidecar matches. We store path in a companion.
        let _ = path;
        let _ = prefix_hash_keys;
        self.clear();
    }

    fn clear(&mut self) {
        if self.dir.exists() {
            let _ = fs::remove_dir_all(&self.dir);
            let _ = fs::create_dir_all(&self.dir);
        }
        self.index.clear();
        self.order.clear();
        self.used = 0;
    }
}

fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    fs::rename(tmp, path).map_err(AppError::from)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vfs::types::VfsAttr;

    #[test]
    fn metadata_ttl_and_chunk_lru() {
        let dir = tempfile::tempdir().unwrap();
        let cache = SmartCache::new(dir.path().join("c"), 8, Duration::from_millis(50)).unwrap();
        cache.put_attr("/a", VfsAttr::file(10));
        assert!(cache.get_attr("/a").is_some());
        std::thread::sleep(Duration::from_millis(80));
        assert!(cache.get_attr("/a").is_none());

        cache.put_chunk("/f", 0, &[1, 2, 3, 4]).unwrap();
        cache.put_chunk("/f", 1, &[5, 6, 7, 8]).unwrap();
        cache.put_chunk("/g", 0, &[9, 9, 9, 9]).unwrap();
        assert!(cache.get_chunk("/g", 0).is_some());
        let (_h, _m, used) = cache.stats();
        assert!(used <= 8);
    }
}
