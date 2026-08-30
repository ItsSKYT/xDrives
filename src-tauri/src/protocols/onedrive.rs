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

pub struct OneDriveBackend {
    cfg: ConnectionConfig,
    secrets: Mutex<SecretBundle>,
    client: Client,
}

impl OneDriveBackend {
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
        let fresh = oauth::ensure_fresh(Protocol::OneDrive, &self.cfg.extra, &secrets).await?;
        *secrets = fresh;
        secrets
            .access_token
            .clone()
            .ok_or_else(|| AppError::Auth("missing OneDrive access token".into()))
    }

    fn item_url(&self, path: &str) -> String {
        let p = normalize_path(path);
        let base = normalize_path(&self.cfg.remote_path);
        let joined = if base == "/" {
            p
        } else if p == "/" {
            base
        } else {
            format!("{base}{p}")
        };
        if joined == "/" {
            "https://graph.microsoft.com/v1.0/me/drive/root".into()
        } else {
            let encoded = joined
                .trim_start_matches('/')
                .split('/')
                .map(|s| urlencoding::encode(s).into_owned())
                .collect::<Vec<_>>()
                .join("/");
            format!("https://graph.microsoft.com/v1.0/me/drive/root:/{encoded}")
        }
    }

    async fn get_item(&self, path: &str) -> Result<DriveItem> {
        let token = self.token().await?;
        let url = self.item_url(path);
        let resp = self.client.get(&url).bearer_auth(&token).send().await?;
        map_status(resp.status(), path)?;
        Ok(resp.json().await?)
    }
}

#[derive(Deserialize)]
struct DriveItem {
    id: Option<String>,
    name: Option<String>,
    size: Option<u64>,
    #[serde(rename = "lastModifiedDateTime")]
    modified: Option<String>,
    folder: Option<serde_json::Value>,
    file: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct ItemList {
    value: Vec<DriveItem>,
}

fn item_attr(item: &DriveItem) -> VfsAttr {
    let mtime = item
        .modified
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(Utc::now);
    if item.folder.is_some() {
        let mut a = VfsAttr::dir();
        a.mtime = mtime;
        a
    } else {
        let mut a = VfsAttr::file(item.size.unwrap_or(0));
        a.mtime = mtime;
        a
    }
}

fn map_status(status: reqwest::StatusCode, path: &str) -> Result<()> {
    match status.as_u16() {
        200 | 201 | 202 | 204 => Ok(()),
        401 | 403 => Err(AppError::Auth(status.to_string())),
        404 => Err(AppError::NotFound(path.into())),
        409 => Err(AppError::AlreadyExists(path.into())),
        _ if status.is_success() => Ok(()),
        _ => Err(AppError::Http(status.to_string())),
    }
}

#[async_trait]
impl VfsBackend for OneDriveBackend {
    fn name(&self) -> &str {
        "onedrive"
    }

    async fn connect(&self) -> Result<()> {
        self.get_item("/").await.map(|_| ())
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
        Ok(item_attr(&self.get_item(path).await?))
    }

    async fn setattr(&self, path: &str, attr: SetAttr) -> Result<VfsAttr> {
        if let Some(size) = attr.size {
            self.truncate(path, size).await?;
        }
        self.getattr(path).await
    }

    async fn readdir(&self, path: &str) -> Result<Vec<DirEntry>> {
        let token = self.token().await?;
        let url = format!("{}/children", self.item_url(path));
        let resp = self.client.get(url).bearer_auth(&token).send().await?;
        map_status(resp.status(), path)?;
        let list: ItemList = resp.json().await?;
        Ok(list
            .value
            .into_iter()
            .filter_map(|item| {
                let name = item.name.clone()?;
                Some(DirEntry {
                    name,
                    attr: item_attr(&item),
                })
            })
            .collect())
    }

    async fn mkdir(&self, path: &str) -> Result<VfsAttr> {
        let token = self.token().await?;
        let parent = crate::vfs::types::path_parent(path);
        let url = format!("{}/children", self.item_url(&parent));
        let body = json!({
            "name": path_name(path),
            "folder": {},
            "@microsoft.graph.conflictBehavior": "fail"
        });
        let resp = self
            .client
            .post(url)
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await?;
        map_status(resp.status(), path)?;
        let item: DriveItem = resp.json().await?;
        Ok(item_attr(&item))
    }

    async fn create(&self, path: &str, _flags: OpenFlags) -> Result<VfsAttr> {
        self.write(path, 0, &[]).await?;
        Ok(VfsAttr::file(0))
    }

    async fn unlink(&self, path: &str) -> Result<()> {
        let token = self.token().await?;
        let resp = self
            .client
            .delete(self.item_url(path))
            .bearer_auth(&token)
            .send()
            .await?;
        map_status(resp.status(), path)
    }

    async fn rmdir(&self, path: &str) -> Result<()> {
        self.unlink(path).await
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        let token = self.token().await?;
        let parent = crate::vfs::types::path_parent(to);
        let body = json!({
            "name": path_name(to),
            "parentReference": { "path": format!("/drive/root:{}", parent) }
        });
        let resp = self
            .client
            .patch(self.item_url(from))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await?;
        map_status(resp.status(), from)?;
        Ok(())
    }

    async fn read(&self, path: &str, offset: u64, size: u32) -> Result<Bytes> {
        let token = self.token().await?;
        let url = format!("{}/content", self.item_url(path));
        let end = offset.saturating_add(u64::from(size).saturating_sub(1));
        let resp = self
            .client
            .get(url)
            .bearer_auth(&token)
            .header("Range", format!("bytes={offset}-{end}"))
            .send()
            .await?;
        if resp.status().as_u16() == 416 {
            return Ok(Bytes::new());
        }
        map_status(resp.status(), path)?;
        Ok(resp.bytes().await?)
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
        let url = format!(
            "{}/content",
            self.item_url(path)
        );
        let resp = self
            .client
            .put(url)
            .bearer_auth(&token)
            .header("Content-Type", "application/octet-stream")
            .body(payload)
            .send()
            .await?;
        map_status(resp.status(), path)?;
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
        let token = self.token().await?;
        #[derive(Deserialize)]
        struct Drive {
            quota: Option<Quota>,
        }
        #[derive(Deserialize)]
        struct Quota {
            total: Option<u64>,
            remaining: Option<u64>,
        }
        let drive: Drive = self
            .client
            .get("https://graph.microsoft.com/v1.0/me/drive")
            .bearer_auth(&token)
            .send()
            .await?
            .json()
            .await?;
        let mut fs = StatFs::default();
        if let Some(q) = drive.quota {
            if let Some(total) = q.total {
                fs.blocks = total / u64::from(fs.bsize);
            }
            if let Some(rem) = q.remaining {
                fs.bfree = rem / u64::from(fs.bsize);
                fs.bavail = fs.bfree;
            }
        }
        let _ = DriveItem { id: None, name: None, size: None, modified: None, folder: None, file: None }.file;
        Ok(fs)
    }
}
