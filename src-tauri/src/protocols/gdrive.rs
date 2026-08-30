use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use reqwest::Client;
use serde::Deserialize;
use tokio::sync::Mutex as AsyncMutex;

use crate::error::{AppError, Result};
use crate::models::{ConnectionConfig, Protocol, SecretBundle};
use crate::oauth;
use crate::vfs::backend::VfsBackend;
use crate::vfs::types::{
    join_path, normalize_path, path_name, path_parent, DirEntry, OpenFlags, SetAttr, StatFs,
    VfsAttr,
};

#[derive(Clone)]
struct Node {
    id: String,
    name: String,
    is_dir: bool,
    size: u64,
    mtime: DateTime<Utc>,
}

pub struct GDriveBackend {
    cfg: ConnectionConfig,
    secrets: AsyncMutex<SecretBundle>,
    client: Client,
    ids: Mutex<HashMap<String, Node>>,
}

impl GDriveBackend {
    pub fn new(cfg: ConnectionConfig, secrets: SecretBundle) -> Result<Self> {
        let mut ids = HashMap::new();
        ids.insert(
            "/".into(),
            Node {
                id: "root".into(),
                name: "/".into(),
                is_dir: true,
                size: 0,
                mtime: Utc::now(),
            },
        );
        Ok(Self {
            cfg,
            secrets: AsyncMutex::new(secrets),
            client: Client::builder()
                .timeout(Duration::from_secs(120))
                .build()?,
            ids: Mutex::new(ids),
        })
    }

    async fn token(&self) -> Result<String> {
        let mut secrets = self.secrets.lock().await;
        let fresh = oauth::ensure_fresh(Protocol::GoogleDrive, &self.cfg.extra, &secrets).await?;
        *secrets = fresh;
        secrets
            .access_token
            .clone()
            .ok_or_else(|| AppError::Auth("missing Google access token".into()))
    }

    async fn get_json<T: for<'de> Deserialize<'de>>(&self, url: &str) -> Result<T> {
        let token = self.token().await?;
        let resp = self
            .client
            .get(url)
            .bearer_auth(&token)
            .send()
            .await?;
        if resp.status().as_u16() == 401 {
            return Err(AppError::Auth("google unauthorized".into()));
        }
        if resp.status().as_u16() == 404 {
            return Err(AppError::NotFound(url.into()));
        }
        Ok(resp.error_for_status()?.json().await?)
    }

    fn node(&self, path: &str) -> Result<Node> {
        let p = normalize_path(path);
        self.ids
            .lock()
            .get(&p)
            .cloned()
            .ok_or_else(|| AppError::NotFound(p))
    }

    async fn resolve(&self, path: &str) -> Result<Node> {
        let path = normalize_path(path);
        if let Ok(n) = self.node(&path) {
            return Ok(n);
        }
        let mut cursor = "/".to_string();
        let mut parent = self.node("/")?;
        let rel = path.trim_start_matches('/');
        if rel.is_empty() {
            return Ok(parent);
        }
        for part in rel.split('/') {
            let children = self.list_children(&parent, &cursor).await?;
            let child_path = join_path(&cursor, part)?;
            let child = children
                .into_iter()
                .find(|c| c.name == part)
                .ok_or_else(|| AppError::NotFound(child_path.clone()))?;
            cursor = child_path;
            parent = child.clone();
            self.ids.lock().insert(cursor.clone(), child);
        }
        self.node(&path)
    }

    async fn list_dir(&self, path: &str) -> Result<Vec<Node>> {
        let parent = self.resolve(path).await?;
        if !parent.is_dir {
            return Err(AppError::NotADirectory(path.into()));
        }
        self.list_children(&parent, path).await
    }

    async fn list_children(&self, parent: &Node, path: &str) -> Result<Vec<Node>> {
        let encoded_q = urlencoding::encode(&format!(
            "'{}' in parents and trashed = false",
            parent.id
        ))
        .into_owned();
        let mut page_token = String::new();
        let mut nodes = Vec::new();
        loop {
            let mut url = format!(
                "https://www.googleapis.com/drive/v3/files?q={encoded_q}&fields=nextPageToken,files(id,name,mimeType,size,modifiedTime,parents)&pageSize=1000&supportsAllDrives=true&includeItemsFromAllDrives=true"
            );
            if !page_token.is_empty() {
                url.push_str("&pageToken=");
                url.push_str(&urlencoding::encode(&page_token));
            }
            let listing: FileList = self.get_json(&url).await?;
            for f in listing.files {
                let is_dir = f.mime_type == "application/vnd.google-apps.folder";
                let size = f.size.and_then(|s| s.parse().ok()).unwrap_or(0);
                let mtime = f
                    .modified_time
                    .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
                    .map(|d| d.with_timezone(&Utc))
                    .unwrap_or_else(Utc::now);
                let node = Node {
                    id: f.id,
                    name: f.name.clone(),
                    is_dir,
                    size,
                    mtime,
                };
                let child_path = join_path(path, &f.name)?;
                self.ids.lock().insert(child_path, node.clone());
                nodes.push(node);
            }
            match listing.next_page_token {
                Some(t) if !t.is_empty() => page_token = t,
                _ => break,
            }
        }
        Ok(nodes)
    }

    async fn upload(&self, path: &str, data: &[u8], existing: Option<&Node>) -> Result<Node> {
        let token = self.token().await?;
        if let Some(node) = existing {
            let url = format!(
                "https://www.googleapis.com/upload/drive/v3/files/{}?uploadType=media",
                node.id
            );
            self.client
                .patch(url)
                .bearer_auth(&token)
                .header("Content-Type", "application/octet-stream")
                .body(data.to_vec())
                .send()
                .await?
                .error_for_status()?;
            let mut n = node.clone();
            n.size = data.len() as u64;
            n.mtime = Utc::now();
            self.ids.lock().insert(normalize_path(path), n.clone());
            return Ok(n);
        }
        let parent = self.resolve(&path_parent(path)).await?;
        let name = path_name(path);
        let meta = serde_json::json!({
            "name": name,
            "parents": [parent.id],
        });
        let url = "https://www.googleapis.com/upload/drive/v3/files?uploadType=multipart";
        let boundary = format!("xdrives{}", uuid::Uuid::new_v4().simple());
        let mut body = Vec::new();
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(b"Content-Type: application/json; charset=UTF-8\r\n\r\n");
        body.extend_from_slice(meta.to_string().as_bytes());
        body.extend_from_slice(b"\r\n");
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
        body.extend_from_slice(data);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let resp: DriveFile = self
            .client
            .post(url)
            .bearer_auth(&token)
            .header(
                "Content-Type",
                format!("multipart/related; boundary={boundary}"),
            )
            .body(body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let node = Node {
            id: resp.id,
            name: resp.name,
            is_dir: false,
            size: data.len() as u64,
            mtime: Utc::now(),
        };
        self.ids.lock().insert(normalize_path(path), node.clone());
        Ok(node)
    }
}

#[derive(Deserialize)]
struct FileList {
    files: Vec<DriveFile>,
    #[serde(rename = "nextPageToken")]
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct DriveFile {
    id: String,
    name: String,
    #[serde(rename = "mimeType", default)]
    mime_type: String,
    size: Option<String>,
    #[serde(rename = "modifiedTime")]
    modified_time: Option<String>,
}

fn node_attr(n: &Node) -> VfsAttr {
    if n.is_dir {
        let mut a = VfsAttr::dir();
        a.mtime = n.mtime;
        a
    } else {
        let mut a = VfsAttr::file(n.size);
        a.mtime = n.mtime;
        a
    }
}

#[async_trait]
impl VfsBackend for GDriveBackend {
    fn name(&self) -> &str {
        "gdrive"
    }

    async fn connect(&self) -> Result<()> {
        let _ = self.token().await?;
        let url = "https://www.googleapis.com/drive/v3/files/root?fields=id,name";
        let _: DriveFile = self.get_json(url).await?;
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
        Ok(node_attr(&self.resolve(path).await?))
    }

    async fn setattr(&self, path: &str, attr: SetAttr) -> Result<VfsAttr> {
        if let Some(size) = attr.size {
            self.truncate(path, size).await?;
        }
        self.getattr(path).await
    }

    async fn readdir(&self, path: &str) -> Result<Vec<DirEntry>> {
        let nodes = self.list_dir(path).await?;
        Ok(nodes
            .into_iter()
            .map(|n| DirEntry {
                name: n.name.clone(),
                attr: node_attr(&n),
            })
            .collect())
    }

    async fn mkdir(&self, path: &str) -> Result<VfsAttr> {
        let parent = self.resolve(&path_parent(path)).await?;
        let token = self.token().await?;
        let body = serde_json::json!({
            "name": path_name(path),
            "mimeType": "application/vnd.google-apps.folder",
            "parents": [parent.id],
        });
        let resp: DriveFile = self
            .client
            .post("https://www.googleapis.com/drive/v3/files")
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let node = Node {
            id: resp.id,
            name: resp.name,
            is_dir: true,
            size: 0,
            mtime: Utc::now(),
        };
        self.ids.lock().insert(normalize_path(path), node.clone());
        Ok(node_attr(&node))
    }

    async fn create(&self, path: &str, _flags: OpenFlags) -> Result<VfsAttr> {
        let node = self.upload(path, &[], None).await?;
        Ok(node_attr(&node))
    }

    async fn unlink(&self, path: &str) -> Result<()> {
        let node = self.resolve(path).await?;
        let token = self.token().await?;
        self.client
            .delete(format!(
                "https://www.googleapis.com/drive/v3/files/{}",
                node.id
            ))
            .bearer_auth(&token)
            .send()
            .await?
            .error_for_status()?;
        self.ids.lock().remove(&normalize_path(path));
        Ok(())
    }

    async fn rmdir(&self, path: &str) -> Result<()> {
        self.unlink(path).await
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        let node = self.resolve(from).await?;
        let token = self.token().await?;
        let new_parent = path_parent(to);
        let old_parent = path_parent(from);
        let mut url = format!(
            "https://www.googleapis.com/drive/v3/files/{}?supportsAllDrives=true",
            node.id
        );
        if new_parent != old_parent {
            let np = self.resolve(&new_parent).await?;
            let op = self.resolve(&old_parent).await?;
            url = format!("{url}&addParents={}&removeParents={}", np.id, op.id);
        }
        let body = serde_json::json!({ "name": path_name(to) });
        self.client
            .patch(url)
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
        let mut ids = self.ids.lock();
        if let Some(mut n) = ids.remove(&normalize_path(from)) {
            n.name = path_name(to).to_string();
            ids.insert(normalize_path(to), n);
        }
        Ok(())
    }

    async fn read(&self, path: &str, offset: u64, size: u32) -> Result<Bytes> {
        let node = self.resolve(path).await?;
        if node.is_dir {
            return Err(AppError::IsADirectory(path.into()));
        }
        let token = self.token().await?;
        let url = format!(
            "https://www.googleapis.com/drive/v3/files/{}?alt=media",
            node.id
        );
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
        Ok(resp.error_for_status()?.bytes().await?)
    }

    async fn write(&self, path: &str, offset: u64, data: &[u8]) -> Result<u32> {
        let existing = self.resolve(path).await.ok();
        let mut buf = if offset == 0 {
            data.to_vec()
        } else {
            let mut current = match self.read(path, 0, u32::MAX).await {
                Ok(b) => b.to_vec(),
                Err(_) => Vec::new(),
            };
            let need = offset as usize + data.len();
            if current.len() < need {
                current.resize(need, 0);
            }
            current[offset as usize..offset as usize + data.len()].copy_from_slice(data);
            current
        };
        if offset == 0 {
            buf = data.to_vec();
        }
        self.upload(path, &buf, existing.as_ref()).await?;
        Ok(data.len() as u32)
    }

    async fn truncate(&self, path: &str, size: u64) -> Result<()> {
        let mut buf = match self.read(path, 0, u32::MAX).await {
            Ok(b) => b.to_vec(),
            Err(_) => Vec::new(),
        };
        buf.resize(size as usize, 0);
        let existing = self.resolve(path).await.ok();
        self.upload(path, &buf, existing.as_ref()).await?;
        Ok(())
    }

    async fn statfs(&self) -> Result<StatFs> {
        let token = self.token().await?;
        #[derive(Deserialize)]
        struct About {
            storage_quota: Option<Quota>,
        }
        #[derive(Deserialize)]
        struct Quota {
            limit: Option<String>,
            usage: Option<String>,
        }
        let about: About = self
            .client
            .get("https://www.googleapis.com/drive/v3/about?fields=storageQuota")
            .bearer_auth(&token)
            .send()
            .await?
            .json()
            .await
            .unwrap_or(About {
                storage_quota: None,
            });
        let mut fs = StatFs::default();
        if let Some(q) = about.storage_quota {
            let limit = q.limit.and_then(|s| s.parse().ok()).unwrap_or(0);
            let usage = q.usage.and_then(|s| s.parse().ok()).unwrap_or(0);
            if limit > 0 {
                fs.blocks = limit / u64::from(fs.bsize);
                fs.bfree = limit.saturating_sub(usage) / u64::from(fs.bsize);
                fs.bavail = fs.bfree;
            }
        }
        Ok(fs)
    }
}
