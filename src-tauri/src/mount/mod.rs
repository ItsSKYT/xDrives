pub mod bridge;

#[cfg(windows)]
pub mod winfsp;
#[cfg(windows)]
pub mod winvfs;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod fuse;

#[cfg(target_os = "macos")]
pub mod nfsvfs;

use std::sync::Arc;

use tokio::runtime::Handle;
use uuid::Uuid;

use crate::error::{AppError, Result};
use crate::platform::drivers;
use crate::vfs::CachedBackend;

use bridge::Bridge;

pub struct MountGuard {
    pub id: Uuid,
    inner: MountInner,
}

enum MountInner {
    #[cfg(windows)]
    WinFsp(winfsp::WinFspMount),
    #[cfg(windows)]
    Win(winvfs::WinMount),
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Fuse(fuse::FuseMount),
    #[cfg(target_os = "macos")]
    Nfs(nfsvfs::NfsMount),
    #[allow(dead_code)]
    Null,
}

pub fn mount_drive(backend: Arc<CachedBackend>) -> Result<MountGuard> {
    let driver = drivers::check();
    if !driver.available {
        return Err(AppError::DriverMissing(driver.install_hint));
    }
    let cfg = backend.config().clone();
    drivers::ensure_mount_dir(&cfg.mount_point)?;
    let bridge = Bridge {
        rt: Handle::current(),
        backend: backend.clone(),
        readonly: cfg.readonly,
        volume_label: cfg.name.clone(),
    };
    #[cfg(windows)]
    {
        if winfsp::available() {
            match winfsp::mount(bridge.clone(), &cfg.mount_point) {
                Ok(inner) => {
                    return Ok(MountGuard {
                        id: cfg.id,
                        inner: MountInner::WinFsp(inner),
                    });
                }
                Err(e) => tracing::warn!("WinFsp mount failed ({e}); falling back to Cloud Files"),
            }
        }
        let inner = winvfs::mount(bridge, &cfg.mount_point)?;
        return Ok(MountGuard {
            id: cfg.id,
            inner: MountInner::Win(inner),
        });
    }
    #[cfg(target_os = "linux")]
    {
        let inner = fuse::mount(bridge, &cfg.mount_point)?;
        return Ok(MountGuard {
            id: cfg.id,
            inner: MountInner::Fuse(inner),
        });
    }
    #[cfg(target_os = "macos")]
    {
        match fuse::mount(bridge.clone(), &cfg.mount_point) {
            Ok(inner) => {
                return Ok(MountGuard {
                    id: cfg.id,
                    inner: MountInner::Fuse(inner),
                });
            }
            Err(e) => tracing::warn!("FUSE-T mount failed ({e}); falling back to NFSv3"),
        }
        let inner = nfsvfs::mount(bridge, &cfg.mount_point)?;
        return Ok(MountGuard {
            id: cfg.id,
            inner: MountInner::Nfs(inner),
        });
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = bridge;
        Err(AppError::Unsupported("platform".into()))
    }
}

impl MountGuard {
    pub fn unmount(self) {
        match self.inner {
            #[cfg(windows)]
            MountInner::WinFsp(m) => m.unmount(),
            #[cfg(windows)]
            MountInner::Win(m) => m.unmount(),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            MountInner::Fuse(m) => m.unmount(),
            #[cfg(target_os = "macos")]
            MountInner::Nfs(m) => m.unmount(),
            MountInner::Null => {}
        }
    }
}

unsafe impl Send for MountGuard {}
unsafe impl Sync for MountGuard {}
