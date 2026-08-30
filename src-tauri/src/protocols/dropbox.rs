use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Mutex;

use crate::error::{AppError, Result};
use crate::models::{ConnectionConfig, Protocol, SecretBundle};
use crate::oauth;
use crate::vfs::backend::VfsBackend;
use crate::vfs::types::{
    normalize_path, path_name, DirEntry, OpenFlags, SetAttr, StatFs, VfsAttr,
};

pub struct DropboxBackend {
    cfg: ConnectionConfig,
    secrets: Mutex<SecretBundle>,
    client: Client,
}

impl DropboxBackend {
    pub fn new(cfg: ConnectionConfig, secrets: SecretBundle) -> Result<Self> {
        Ok(Self {
            cfg,
            secrets: Mutex::new(secrets),
            client: Client::builder()
                .timeout(Duration::from_secs(120))
                .build()?,
        })
    }

    async fn token(&self) -> Result<String> {
        let mut secrets = self.secrets.lock().await;
        let fresh = oauth::ensure_fresh(Protocol::Dropbox, &self.cfg.extra, &secrets).await?;
        *secrets = fresh;
        secrets
            .access_token
            .clone()
            .ok_or_else(|| AppError::Auth("missing Dropbox access token".into()))
    }

    fn dropbox_path(&self, path: &str) -> String {
        let base = normalize_path(&self.cfg.remote_path);
        let rel = normalize_path(path);
        let joined = if base == "/" {
            rel
        } else if rel == "/" {
            base
        } else {
            format!("{base}{rel}")
        };
        if joined == "/" {
            String::new()
        } else {
            joined
        }
    }

    async fn rpc(&self, endpoint: &str, body: serde_json::Value) -> Result<reqwest::Response> {
        let token = self.token().await?;
        let resp = self
            .client
            .post(format!("https://api.dropboxapi.com/2/{endpoint}"))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await?;
        if resp.status().as_u16() == 401 {
            return Err(AppError::Auth("dropbox unauthorized".into()));
        }
        Ok(resp)
    }
}

#[derive(Deserialize)]
struct ListResult {
    entries: Vec<DbxEntry>,
    cursor: Option<String>,
    has_more: Option<bool>,
}

#[derive(Deserialize)]
struct DbxEntry {
    #[serde(rename = ".tag")]
    tag: String,
    name: String,
    size: Option<u64>,
    client_modified: Option<String>,
    server_modified: Option<String>,
}

fn entry_attr(e: &DbxEntry) -> VfsAttr {
    let mtime = e
        .server_modified
        .as_deref()
        .or(e.client_modified.as_deref())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(Utc::now);
    if e.tag == "folder" {
        let mut a = VfsAttr::dir();
        a.mtime = mtime;
        a
    } else {
        let mut a = VfsAttr::file(e.size.unwrap_or(0));
        a.mtime = mtime;
        a
    }
}

#[async_trait]
impl VfsBackend for DropboxBackend {
    fn name(&self) -> &str {
        "dropbox"
    }

    async fn connect(&self) -> Result<()> {
        let resp = self.rpc("users/get_current_account", json!(null)).await?;
        if !resp.status().is_success() {
            return Err(AppError::Auth(resp.status().to_string()));
        }
        Ok(())
    }

    async fn disconnect(&self) -> Result<()> {
        Ok(())
    }

    async fn is_connected(&self) -> bool {
        self.secrets.lock().await.access_token.is_some()
    }

    async fn keepalive(&self) -> Result<()> {
        self.connect().await
    }

    async fn getattr(&self, path: &str) -> Result<VfsAttr> {
        let p = self.dropbox_path(path);
        if p.is_empty() {
            return Ok(VfsAttr::dir());
        }
        let resp = self
            .rpc("files/get_metadata", json!({ "path": p, "include_media_info": false }))
            .await?;
        if resp.status().as_u16() == 409 {
            return Err(AppError::NotFound(path.into()));
        }
        let entry: DbxEntry = resp.error_for_status()?.json().await?;
        Ok(entry_attr(&entry))
    }

    async fn setattr(&self, path: &str, attr: SetAttr) -> Result<VfsAttr> {
        if let Some(size) = attr.size {
            self.truncate(path, size).await?;
        }
        self.getattr(path).await
    }

    async fn readdir(&self, path: &str) -> Result<Vec<DirEntry>> {
        let p = self.dropbox_path(path);
        let mut resp = self
            .rpc(
                "files/list_folder",
                json!({ "path": p, "recursive": false, "include_deleted": false }),
            )
            .await?;
        if resp.status().as_u16() == 409 {
            return Err(AppError::NotFound(path.into()));
        }
        let mut list: ListResult = resp.error_for_status()?.json().await?;
        let mut out: Vec<DirEntry> = list
            .entries
            .into_iter()
            .map(|e| DirEntry {
                name: e.name.clone(),
                attr: entry_attr(&e),
            })
            .collect();
        while list.has_more.unwrap_or(false) {
            let cursor = list.cursor.clone().unwrap_or_default();
            resp = self
                .rpc("files/list_folder/continue", json!({ "cursor": cursor }))
                .await?;
            list = resp.error_for_status()?.json().await?;
            out.extend(list.entries.into_iter().map(|e| DirEntry {
                name: e.name.clone(),
                attr: entry_attr(&e),
            }));
        }
        Ok(out)
    }

    async fn mkdir(&self, path: &str) -> Result<VfsAttr> {
        let p = self.dropbox_path(path);
        let resp = self
            .rpc("files/create_folder_v2", json!({ "path": p, "autorename": false }))
            .await?;
        if !resp.status().is_success() {
            return Err(AppError::Http(resp.status().to_string()));
        }
        Ok(VfsAttr::dir())
    }

    async fn create(&self, path: &str, _flags: OpenFlags) -> Result<VfsAttr> {
        self.write(path, 0, &[]).await?;
        Ok(VfsAttr::file(0))
    }

    async fn unlink(&self, path: &str) -> Result<()> {
        let p = self.dropbox_path(path);
        let resp = self.rpc("files/delete_v2", json!({ "path": p })).await?;
        if resp.status().as_u16() == 409 {
            return Err(AppError::NotFound(path.into()));
        }
        resp.error_for_status()?;
        Ok(())
    }

    async fn rmdir(&self, path: &str) -> Result<()> {
        self.unlink(path).await
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        let resp = self
            .rpc(
                "files/move_v2",
                json!({
                    "from_path": self.dropbox_path(from),
                    "to_path": self.dropbox_path(to),
                    "autorename": false
                }),
            )
            .await?;
        resp.error_for_status()?;
        Ok(())
    }

    async fn read(&self, path: &str, offset: u64, size: u32) -> Result<Bytes> {
        let token = self.token().await?;
        let arg = json!({ "path": self.dropbox_path(path) });
        let end = offset.saturating_add(u64::from(size).saturating_sub(1));
        let resp = self
            .client
            .post("https://content.dropboxapi.com/2/files/download")
            .bearer_auth(&token)
            .header("Dropbox-API-Arg", arg.to_string())
            .header("Range", format!("bytes={offset}-{end}"))
            .send()
            .await?;
        if resp.status().as_u16() == 409 {
            return Err(AppError::NotFound(path.into()));
        }
        if resp.status().as_u16() == 416 {
            return Ok(Bytes::new());
        }
        Ok(resp.error_for_status()?.bytes().await?)
    }

    async fn write(&self, path: &str, offset: u64, data: &[u8]) -> Result<u32> {
        let payload = if offset == 0 {
            data.to_vec()
        } else {
            let mut buf = match self.read(path, 0, u32::MAX).await {
                Ok(b) => b.to_vec(),
                Err(_) => Vec::new(),
            };
            let need = offset as usize + data.len();
            if buf.len() < need {
                buf.resize(need, 0);
            }
            buf[offset as usize..offset as usize + data.len()].copy_from_slice(data);
            buf
        };
        let token = self.token().await?;
        let arg = json!({
            "path": self.dropbox_path(path),
            "mode": "overwrite",
            "autorename": false,
            "mute": true
        });
        let resp = self
            .client
            .post("https://content.dropboxapi.com/2/files/upload")
            .bearer_auth(&token)
            .header("Dropbox-API-Arg", arg.to_string())
            .header("Content-Type", "application/octet-stream")
            .body(payload)
            .send()
            .await?;
        resp.error_for_status()?;
        let _ = path_name;
        Ok(data.len() as u32)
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
        let resp = self.rpc("users/get_space_usage", json!(null)).await?;
        #[derive(Deserialize)]
        struct Usage {
            used: Option<u64>,
            allocation: Option<Alloc>,
        }
        #[derive(Deserialize)]
        struct Alloc {
            allocated: Option<u64>,
        }
        let usage: Usage = resp.json().await.unwrap_or(Usage {
            used: None,
            allocation: None,
        });
        let mut fs = StatFs::default();
        if let Some(alloc) = usage.allocation.and_then(|a| a.allocated) {
            fs.blocks = alloc / u64::from(fs.bsize);
            let used = usage.used.unwrap_or(0);
            fs.bfree = alloc.saturating_sub(used) / u64::from(fs.bsize);
            fs.bavail = fs.bfree;
        }
        Ok(fs)
    }
}
