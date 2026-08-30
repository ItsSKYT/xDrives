use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE};
use reqwest::{Client, Method, StatusCode};
use tokio::sync::Mutex;

use crate::error::{AppError, Result};
use crate::models::{ConnectionConfig, SecretBundle};
use crate::vfs::backend::VfsBackend;
use crate::vfs::types::{
    normalize_path, DirEntry, OpenFlags, SetAttr, StatFs, VfsAttr,
};

pub struct WebDavBackend {
    cfg: ConnectionConfig,
    secrets: SecretBundle,
    client: Client,
    connected: Mutex<bool>,
}

impl WebDavBackend {
    pub fn new(cfg: ConnectionConfig, secrets: SecretBundle) -> Result<Self> {
        let mut headers = HeaderMap::new();
        headers.insert("User-Agent", HeaderValue::from_static("xDrives/1.0"));
        let client = Client::builder()
            .default_headers(headers)
            .timeout(Duration::from_secs(60))
            .connect_timeout(Duration::from_secs(20))
            .build()?;
        Ok(Self {
            cfg,
            secrets,
            client,
            connected: Mutex::new(false),
        })
    }

    fn base_url(&self) -> Result<url::Url> {
        let host = self
            .cfg
            .host
            .clone()
            .ok_or_else(|| AppError::Invalid("WebDAV host required".into()))?;
        let https = self.cfg.extra.webdav_https || self.cfg.port.unwrap_or(443) == 443;
        let scheme = if https { "https" } else { "http" };
        let port = self.cfg.port.unwrap_or(if https { 443 } else { 80 });
        let mut base = if host.starts_with("http://") || host.starts_with("https://") {
            url::Url::parse(&host)?
        } else {
            url::Url::parse(&format!("{scheme}://{host}:{port}"))?
        };
        let remote = normalize_path(&self.cfg.remote_path);
        if remote != "/" {
            let mut p = base.path().trim_end_matches('/').to_string();
            p.push_str(&remote);
            if !p.ends_with('/') {
                p.push('/');
            }
            base.set_path(&p);
        }
        Ok(base)
    }

    fn url_for(&self, path: &str) -> Result<String> {
        let mut base = self.base_url()?;
        let rel = normalize_path(path);
        if rel != "/" {
            let mut p = base.path().trim_end_matches('/').to_string();
            p.push_str(&rel);
            base.set_path(&p);
        }
        Ok(base.to_string())
    }

    fn apply_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match (
            self.cfg.username.as_deref(),
            self.secrets.password.as_deref(),
        ) {
            (Some(u), Some(p)) => req.basic_auth(u, Some(p)),
            _ => req,
        }
    }

    async fn propfind(&self, path: &str, depth: &str) -> Result<Vec<DavEntry>> {
        let url = self.url_for(path)?;
        let body = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:">
  <d:prop>
    <d:displayname/>
    <d:getcontentlength/>
    <d:getlastmodified/>
    <d:creationdate/>
    <d:resourcetype/>
  </d:prop>
</d:propfind>"#;
        let resp = self
            .apply_auth(self.client.request(Method::from_bytes(b"PROPFIND").unwrap(), &url))
            .header("Depth", depth)
            .header(CONTENT_TYPE, "application/xml")
            .body(body)
            .send()
            .await?;
        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Err(AppError::NotFound(path.into()));
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(AppError::Auth(status.to_string()));
        }
        if !(status.is_success() || status.as_u16() == 207) {
            return Err(AppError::Http(format!("PROPFIND {status}")));
        }
        let xml = resp.text().await?;
        parse_multistatus(&xml, &url)
    }
}

#[derive(Clone)]
struct DavEntry {
    href: String,
    name: String,
    is_dir: bool,
    size: u64,
    mtime: DateTime<Utc>,
}

fn parse_multistatus(xml: &str, request_url: &str) -> Result<Vec<DavEntry>> {
    let lower = xml.replace("D:", "d:").replace("DAV:", "dav:");
    let mut entries = Vec::new();
    for block in split_responses(&lower) {
        let href = extract_tag(&block, "href").unwrap_or_default();
        if href.is_empty() {
            continue;
        }
        let is_dir = block.contains("<d:collection")
            || block.contains("<d:collection/>")
            || href.ends_with('/');
        let size = extract_tag(&block, "getcontentlength")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let mtime = extract_tag(&block, "getlastmodified")
            .and_then(|s| httpdate::parse_http_date(&s).ok())
            .map(DateTime::<Utc>::from)
            .unwrap_or_else(Utc::now);
        let display = extract_tag(&block, "displayname").unwrap_or_default();
        let name = if display.is_empty() {
            href_name(&href)
        } else {
            display
        };
        entries.push(DavEntry {
            href,
            name,
            is_dir,
            size,
            mtime,
        });
    }
    if entries.is_empty() {
        entries.push(DavEntry {
            href: request_url.into(),
            name: String::new(),
            is_dir: true,
            size: 0,
            mtime: Utc::now(),
        });
    }
    Ok(entries)
}

fn split_responses(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let start_tag = "<d:response";
    let end_tag = "</d:response>";
    let mut rest = xml;
    while let Some(s) = rest.find(start_tag) {
        rest = &rest[s..];
        if let Some(e) = rest.find(end_tag) {
            out.push(rest[..e + end_tag.len()].to_string());
            rest = &rest[e + end_tag.len()..];
        } else {
            break;
        }
    }
    out
}

fn extract_tag(block: &str, tag: &str) -> Option<String> {
    let open = format!("<d:{tag}");
    let close = format!("</d:{tag}>");
    let idx = block.find(&open)?;
    let after = &block[idx..];
    let gt = after.find('>')?;
    if after[..gt].ends_with('/') {
        return None;
    }
    let inner = &after[gt + 1..];
    let end = inner.find(&close)?;
    Some(inner[..end].trim().to_string())
}

fn href_name(href: &str) -> String {
    let trimmed = href.trim_end_matches('/');
    urlencoding::decode(trimmed.rsplit('/').next().unwrap_or(""))
        .unwrap_or_default()
        .into_owned()
}

fn to_attr(e: &DavEntry) -> VfsAttr {
    if e.is_dir {
        let mut a = VfsAttr::dir();
        a.mtime = e.mtime;
        a.ctime = e.mtime;
        a
    } else {
        let mut a = VfsAttr::file(e.size);
        a.mtime = e.mtime;
        a.ctime = e.mtime;
        a
    }
}

#[async_trait]
impl VfsBackend for WebDavBackend {
    fn name(&self) -> &str {
        "webdav"
    }

    async fn connect(&self) -> Result<()> {
        self.propfind("/", "0").await?;
        *self.connected.lock().await = true;
        Ok(())
    }

    async fn disconnect(&self) -> Result<()> {
        *self.connected.lock().await = false;
        Ok(())
    }

    async fn is_connected(&self) -> bool {
        *self.connected.lock().await
    }

    async fn keepalive(&self) -> Result<()> {
        self.propfind("/", "0").await.map(|_| ())
    }

    async fn getattr(&self, path: &str) -> Result<VfsAttr> {
        let entries = self.propfind(path, "0").await?;
        let e = entries
            .first()
            .ok_or_else(|| AppError::NotFound(path.into()))?;
        Ok(to_attr(e))
    }

    async fn setattr(&self, path: &str, attr: SetAttr) -> Result<VfsAttr> {
        if let Some(size) = attr.size {
            self.truncate(path, size).await?;
        }
        self.getattr(path).await
    }

    async fn readdir(&self, path: &str) -> Result<Vec<DirEntry>> {
        let entries = self.propfind(path, "1").await?;
        let self_href = entries.first().map(|e| e.href.clone()).unwrap_or_default();
        Ok(entries
            .into_iter()
            .skip(1)
            .filter(|e| e.href != self_href && !e.name.is_empty() && e.name != ".")
            .map(|e| DirEntry {
                name: e.name.clone(),
                attr: to_attr(&e),
            })
            .collect())
    }

    async fn mkdir(&self, path: &str) -> Result<VfsAttr> {
        let url = self.url_for(path)?;
        let resp = self
            .apply_auth(self.client.request(Method::from_bytes(b"MKCOL").unwrap(), url))
            .send()
            .await?;
        if resp.status() == StatusCode::METHOD_NOT_ALLOWED
            || resp.status() == StatusCode::CONFLICT
        {
            return Err(AppError::AlreadyExists(path.into()));
        }
        if !resp.status().is_success() && resp.status() != StatusCode::CREATED {
            return Err(AppError::Http(format!("MKCOL {}", resp.status())));
        }
        Ok(VfsAttr::dir())
    }

    async fn create(&self, path: &str, _flags: OpenFlags) -> Result<VfsAttr> {
        self.write(path, 0, &[]).await?;
        Ok(VfsAttr::file(0))
    }

    async fn unlink(&self, path: &str) -> Result<()> {
        self.delete(path).await
    }

    async fn rmdir(&self, path: &str) -> Result<()> {
        self.delete(path).await
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        let src = self.url_for(from)?;
        let dest = self.url_for(to)?;
        let resp = self
            .apply_auth(self.client.request(Method::from_bytes(b"MOVE").unwrap(), src))
            .header("Destination", dest)
            .header("Overwrite", "T")
            .send()
            .await?;
        if !resp.status().is_success() && resp.status() != StatusCode::CREATED {
            return Err(AppError::Http(format!("MOVE {}", resp.status())));
        }
        Ok(())
    }

    async fn read(&self, path: &str, offset: u64, size: u32) -> Result<Bytes> {
        let url = self.url_for(path)?;
        let end = offset.saturating_add(u64::from(size).saturating_sub(1));
        let resp = self
            .apply_auth(self.client.get(url))
            .header("Range", format!("bytes={offset}-{end}"))
            .send()
            .await?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Err(AppError::NotFound(path.into()));
        }
        if resp.status() == StatusCode::RANGE_NOT_SATISFIABLE {
            return Ok(Bytes::new());
        }
        let bytes = resp.error_for_status()?.bytes().await?;
        Ok(bytes)
    }

    async fn write(&self, path: &str, offset: u64, data: &[u8]) -> Result<u32> {
        if offset == 0 {
            let url = self.url_for(path)?;
            let resp = self
                .apply_auth(self.client.put(url))
                .header(CONTENT_TYPE, "application/octet-stream")
                .body(data.to_vec())
                .send()
                .await?;
            if !resp.status().is_success() && resp.status() != StatusCode::CREATED {
                return Err(AppError::Http(format!("PUT {}", resp.status())));
            }
            return Ok(data.len() as u32);
        }
        let existing = match self.read(path, 0, u32::MAX).await {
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
        self.write(path, 0, &buf).await?;
        Ok(data.len() as u32)
    }

    async fn truncate(&self, path: &str, size: u64) -> Result<()> {
        let current = match self.read(path, 0, u32::MAX).await {
            Ok(b) => b.to_vec(),
            Err(AppError::NotFound(_)) => Vec::new(),
            Err(e) => return Err(e),
        };
        let mut buf = current;
        buf.resize(size as usize, 0);
        self.write(path, 0, &buf).await?;
        Ok(())
    }

    async fn statfs(&self) -> Result<StatFs> {
        Ok(StatFs::default())
    }
}

impl WebDavBackend {
    async fn delete(&self, path: &str) -> Result<()> {
        let url = self.url_for(path)?;
        let resp = self.apply_auth(self.client.delete(url)).send().await?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Err(AppError::NotFound(path.into()));
        }
        if !resp.status().is_success() && resp.status() != StatusCode::NO_CONTENT {
            return Err(AppError::Http(format!("DELETE {}", resp.status())));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sample_multistatus() {
        let xml = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:">
 <d:response><d:href>/dav/</d:href><d:propstat><d:prop>
  <d:resourcetype><d:collection/></d:resourcetype>
  <d:displayname>dav</d:displayname>
 </d:prop></d:propstat></d:response>
 <d:response><d:href>/dav/file.txt</d:href><d:propstat><d:prop>
  <d:getcontentlength>12</d:getcontentlength>
  <d:displayname>file.txt</d:displayname>
  <d:resourcetype/>
 </d:prop></d:propstat></d:response>
</d:multistatus>"#;
        let entries = parse_multistatus(xml, "/dav/").unwrap();
        assert!(entries.len() >= 2);
        assert!(entries.iter().any(|e| e.name == "file.txt" && e.size == 12));
    }
}
