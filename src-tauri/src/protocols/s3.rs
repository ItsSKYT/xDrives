use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use reqwest::Client;
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use tokio::sync::Mutex;

use crate::error::{AppError, Result};
use crate::models::{ConnectionConfig, SecretBundle};
use crate::vfs::backend::VfsBackend;
use crate::vfs::types::{
    normalize_path, path_name, DirEntry, OpenFlags, SetAttr, StatFs, VfsAttr,
};

pub struct S3Backend {
    cfg: ConnectionConfig,
    secrets: SecretBundle,
    client: Client,
    bucket: Mutex<Option<Bucket>>,
}

impl S3Backend {
    pub fn new(cfg: ConnectionConfig, secrets: SecretBundle) -> Result<Self> {
        Ok(Self {
            cfg,
            secrets,
            client: Client::builder()
                .timeout(Duration::from_secs(120))
                .build()?,
            bucket: Mutex::new(None),
        })
    }

    fn credentials(&self) -> Result<Credentials> {
        let key = self
            .cfg
            .extra
            .access_key_id
            .clone()
            .ok_or_else(|| AppError::Auth("S3 access key required".into()))?;
        let secret = self
            .secrets
            .secret_key
            .clone()
            .or_else(|| self.secrets.password.clone())
            .ok_or_else(|| AppError::Auth("S3 secret key required".into()))?;
        Ok(Credentials::new(key, secret))
    }

    fn key_for(&self, path: &str) -> String {
        let base = normalize_path(&self.cfg.remote_path);
        let rel = normalize_path(path);
        let joined = if base == "/" {
            rel
        } else if rel == "/" {
            base
        } else {
            format!("{base}{rel}")
        };
        joined.trim_start_matches('/').to_string()
    }

    async fn bucket(&self) -> Result<Bucket> {
        let mut g = self.bucket.lock().await;
        if let Some(b) = g.clone() {
            return Ok(b);
        }
        let name = self
            .cfg
            .extra
            .bucket
            .clone()
            .ok_or_else(|| AppError::Invalid("S3 bucket required".into()))?;
        let region = self
            .cfg
            .extra
            .region
            .clone()
            .unwrap_or_else(|| "us-east-1".into());
        let endpoint = self
            .cfg
            .extra
            .endpoint
            .clone()
            .or_else(|| self.cfg.host.clone())
            .unwrap_or_else(|| format!("https://s3.{region}.amazonaws.com"));
        let endpoint = if endpoint.starts_with("http") {
            endpoint
        } else {
            format!("https://{endpoint}")
        };
        let url = url::Url::parse(&endpoint)?;
        let style = if self.cfg.extra.path_style {
            UrlStyle::Path
        } else {
            UrlStyle::VirtualHost
        };
        let bucket = Bucket::new(url, style, name, region)
            .map_err(|e| AppError::Invalid(e.to_string()))?;
        *g = Some(bucket.clone());
        Ok(bucket)
    }

    fn prefix_for(&self, path: &str) -> String {
        let key = self.key_for(path);
        if key.is_empty() {
            String::new()
        } else if key.ends_with('/') {
            key
        } else {
            format!("{key}/")
        }
    }
}

#[async_trait]
impl VfsBackend for S3Backend {
    fn name(&self) -> &str {
        "s3"
    }

    async fn connect(&self) -> Result<()> {
        let bucket = self.bucket().await?;
        let creds = self.credentials()?;
        let action = bucket.head_bucket(Some(&creds));
        let url = action.sign(Duration::from_secs(60));
        let resp = self.client.head(url).send().await?;
        if resp.status().is_success() || resp.status().as_u16() == 404 {
            return Ok(());
        }
        if resp.status().as_u16() == 403 || resp.status().as_u16() == 401 {
            return Err(AppError::Auth(resp.status().to_string()));
        }
        Ok(())
    }

    async fn disconnect(&self) -> Result<()> {
        *self.bucket.lock().await = None;
        Ok(())
    }

    async fn is_connected(&self) -> bool {
        self.bucket.lock().await.is_some()
    }

    async fn keepalive(&self) -> Result<()> {
        self.connect().await
    }

    async fn getattr(&self, path: &str) -> Result<VfsAttr> {
        if normalize_path(path) == "/" {
            return Ok(VfsAttr::dir());
        }
        let bucket = self.bucket().await?;
        let creds = self.credentials()?;
        let key = self.key_for(path);
        let action = bucket.head_object(Some(&creds), &key);
        let url = action.sign(Duration::from_secs(60));
        let resp = self.client.head(url).send().await?;
        if resp.status().is_success() {
            let size = resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            return Ok(VfsAttr::file(size));
        }
        let prefix = self.prefix_for(path);
        if self.has_prefix(&prefix).await? {
            return Ok(VfsAttr::dir());
        }
        Err(AppError::NotFound(path.into()))
    }

    async fn setattr(&self, path: &str, attr: SetAttr) -> Result<VfsAttr> {
        if let Some(size) = attr.size {
            self.truncate(path, size).await?;
        }
        self.getattr(path).await
    }

    async fn readdir(&self, path: &str) -> Result<Vec<DirEntry>> {
        let bucket = self.bucket().await?;
        let creds = self.credentials()?;
        let prefix = if normalize_path(path) == "/" {
            self.key_for("/").trim_start_matches('/').to_string()
        } else {
            self.prefix_for(path)
        };
        let prefix = if prefix == "/" { String::new() } else { prefix };
        let mut action = bucket.list_objects_v2(Some(&creds));
        action.with_prefix(&prefix);
        action.query_mut().insert("delimiter", "/");
        let url = action.sign(Duration::from_secs(60));
        let text = self
            .client
            .get(url)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        Ok(parse_list_v2(&text, &prefix))
    }

    async fn mkdir(&self, path: &str) -> Result<VfsAttr> {
        let key = format!("{}/", self.key_for(path).trim_end_matches('/'));
        self.put_object(&key, b"").await?;
        Ok(VfsAttr::dir())
    }

    async fn create(&self, path: &str, _flags: OpenFlags) -> Result<VfsAttr> {
        let key = self.key_for(path);
        self.put_object(&key, b"").await?;
        Ok(VfsAttr::file(0))
    }

    async fn unlink(&self, path: &str) -> Result<()> {
        self.delete_object(&self.key_for(path)).await
    }

    async fn rmdir(&self, path: &str) -> Result<()> {
        let prefix = self.prefix_for(path);
        let children = self.readdir(path).await?;
        if !children.is_empty() {
            return Err(AppError::DirectoryNotEmpty(path.into()));
        }
        self.delete_object(prefix.trim_end_matches('/')).await?;
        let _ = self.delete_object(&prefix).await;
        Ok(())
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        let src = self.key_for(from);
        let dest = self.key_for(to);
        let data = self.get_object(&src, 0, u32::MAX).await?;
        self.put_object(&dest, &data).await?;
        self.delete_object(&src).await
    }

    async fn read(&self, path: &str, offset: u64, size: u32) -> Result<Bytes> {
        let key = self.key_for(path);
        self.get_object(&key, offset, size).await
    }

    async fn write(&self, path: &str, offset: u64, data: &[u8]) -> Result<u32> {
        let key = self.key_for(path);
        if offset == 0 {
            self.put_object(&key, data).await?;
            return Ok(data.len() as u32);
        }
        let existing = match self.get_object(&key, 0, u32::MAX).await {
            Ok(b) => b.to_vec(),
            Err(AppError::NotFound(_)) => Vec::new(),
            Err(e) => return Err(e),
        };
        let mut buf = existing;
        let need = offset as usize + data.len();
        if buf.len() < need {
            buf.resize(need, 0);
        }
        buf[offset as usize..offset as usize + data.len()].copy_from_slice(data);
        self.put_object(&key, &buf).await?;
        Ok(data.len() as u32)
    }

    async fn truncate(&self, path: &str, size: u64) -> Result<()> {
        let key = self.key_for(path);
        let mut buf = match self.get_object(&key, 0, u32::MAX).await {
            Ok(b) => b.to_vec(),
            Err(_) => Vec::new(),
        };
        buf.resize(size as usize, 0);
        self.put_object(&key, &buf).await
    }

    async fn statfs(&self) -> Result<StatFs> {
        Ok(StatFs::default())
    }
}

impl S3Backend {
    async fn has_prefix(&self, prefix: &str) -> Result<bool> {
        let bucket = self.bucket().await?;
        let creds = self.credentials()?;
        let mut action = bucket.list_objects_v2(Some(&creds));
        action.with_prefix(prefix);
        action.with_max_keys(1);
        let url = action.sign(Duration::from_secs(60));
        let text = self.client.get(url).send().await?.text().await?;
        Ok(text.contains("<Key>") || text.contains("<CommonPrefixes>"))
    }

    async fn put_object(&self, key: &str, data: &[u8]) -> Result<()> {
        let bucket = self.bucket().await?;
        let creds = self.credentials()?;
        let mut action = bucket.put_object(Some(&creds), key);
        let url = action.sign(Duration::from_secs(120));
        let mut req = self.client.put(url).body(data.to_vec());
        for (k, v) in action.headers_mut().iter() {
            req = req.header(k, v);
        }
        req.send().await?.error_for_status()?;
        Ok(())
    }

    async fn delete_object(&self, key: &str) -> Result<()> {
        let bucket = self.bucket().await?;
        let creds = self.credentials()?;
        let action = bucket.delete_object(Some(&creds), key);
        let url = action.sign(Duration::from_secs(60));
        self.client.delete(url).send().await?.error_for_status()?;
        Ok(())
    }

    async fn get_object(&self, key: &str, offset: u64, size: u32) -> Result<Bytes> {
        let bucket = self.bucket().await?;
        let creds = self.credentials()?;
        let action = bucket.get_object(Some(&creds), key);
        let url = action.sign(Duration::from_secs(120));
        let mut req = self.client.get(url);
        if size != u32::MAX {
            let end = offset.saturating_add(u64::from(size).saturating_sub(1));
            req = req.header("Range", format!("bytes={offset}-{end}"));
        } else if offset > 0 {
            req = req.header("Range", format!("bytes={offset}-"));
        }
        let resp = req.send().await?;
        if resp.status().as_u16() == 404 {
            return Err(AppError::NotFound(key.into()));
        }
        if resp.status().as_u16() == 416 {
            return Ok(Bytes::new());
        }
        Ok(resp.error_for_status()?.bytes().await?)
    }
}

fn parse_list_v2(xml: &str, prefix: &str) -> Vec<DirEntry> {
    let mut out = Vec::new();
    for p in capture_tags(xml, "Prefix") {
        if p == *prefix {
            continue;
        }
        let name = p
            .trim_end_matches('/')
            .trim_start_matches(prefix)
            .trim_end_matches('/')
            .to_string();
        if name.is_empty() || name.contains('/') {
            continue;
        }
        out.push(DirEntry {
            name,
            attr: VfsAttr::dir(),
        });
    }
    for key in capture_tags(xml, "Key") {
        if key.ends_with('/') {
            continue;
        }
        let rest = key.strip_prefix(prefix).unwrap_or(&key);
        if rest.is_empty() || rest.contains('/') {
            continue;
        }
        let size = 0;
        out.push(DirEntry {
            name: rest.to_string(),
            attr: VfsAttr::file(size),
        });
    }
    let _ = path_name;
    out
}

fn capture_tags(xml: &str, tag: &str) -> Vec<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(s) = rest.find(&open) {
        rest = &rest[s + open.len()..];
        if let Some(e) = rest.find(&close) {
            out.push(rest[..e].to_string());
            rest = &rest[e + close.len()..];
        } else {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_list() {
        let xml = r#"<ListBucketResult>
<CommonPrefixes><Prefix>photos/</Prefix></CommonPrefixes>
<Contents><Key>photos/a.jpg</Key></Contents>
<Contents><Key>readme.txt</Key></Contents>
</ListBucketResult>"#;
        let entries = parse_list_v2(xml, "");
        assert!(entries.iter().any(|e| e.name == "readme.txt"));
    }
}
