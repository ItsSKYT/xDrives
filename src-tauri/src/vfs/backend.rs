use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;

use super::types::{DirEntry, OpenFlags, SetAttr, StatFs, VfsAttr};
use crate::error::Result;

#[async_trait]
pub trait VfsBackend: Send + Sync {
    fn name(&self) -> &str;

    async fn connect(&self) -> Result<()>;
    async fn disconnect(&self) -> Result<()>;
    async fn is_connected(&self) -> bool;
    async fn keepalive(&self) -> Result<()>;

    async fn getattr(&self, path: &str) -> Result<VfsAttr>;
    async fn setattr(&self, path: &str, attr: SetAttr) -> Result<VfsAttr>;
    async fn readdir(&self, path: &str) -> Result<Vec<DirEntry>>;
    async fn mkdir(&self, path: &str) -> Result<VfsAttr>;
    async fn create(&self, path: &str, flags: OpenFlags) -> Result<VfsAttr>;
    async fn unlink(&self, path: &str) -> Result<()>;
    async fn rmdir(&self, path: &str) -> Result<()>;
    async fn rename(&self, from: &str, to: &str) -> Result<()>;
    async fn read(&self, path: &str, offset: u64, size: u32) -> Result<Bytes>;
    async fn write(&self, path: &str, offset: u64, data: &[u8]) -> Result<u32>;
    async fn truncate(&self, path: &str, size: u64) -> Result<()>;
    async fn statfs(&self) -> Result<StatFs>;

    async fn readlink(&self, _path: &str) -> Result<String> {
        Err(crate::error::AppError::Unsupported("symlink".into()))
    }

    async fn symlink(&self, _target: &str, _link: &str) -> Result<()> {
        Err(crate::error::AppError::Unsupported("symlink".into()))
    }
}

pub type BackendHandle = Arc<dyn VfsBackend>;
