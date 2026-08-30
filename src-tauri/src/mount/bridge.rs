use std::future::Future;
use std::sync::Arc;

use tokio::runtime::Handle;

use crate::error::{AppError, Result};
use crate::vfs::CachedBackend;

#[derive(Clone)]
pub struct Bridge {
    pub rt: Handle,
    pub backend: Arc<CachedBackend>,
    pub readonly: bool,
    pub volume_label: String,
}

impl Bridge {
    pub fn block<T, F>(&self, fut: F) -> Result<T>
    where
        F: Future<Output = Result<T>> + Send,
        T: Send,
    {
        self.rt.block_on(fut)
    }

    pub fn require_write(&self) -> Result<()> {
        if self.readonly {
            Err(AppError::PermissionDenied("volume is read-only".into()))
        } else {
            Ok(())
        }
    }
}

pub fn wide_to_path(name: &str) -> String {
    let s = name.replace('\\', "/");
    if s.is_empty() {
        "/".into()
    } else {
        crate::vfs::types::normalize_path(&s)
    }
}
