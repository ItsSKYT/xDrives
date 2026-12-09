//! Google Drive (API v3). Pliki mają identyfikatory, a nie ścieżki, więc trzymamy mapę ścieżka → id.
use super::*;
use crate::oauth::{resumable, Api};
use crate::{net, time, Error};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashMap;

const API: &str = "https://www.googleapis.com/drive/v3/files";
const UP: &str = "https://www.googleapis.com/upload/drive/v3/files";
const FIELDS: &str = "id,name,mimeType,size,modifiedTime,webViewLink,shortcutDetails";
const DIR: &str = "application/vnd.google-apps.folder";
const ALL: &str = "supportsAllDrives=true";

/// Wykonuje operację na elemencie, a gdy zapamiętany identyfikator okaże się nieaktualny, szuka go od nowa.
macro_rules! with {
    ($me:ident, $p:expr, |$i:ident| $body:block) => {{
        let mut first = true;
        loop {
            let $i = $me.find($p).await?;
            let own = $i.own.clone();
            let r: Result<_> = async { $body }.await;
            match r {
                Err(Error::NotFound(m)) if first => {
                    first = false;
                    $me.forget($p);
                    match $me.find($p).await {
                        Ok(j) if j.own != own => {}
                        Ok(_) => break Err(Error::NotFound(m)),
                        Err(e) => break Err(e),
                    }
                }
                r => break r,
            }
        }
    }};
}

#[derive(Clone, Debug)]
struct Item {
    /// Identyfikator treści (dla skrótu: pliku docelowego).
    id: String,
    /// Identyfikator wpisu w tym katalogu.
    own: String,
    meta: Meta,
    /// Dokument Google: zamiast treści pokazujemy skrót internetowy.
    link: Option<String>,
}
pub struct GDrive {
    api: Api,
    root: String,
    ids: Mutex<HashMap<String, Item>>,
}
fn up(p: &str) -> (&str, &str) {
    p.rsplit_once('/').unwrap_or(("", p))
}
fn shortcut(url: &str) -> String {
    format!("[InternetShortcut]\r\nURL={url}\r\n")
}
/// Nazwa pokazywana w systemie i opis wpisu.
fn item(v: &Value) -> Option<(String, Item)> {
    let mut name = v["name"].as_str()?.replace('/', "／");
    let own = v["id"].as_str()?.to_string();
    let mut mime = v["mimeType"].as_str()?.to_string();
    let mut id = own.clone();
    if mime.ends_with(".shortcut") {
        let d = &v["shortcutDetails"];
        id = d["targetId"].as_str()?.into();
        mime = d["targetMimeType"].as_str()?.into();
    }
    let dir = mime == DIR;
    let mut size = v["size"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0);
    let mut link = None;
    if !dir && mime.starts_with("application/vnd.google-apps.") {
        let s = shortcut(v["webViewLink"].as_str()?);
        size = s.len() as u64;
        link = Some(s);
        name.push_str(".url");
    } else if !dir && id != own {
        // Skrót do zwykłego pliku nie podaje rozmiaru celu.
        let s = shortcut(&format!("https://drive.google.com/open?id={id}"));
        size = s.len() as u64;
        link = Some(s);
        name.push_str(".url");
    }
    let mtime = v["modifiedTime"].as_str().and_then(time::parse_rfc3339).unwrap_or(0);
    Some((name, Item { id, own, meta: Meta { dir, size, mtime }, link }))
}
impl GDrive {
    pub fn new(api: Api, root: &str) -> Self {
        Self { api, root: root.into(), ids: Mutex::default() }
    }
    fn full(&self, p: &str) -> String {
        match (&self.root[..], p) {
            ("", p) => p.into(),
            (r, "") => r.into(),
            (r, p) => format!("{r}/{p}"),
        }
    }
    fn top() -> Item {
        Item { id: "root".into(), own: "root".into(), meta: Meta { dir: true, ..Default::default() }, link: None }
    }
    /// `p` to pełna ścieżka od korzenia Dysku.
    async fn find(&self, p: &str) -> Result<Item> {
        if p.is_empty() {
            return Ok(Self::top());
        }
        if let Some(i) = self.ids.lock().get(p) {
            return Ok(i.clone());
        }
        let mut cur = Self::top();
        let mut path = String::new();
        for c in p.split('/') {
            let next = if path.is_empty() { c.to_string() } else { format!("{path}/{c}") };
            let known = self.ids.lock().get(&next).cloned();
            cur = match known {
                Some(i) => i,
                None => {
                    let v = self.children(&cur.id).await?;
                    let hit = v.into_iter().find(|x| x.0 == c).map(|x| x.1);
                    let hit = hit.ok_or_else(|| Error::NotFound(p.into()))?;
                    self.ids.lock().insert(next.clone(), hit.clone());
                    hit
                }
            };
            path = next;
        }
        Ok(cur)
    }
    async fn children(&self, id: &str) -> Result<Vec<(String, Item)>> {
        let q = format!("'{id}' in parents and trashed=false");
        let mut out: HashMap<String, Item> = HashMap::new();
        let mut page = String::new();
        loop {
            let f = format!("nextPageToken,files({FIELDS})");
            let mut a = vec![
                ("q", &q[..]),
                ("fields", &f),
                ("pageSize", "1000"),
                ("supportsAllDrives", "true"),
                ("includeItemsFromAllDrives", "true"),
            ];
            if !page.is_empty() {
                a.push(("pageToken", &page));
            }
            let url = format!("{API}?{}", net::query(&a));
            let v = self.api.json(|h| h.get(&url)).await?;
            for x in v["files"].as_array().into_iter().flatten() {
                let Some((n, i)) = item(x) else { continue };
                // Dysk Google pozwala na kilka plików o tej samej nazwie: pokazujemy najnowszy.
                match out.get(&n) {
                    Some(o) if o.meta.mtime >= i.meta.mtime => {}
                    _ => {
                        out.insert(n, i);
                    }
                }
            }
            match v["nextPageToken"].as_str() {
                Some(t) => page = t.into(),
                None => return Ok(out.into_iter().collect()),
            }
        }
    }
    fn forget(&self, p: &str) {
        let pre = format!("{p}/");
        self.ids.lock().retain(|k, _| k != p && !k.starts_with(&pre));
    }
    async fn patch_meta(&self, own: &str, q: &str, body: Value) -> Result<Value> {
        let url = format!("{API}/{own}?{ALL}&fields={FIELDS}{q}");
        let b = body.to_string();
        self.api.json(|h| h.patch(&url).header("content-type", "application/json").body(b.clone())).await
    }
    async fn trash(&self, own: &str) -> Result<()> {
        self.patch_meta(own, "", json!({"trashed": true})).await.map(|_| ())
    }
}
#[async_trait]
impl Backend for GDrive {
    fn caps(&self) -> Caps {
        Caps { range_write: false, max_read: 8 << 20, read_parallel: 6, upload_parallel: 3 }
    }
    async fn connect(&self) -> Result<()> {
        let i = self.find(&self.full("")).await?;
        if i.id == "root" {
            let url = format!("{API}/root?fields=id");
            self.api.json(|h| h.get(&url)).await?;
        }
        if i.meta.dir { Ok(()) } else { Err(Error::NotDir) }
    }
    async fn list(&self, path: &str) -> Result<Vec<Entry>> {
        let p = self.full(path);
        let v = with!(self, &p, |i| { self.children(&i.id).await })?;
        let mut g = self.ids.lock();
        let pre = if p.is_empty() { String::new() } else { format!("{p}/") };
        Ok(v.into_iter()
            .map(|(n, i)| {
                let e = Entry { name: n.clone(), meta: i.meta };
                g.insert(format!("{pre}{n}"), i);
                e
            })
            .collect())
    }
    async fn stat(&self, path: &str) -> Result<Meta> {
        let p = self.full(path);
        if p.is_empty() {
            return Ok(Self::top().meta);
        }
        with!(self, &p, |i| {
            let url = format!("{API}/{}?{ALL}&fields={FIELDS},trashed", i.own);
            let v = self.api.json(|h| h.get(&url)).await?;
            if v["trashed"] == true {
                return Err(Error::NotFound(p.clone()));
            }
            item(&v).map(|x| x.1.meta).ok_or_else(|| Error::NotFound(p.clone()))
        })
    }
    async fn read(&self, path: &str, off: u64, len: u64) -> Result<Bytes> {
        let p = self.full(path);
        with!(self, &p, |i| {
            if let Some(l) = &i.link {
                let b = l.as_bytes();
                let a = (off as usize).min(b.len());
                return Ok(Bytes::copy_from_slice(&b[a..(a + len as usize).min(b.len())]));
            }
            let url = format!("{API}/{}?alt=media&acknowledgeAbuse=false&{ALL}", i.id);
            self.api.range(&url, off, len).await
        })
    }
    async fn put(&self, path: &str, src: &Source) -> Result<Meta> {
        let p = self.full(path);
        let (dir, name) = up(&p);
        let time = time::rfc3339(src.mtime);
        let old = match self.find(&p).await {
            Ok(i) if i.link.is_some() => return Err(Error::Denied("dokument Google edytuje się w przeglądarce".into())),
            Ok(i) => Some(i),
            Err(Error::NotFound(_)) => None,
            Err(e) => return Err(e),
        };
        let parent = if old.is_none() { self.find(dir).await?.id } else { String::new() };
        let start = async {
            let (url, body) = match &old {
                Some(i) => (format!("{UP}/{}?uploadType=resumable&{ALL}&fields={FIELDS}", i.id), json!({"modifiedTime": time})),
                None => (
                    format!("{UP}?uploadType=resumable&{ALL}&fields={FIELDS}"),
                    json!({"name": name, "parents": [parent], "modifiedTime": time}),
                ),
            };
            let b = body.to_string();
            let patch = old.is_some();
            let r = self
                .api
                .send(|h| {
                    if patch { h.patch(&url) } else { h.post(&url) }
                        .header("content-type", "application/json; charset=UTF-8")
                        .header("x-upload-content-type", "application/octet-stream")
                        .header("x-upload-content-length", src.size)
                        .body(b.clone())
                })
                .await?;
            let r = net::check(r).await?;
            let l = r.headers().get("location").and_then(|l| l.to_str().ok()).map(String::from);
            l.ok_or_else(|| Error::Net("Google nie podał adresu wysyłki".into()))
        };
        let url = match start.await {
            Err(Error::NotFound(_)) if old.is_some() => {
                // Plik usunięto w międzyczasie: utworzy się nowy przy następnej próbie.
                self.forget(&p);
                return Err(Error::Net("plik zmienił się na serwerze".into()));
            }
            r => r?,
        };
        let v = resumable(&self.api.http, &url, src, 32 << 20, true).await?;
        let (_, i) = item(&v).ok_or_else(|| Error::Net("niezrozumiała odpowiedź Google".into()))?;
        let m = i.meta;
        self.ids.lock().insert(p, i);
        Ok(m)
    }
    async fn mkdir(&self, path: &str) -> Result<()> {
        let p = self.full(path);
        let (dir, name) = up(&p);
        let parent = self.find(dir).await?.id;
        // Google pozwala na duplikaty, więc istnienie sprawdzamy sami.
        if self.children(&parent).await?.iter().any(|x| x.0 == name) {
            return Err(Error::Exists(p));
        }
        let url = format!("{API}?{ALL}&fields={FIELDS}");
        let b = json!({"name": name, "mimeType": DIR, "parents": [parent]}).to_string();
        let v = self.api.json(|h| h.post(&url).header("content-type", "application/json").body(b.clone())).await?;
        if let Some((_, i)) = item(&v) {
            self.ids.lock().insert(p, i);
        }
        Ok(())
    }
    async fn remove_file(&self, path: &str) -> Result<()> {
        let p = self.full(path);
        let r = with!(self, &p, |i| { self.trash(&i.own).await });
        self.forget(&p);
        r
    }
    async fn remove_dir(&self, path: &str) -> Result<()> {
        let p = self.full(path);
        let r = with!(self, &p, |i| {
                if i.id == i.own && !self.children(&i.id).await?.is_empty() {
                    return Err(Error::NotEmpty);
                }
                self.trash(&i.own).await
            });
        if r.is_ok() {
            self.forget(&p);
        }
        r
    }
    async fn rename(&self, from: &str, to: &str, _dir: bool, replace: bool) -> Result<()> {
        let (a, b) = (self.full(from), self.full(to));
        let ((ad, _), (bd, bn)) = (up(&a), up(&b));
        let src = self.find(&a).await?;
        self.ids.lock().remove(&b);
        let target = match self.find(&b).await {
            Ok(i) if i.own != src.own => Some(i),
            Ok(_) | Err(Error::NotFound(_)) => None,
            Err(e) => return Err(e),
        };
        if target.is_some() && !replace {
            return Err(Error::Exists(b));
        }
        let name = if src.link.is_some() { bn.strip_suffix(".url").unwrap_or(bn) } else { bn };
        let mut q = String::new();
        if ad != bd {
            let (x, y) = (self.find(ad).await?.id, self.find(bd).await?.id);
            q = format!("&addParents={y}&removeParents={x}");
        }
        let r = self.patch_meta(&src.own, &q, json!({"name": name})).await;
        self.forget(&a);
        self.forget(&b);
        r?;
        if let Some(t) = target {
            self.trash(&t.own).await?;
        }
        Ok(())
    }
    async fn set_mtime(&self, path: &str, t: FileTime) -> Result<()> {
        let p = self.full(path);
        with!(self, &p, |i| {
            if i.link.is_some() || i.meta.dir {
                return Ok(());
            }
            self.patch_meta(&i.own, "", json!({"modifiedTime": time::rfc3339(t)})).await.map(|_| ())
        })
    }
    async fn space(&self) -> Result<Option<(u64, u64)>> {
        let url = "https://www.googleapis.com/drive/v3/about?fields=storageQuota";
        let v = self.api.json(|h| h.get(url)).await?;
        let g = |k: &str| v["storageQuota"][k].as_str().and_then(|s| s.parse::<u64>().ok());
        Ok(g("limit").map(|l| (l, l.saturating_sub(g("usage").unwrap_or(0)))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn items() {
        let (n, i) = item(&json!({"id":"1","name":"a/b","mimeType":"text/plain","size":"5","modifiedTime":"2026-12-09T18:20:30.000Z"})).unwrap();
        assert_eq!((n.as_str(), i.meta.size, i.meta.dir), ("a／b", 5, false));
        let (n, i) = item(&json!({"id":"1","name":"d","mimeType":"application/vnd.google-apps.document","webViewLink":"https://x"})).unwrap();
        assert_eq!(n, "d.url");
        assert_eq!(i.meta.size as usize, i.link.unwrap().len());
        let (_, i) = item(&json!({"id":"1","name":"s","mimeType":"application/vnd.google-apps.shortcut","shortcutDetails":{"targetId":"2","targetMimeType":DIR}})).unwrap();
        assert!(i.meta.dir && i.id == "2" && i.own == "1");
    }
}
