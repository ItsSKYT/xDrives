//! OneDrive i OneDrive dla Firm (Microsoft Graph).
use super::*;
use crate::oauth::{message, resumable, Api};
use crate::{net, time, Error};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::{Duration, Instant};

const API: &str = "https://graph.microsoft.com/v1.0/me/drive";
const SEL: &str = "name,size,folder,file,package,fileSystemInfo,lastModifiedDateTime,remoteItem";

pub struct OneDrive {
    api: Api,
    root: String,
    /// Tymczasowe adresy pobierania: odczyty omijają dzięki nim API.
    urls: Mutex<HashMap<String, (String, Instant)>>,
}
fn meta(v: &Value) -> Meta {
    let dir = v.get("folder").is_some() || v["remoteItem"].get("folder").is_some() || v.get("package").is_some();
    let t = v["fileSystemInfo"]["lastModifiedDateTime"].as_str().or(v["lastModifiedDateTime"].as_str());
    Meta {
        dir,
        size: if dir { 0 } else { v["size"].as_u64().unwrap_or(0) },
        mtime: t.and_then(time::parse_rfc3339).unwrap_or(0),
    }
}
impl OneDrive {
    pub fn new(api: Api, root: &str) -> Self {
        Self { api, root: root.into(), urls: Mutex::default() }
    }
    fn full(&self, p: &str) -> String {
        match (&self.root[..], p) {
            ("", p) => p.into(),
            (r, "") => r.into(),
            (r, p) => format!("{r}/{p}"),
        }
    }
    /// Adres elementu; `tail` to np. "/children" albo "?select=…".
    fn url(&self, p: &str, tail: &str) -> String {
        let f = self.full(p);
        if f.is_empty() {
            return format!("{API}/root{tail}");
        }
        let sep = if tail.starts_with('/') { ":" } else { "" };
        format!("{API}/root:/{}{sep}{tail}", net::enc_path(&f))
    }
    fn forget(&self, p: &str) {
        let pre = format!("{p}/");
        self.urls.lock().retain(|k, _| k != p && !k.starts_with(&pre));
    }
    async fn patch_item(&self, p: &str, body: Value) -> Result<()> {
        let url = self.url(p, "");
        let b = body.to_string();
        self.api.json(|h| h.patch(&url).header("content-type", "application/json").body(b.clone())).await.map(|_| ())
    }
    async fn delete(&self, p: &str) -> Result<()> {
        self.forget(p);
        let url = self.url(p, "");
        self.api.json(|h| h.delete(&url)).await.map(|_| ())
    }
}
#[async_trait]
impl Backend for OneDrive {
    fn caps(&self) -> Caps {
        Caps { range_write: false, max_read: 8 << 20, read_parallel: 6, upload_parallel: 3 }
    }
    async fn connect(&self) -> Result<()> {
        if self.stat("").await?.dir { Ok(()) } else { Err(Error::NotDir) }
    }
    async fn list(&self, path: &str) -> Result<Vec<Entry>> {
        let mut url = self.url(path, &format!("/children?$top=999&$select={SEL}"));
        let mut out = vec![];
        loop {
            let v = self.api.json(|h| h.get(&url)).await?;
            for x in v["value"].as_array().into_iter().flatten() {
                if let Some(n) = x["name"].as_str() {
                    out.push(Entry { name: n.into(), meta: meta(x) });
                }
            }
            match v["@odata.nextLink"].as_str() {
                Some(n) => url = n.into(),
                None => return Ok(out),
            }
        }
    }
    async fn stat(&self, path: &str) -> Result<Meta> {
        let url = self.url(path, &format!("?$select={SEL}"));
        Ok(meta(&self.api.json(|h| h.get(&url)).await?))
    }
    async fn read(&self, path: &str, off: u64, len: u64) -> Result<Bytes> {
        for attempt in 0..2 {
            let known = self.urls.lock().get(path).filter(|x| x.1.elapsed() < Duration::from_secs(600)).map(|x| x.0.clone());
            let url = match known {
                Some(u) => u,
                None => {
                    let q = self.url(path, "?$select=id,@microsoft.graph.downloadUrl");
                    let v = self.api.json(|h| h.get(&q)).await?;
                    let Some(u) = v["@microsoft.graph.downloadUrl"].as_str() else {
                        // Niektóre konta nie podają adresu: pobieramy przez API.
                        return self.api.range(&self.url(path, "/content"), off, len).await;
                    };
                    self.urls.lock().insert(path.into(), (u.into(), Instant::now()));
                    u.into()
                }
            };
            let r = self.api.http.get(&url).header("range", net::range(off, len)).send().await?;
            let c = r.status().as_u16();
            if c == 416 || (200..300).contains(&c) {
                return net::ranged(r, off, len).await;
            }
            self.forget(path);
            if attempt == 1 {
                return Err(net::http_error(c, &message(&r.text().await.unwrap_or_default())));
            }
        }
        Err(Error::Net("pobieranie".into()))
    }
    async fn put(&self, path: &str, src: &Source) -> Result<Meta> {
        self.forget(path);
        let info = json!({"lastModifiedDateTime": time::rfc3339(src.mtime)});
        if src.size <= 4 << 20 {
            let url = self.url(path, "/content?@microsoft.graph.conflictBehavior=replace");
            self.api
                .json(|h| {
                    h.put(&url)
                        .header("content-type", "application/octet-stream")
                        .header("content-length", src.size)
                        .body(net::body(src, 0, src.size))
                })
                .await?;
            self.patch_item(path, json!({"fileSystemInfo": info})).await?;
            return self.stat(path).await;
        }
        let url = self.url(path, "/createUploadSession");
        let b = json!({"item": {"@microsoft.graph.conflictBehavior": "replace", "fileSystemInfo": info}}).to_string();
        let v = self.api.json(|h| h.post(&url).header("content-type", "application/json").body(b.clone())).await?;
        let up = v["uploadUrl"].as_str().ok_or_else(|| Error::Net("OneDrive nie podał adresu wysyłki".into()))?;
        // Wielokrotność 320 KiB.
        let r = resumable(&self.api.http, up, src, 32 * 320 * 1024, false).await;
        if r.is_err() {
            let _ = self.api.http.delete(up).send().await;
        }
        Ok(meta(&r?))
    }
    async fn mkdir(&self, path: &str) -> Result<()> {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        let url = self.url(dir, "/children");
        let b = json!({"name": name, "folder": {}, "@microsoft.graph.conflictBehavior": "fail"}).to_string();
        self.api.json(|h| h.post(&url).header("content-type", "application/json").body(b.clone())).await.map(|_| ())
    }
    async fn remove_file(&self, path: &str) -> Result<()> {
        self.delete(path).await
    }
    async fn remove_dir(&self, path: &str) -> Result<()> {
        if !self.list(path).await?.is_empty() {
            return Err(Error::NotEmpty);
        }
        self.delete(path).await
    }
    async fn rename(&self, from: &str, to: &str, _dir: bool, replace: bool) -> Result<()> {
        self.forget(from);
        self.forget(to);
        let ((ad, _), (bd, bn)) = (from.rsplit_once('/').unwrap_or(("", from)), to.rsplit_once('/').unwrap_or(("", to)));
        let mut body = json!({"name": bn});
        if ad != bd {
            let f = self.full(bd);
            let p = if f.is_empty() { "/drive/root:".to_string() } else { format!("/drive/root:/{f}") };
            body["parentReference"] = json!({"path": p});
        }
        match self.patch_item(from, body.clone()).await {
            Err(Error::Exists(_)) if replace => {
                // Stary plik trafia do kosza, więc nawet awaria w tym miejscu go nie gubi.
                self.delete(to).await?;
                self.patch_item(from, body).await
            }
            r => r,
        }
    }
    async fn set_mtime(&self, path: &str, t: FileTime) -> Result<()> {
        self.patch_item(path, json!({"fileSystemInfo": {"lastModifiedDateTime": time::rfc3339(t)}})).await
    }
    async fn space(&self) -> Result<Option<(u64, u64)>> {
        let url = format!("{API}?$select=quota");
        let v = self.api.json(|h| h.get(&url)).await?;
        let q = &v["quota"];
        Ok(q["total"].as_u64().filter(|t| *t > 0).map(|t| (t, q["remaining"].as_u64().unwrap_or(0))))
    }
}
