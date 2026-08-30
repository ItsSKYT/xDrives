use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tokio::task::JoinHandle;
use tokio::time::sleep;

use super::backend::VfsBackend;
use super::types::{normalize_path, DirEntry, OpenFlags, SetAttr, StatFs, VfsAttr};
use crate::error::{AppError, Result};
use bytes::Bytes;

struct PendingWrite {
    path: String,
    offset: u64,
    data: Vec<u8>,
}

pub struct KeepAliveBackend {
    inner: Arc<dyn VfsBackend>,
    connected: AtomicBool,
    reconnecting: AtomicBool,
    stop: AtomicBool,
    notify: Notify,
    pending: Mutex<Vec<PendingWrite>>,
    lock: AsyncMutex<()>,
    bytes_in: AtomicU64,
    bytes_out: AtomicU64,
    window_in: AtomicU64,
    window_out: AtomicU64,
    last_error: Mutex<Option<String>>,
    keepalive_secs: u64,
    max_backoff: u64,
    worker: Mutex<Option<JoinHandle<()>>>,
    stats_worker: Mutex<Option<JoinHandle<()>>>,
}

impl KeepAliveBackend {
    pub fn new(inner: Arc<dyn VfsBackend>, keepalive_secs: u64, max_backoff: u64) -> Arc<Self> {
        Arc::new(Self {
            inner,
            connected: AtomicBool::new(false),
            reconnecting: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            notify: Notify::new(),
            pending: Mutex::new(Vec::new()),
            lock: AsyncMutex::new(()),
            bytes_in: AtomicU64::new(0),
            bytes_out: AtomicU64::new(0),
            window_in: AtomicU64::new(0),
            window_out: AtomicU64::new(0),
            last_error: Mutex::new(None),
            keepalive_secs: keepalive_secs.max(5),
            max_backoff: max_backoff.max(5),
            worker: Mutex::new(None),
            stats_worker: Mutex::new(None),
        })
    }

    pub fn inner(&self) -> Arc<dyn VfsBackend> {
        self.inner.clone()
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().clone()
    }

    pub fn io_rates(&self) -> (u64, u64) {
        (
            self.window_in.load(Ordering::Relaxed),
            self.window_out.load(Ordering::Relaxed),
        )
    }

    pub fn start(self: &Arc<Self>) {
        let this = self.clone();
        let handle = tokio::spawn(async move {
            this.run_loop().await;
        });
        *self.worker.lock() = Some(handle);

        let this = self.clone();
        let stats = tokio::spawn(async move {
            loop {
                if this.stop.load(Ordering::Relaxed) {
                    break;
                }
                sleep(Duration::from_secs(1)).await;
                let inn = this.bytes_in.swap(0, Ordering::Relaxed);
                let out = this.bytes_out.swap(0, Ordering::Relaxed);
                this.window_in.store(inn, Ordering::Relaxed);
                this.window_out.store(out, Ordering::Relaxed);
            }
        });
        *self.stats_worker.lock() = Some(stats);
    }

    pub async fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.notify.notify_waiters();
        let worker = self.worker.lock().take();
        let stats = self.stats_worker.lock().take();
        if let Some(h) = worker {
            let _ = h.await;
        }
        if let Some(h) = stats {
            let _ = h.await;
        }
        let _ = self.inner.disconnect().await;
        self.connected.store(false, Ordering::Relaxed);
    }

    async fn run_loop(&self) {
        let mut backoff = 1u64;
        loop {
            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            if !self.connected.load(Ordering::Relaxed) {
                match self.try_connect().await {
                    Ok(()) => {
                        backoff = 1;
                        self.flush_pending().await;
                    }
                    Err(err) => {
                        *self.last_error.lock() = Some(err.to_string());
                        sleep(Duration::from_secs(backoff)).await;
                        backoff = (backoff * 2).min(self.max_backoff);
                        continue;
                    }
                }
            }
            tokio::select! {
                _ = sleep(Duration::from_secs(self.keepalive_secs)) => {
                    if let Err(err) = self.inner.keepalive().await {
                        tracing::warn!("keepalive failed: {err}");
                        self.connected.store(false, Ordering::Relaxed);
                        *self.last_error.lock() = Some(err.to_string());
                        let _ = self.inner.disconnect().await;
                    }
                }
                _ = self.notify.notified() => {}
            }
        }
    }

    async fn try_connect(&self) -> Result<()> {
        self.reconnecting.store(true, Ordering::Relaxed);
        let result = self.inner.connect().await;
        self.reconnecting.store(false, Ordering::Relaxed);
        match result {
            Ok(()) => {
                self.connected.store(true, Ordering::Relaxed);
                *self.last_error.lock() = None;
                Ok(())
            }
            Err(err) => {
                self.connected.store(false, Ordering::Relaxed);
                Err(err)
            }
        }
    }

    async fn ensure_connected(&self) -> Result<()> {
        if self.connected.load(Ordering::Relaxed) {
            return Ok(());
        }
        if self.reconnecting.load(Ordering::Relaxed) {
            sleep(Duration::from_millis(200)).await;
        }
        if self.connected.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.try_connect().await
    }

    async fn flush_pending(&self) {
        let ops = {
            let mut g = self.pending.lock();
            std::mem::take(&mut *g)
        };
        for op in ops {
            let _ = self.inner.write(&op.path, op.offset, &op.data).await;
        }
    }

    fn record_in(&self, n: u64) {
        self.bytes_in.fetch_add(n, Ordering::Relaxed);
    }

    fn record_out(&self, n: u64) {
        self.bytes_out.fetch_add(n, Ordering::Relaxed);
    }
}

#[async_trait::async_trait]
impl VfsBackend for KeepAliveBackend {
    fn name(&self) -> &str {
        self.inner.name()
    }

    async fn connect(&self) -> Result<()> {
        self.ensure_connected().await
    }

    async fn disconnect(&self) -> Result<()> {
        self.stop().await;
        Ok(())
    }

    async fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    async fn keepalive(&self) -> Result<()> {
        self.inner.keepalive().await
    }

    async fn getattr(&self, path: &str) -> Result<VfsAttr> {
        self.ensure_connected().await?;
        self.inner.getattr(&normalize_path(path)).await
    }

    async fn setattr(&self, path: &str, attr: SetAttr) -> Result<VfsAttr> {
        self.ensure_connected().await?;
        self.inner.setattr(&normalize_path(path), attr).await
    }

    async fn readdir(&self, path: &str) -> Result<Vec<DirEntry>> {
        self.ensure_connected().await?;
        self.inner.readdir(&normalize_path(path)).await
    }

    async fn mkdir(&self, path: &str) -> Result<VfsAttr> {
        self.ensure_connected().await?;
        self.inner.mkdir(&normalize_path(path)).await
    }

    async fn create(&self, path: &str, flags: OpenFlags) -> Result<VfsAttr> {
        self.ensure_connected().await?;
        self.inner.create(&normalize_path(path), flags).await
    }

    async fn unlink(&self, path: &str) -> Result<()> {
        self.ensure_connected().await?;
        self.inner.unlink(&normalize_path(path)).await
    }

    async fn rmdir(&self, path: &str) -> Result<()> {
        self.ensure_connected().await?;
        self.inner.rmdir(&normalize_path(path)).await
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        self.ensure_connected().await?;
        self.inner
            .rename(&normalize_path(from), &normalize_path(to))
            .await
    }

    async fn read(&self, path: &str, offset: u64, size: u32) -> Result<Bytes> {
        self.ensure_connected().await?;
        let data = self
            .inner
            .read(&normalize_path(path), offset, size)
            .await?;
        self.record_in(data.len() as u64);
        Ok(data)
    }

    async fn write(&self, path: &str, offset: u64, data: &[u8]) -> Result<u32> {
        let path = normalize_path(path);
        match self.ensure_connected().await {
            Ok(()) => {
                let n = self.inner.write(&path, offset, data).await?;
                self.record_out(n as u64);
                Ok(n)
            }
            Err(_) => {
                let mut g = self.pending.lock();
                if g.len() > 256 {
                    return Err(AppError::Busy("write buffer full".into()));
                }
                g.push(PendingWrite {
                    path,
                    offset,
                    data: data.to_vec(),
                });
                self.notify.notify_waiters();
                self.record_out(data.len() as u64);
                Ok(data.len() as u32)
            }
        }
    }

    async fn truncate(&self, path: &str, size: u64) -> Result<()> {
        self.ensure_connected().await?;
        self.inner.truncate(&normalize_path(path), size).await
    }

    async fn statfs(&self) -> Result<StatFs> {
        self.ensure_connected().await?;
        self.inner.statfs().await
    }
}

impl KeepAliveBackend {
    pub async fn with_write_lock<F, T>(&self, f: F) -> T
    where
        F: std::future::Future<Output = T>,
    {
        let _g = self.lock.lock().await;
        f.await
    }
}
