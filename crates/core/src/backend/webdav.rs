//! WebDAV (Nextcloud, ownCloud, Apache, IIS, NAS-y).
use super::*;
use crate::config::{Connection, Secrets};
use crate::{net, time, Error};
use md5::{Digest, Md5};
use parking_lot::Mutex;
use quick_xml::events::Event;
use reqwest::{Client, Method, RequestBuilder, Response};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::Duration;

pub struct WebDav {
    http: Client,
    /// Adres katalogu głównego bez końcowego ukośnika.
    base: String,
    /// Ścieżka z `base` (odkodowana, bez ukośników na brzegach).
    base_path: String,
    user: String,
    pass: String,
    digest: Mutex<Option<Digested>>,
}
#[derive(Clone)]
struct Digested {
    realm: String,
    nonce: String,
    opaque: Option<String>,
    qop: bool,
    count: Arc<AtomicU32>,
}

#[derive(Default, Debug)]
struct Item {
    href: String,
    dir: bool,
    size: u64,
    mtime: FileTime,
    avail: Option<u64>,
    used: Option<u64>,
}

const PROPS: &str = r#"<?xml version="1.0" encoding="utf-8"?><propfind xmlns="DAV:"><prop><resourcetype/><getcontentlength/><getlastmodified/></prop></propfind>"#;
const QUOTA: &str = r#"<?xml version="1.0" encoding="utf-8"?><propfind xmlns="DAV:"><prop><quota-available-bytes/><quota-used-bytes/></prop></propfind>"#;

impl WebDav {
    pub fn new(c: &Connection, s: &Secrets) -> Result<Self> {
        let h = c.host().trim_end_matches('/');
        let raw = if h.contains("://") {
            h.to_string()
        } else {
            let https = c.extra.webdav_https || c.port == Some(443);
            let (scheme, std) = if https { ("https", 443) } else { ("http", 80) };
            let (host, path) = h.split_once('/').map_or((h, String::new()), |(a, b)| (a, format!("/{b}")));
            match c.port {
                Some(p) if p != std && !host.contains(':') => format!("{scheme}://{host}:{p}{path}"),
                _ => format!("{scheme}://{host}{path}"),
            }
        };
        let u = url::Url::parse(&raw).map_err(|e| Error::Other(format!("adres: {e}")))?;
        let mut path = net::dec(u.path()).trim_matches('/').to_string();
        if !c.root().is_empty() {
            path = if path.is_empty() { c.root().into() } else { format!("{path}/{}", c.root()) };
        }
        let origin = u.origin().ascii_serialization();
        let base = if path.is_empty() { origin } else { format!("{origin}/{}", net::enc_path(&path)) };
        Ok(Self {
            http: net::http(c.extra.insecure_tls)?,
            base,
            base_path: path,
            user: c.user().into(),
            pass: s.password.clone().unwrap_or_default(),
            digest: Mutex::default(),
        })
    }
    fn url(&self, p: &str, dir: bool) -> String {
        let mut u = if p.is_empty() { self.base.clone() } else { format!("{}/{}", self.base, net::enc_path(p)) };
        if dir {
            u.push('/');
        }
        u
    }
    fn req(&self, m: &str, url: &str) -> RequestBuilder {
        let method = Method::from_bytes(m.as_bytes()).unwrap_or(Method::GET);
        let r = self.http.request(method, url);
        if self.user.is_empty() && self.pass.is_empty() {
            return r;
        }
        let d = self.digest.lock().clone();
        match d {
            None => r.basic_auth(&self.user, Some(&self.pass)),
            Some(d) => {
                let uri = url::Url::parse(url).map(|u| u[url::Position::BeforePath..].to_string()).unwrap_or_default();
                r.header("authorization", self.digest_header(&d, m, &uri))
            }
        }
    }
    fn digest_header(&self, d: &Digested, method: &str, uri: &str) -> String {
        let h = |s: String| -> String { Md5::digest(s).iter().map(|b| format!("{b:02x}")).collect() };
        let a1 = h(format!("{}:{}:{}", self.user, d.realm, self.pass));
        let a2 = h(format!("{method}:{uri}"));
        let mut s = format!(
            "Digest username=\"{}\", realm=\"{}\", nonce=\"{}\", uri=\"{uri}\", algorithm=MD5",
            self.user, d.realm, d.nonce
        );
        if d.qop {
            let nc = format!("{:08x}", d.count.fetch_add(1, Relaxed) + 1);
            let cn = format!("{:016x}", rand::random::<u64>());
            let resp = h(format!("{a1}:{}:{nc}:{cn}:auth:{a2}", d.nonce));
            s += &format!(", qop=auth, nc={nc}, cnonce=\"{cn}\", response=\"{resp}\"");
        } else {
            s += &format!(", response=\"{}\"", h(format!("{a1}:{}:{a2}", d.nonce)));
        }
        if let Some(o) = &d.opaque {
            s += &format!(", opaque=\"{o}\"");
        }
        s
    }
    /// Wysyła żądanie; gdy serwer chce logowania Digest, ponawia z nim.
    async fn send(&self, make: impl Fn() -> RequestBuilder) -> Result<Response> {
        let r = make().send().await?;
        if r.status().as_u16() != 401 {
            return Ok(r);
        }
        let ch = r.headers().get_all("www-authenticate").iter().filter_map(|h| h.to_str().ok()).find(|h| {
            h.trim_start().to_lowercase().starts_with("digest")
        });
        let Some(ch) = ch else { return Err(Error::Auth("błędna nazwa użytkownika lub hasło".into())) };
        let get = |k: &str| param(ch, k);
        let stale = get("stale").is_some_and(|s| s.eq_ignore_ascii_case("true"));
        {
            let mut g = self.digest.lock();
            // Ten sam nonce i nadal odmowa: hasło jest złe.
            if g.as_ref().is_some_and(|o| Some(&o.nonce) == get("nonce").as_ref()) && !stale {
                return Err(Error::Auth("błędna nazwa użytkownika lub hasło".into()));
            }
            *g = Some(Digested {
                realm: get("realm").unwrap_or_default(),
                nonce: get("nonce").unwrap_or_default(),
                opaque: get("opaque"),
                qop: get("qop").is_some_and(|q| q.contains("auth")),
                count: Arc::default(),
            });
        }
        let r = make().send().await?;
        if r.status().as_u16() == 401 {
            return Err(Error::Auth("błędna nazwa użytkownika lub hasło".into()));
        }
        Ok(r)
    }
    async fn propfind(&self, url: &str, depth: &str, body: &'static str) -> Result<Vec<Item>> {
        let r = self
            .send(|| {
                self.req("PROPFIND", url)
                    .header("depth", depth)
                    .header("content-type", "application/xml; charset=utf-8")
                    .body(body)
            })
            .await?;
        let r = net::check(r).await?;
        if r.status().as_u16() != 207 {
            return Err(Error::Other("ten adres nie jest serwerem WebDAV".into()));
        }
        parse(&r.bytes().await?)
    }
    /// Ścieżka względem katalogu głównego dysku albo None, gdy wpis jest spoza niego.
    fn rel(&self, href: &str) -> Option<String> {
        let path = match href.find("://") {
            Some(i) => href[i + 3..].find('/').map_or("", |j| &href[i + 3 + j..]),
            None => href,
        };
        let p = net::dec(path);
        let p = p.trim_matches('/');
        if self.base_path.is_empty() {
            return Some(p.into());
        }
        let r = p.strip_prefix(&self.base_path)?;
        (r.is_empty() || r.starts_with('/')).then(|| r.trim_start_matches('/').into())
    }
}
fn param(h: &str, k: &str) -> Option<String> {
    let low = h.to_lowercase();
    let mut from = 0;
    loop {
        let i = from + low.get(from..)?.find(&format!("{k}="))?;
        let start = i == 0 || !low.as_bytes()[i - 1].is_ascii_alphanumeric();
        let v = &h[i + k.len() + 1..];
        if start {
            return Some(match v.strip_prefix('"') {
                Some(q) => q.split('"').next()?.into(),
                None => v.split([',', ' ']).next()?.into(),
            });
        }
        from = i + 1;
    }
}
fn xml(e: impl std::fmt::Display) -> Error {
    Error::Other(format!("odpowiedź WebDAV: {e}"))
}
fn parse(b: &[u8]) -> Result<Vec<Item>> {
    let mut r = quick_xml::Reader::from_reader(b);
    let (mut out, mut cur): (Vec<Item>, Option<Item>) = (vec![], None);
    // Właściwości są w grupach <propstat>; liczą się tylko te ze statusem 200.
    let (mut ps, mut ok, mut text) = (Item::default(), true, String::new());
    let mut in_href = false;
    let mut depth_prop = false;
    loop {
        match r.read_event().map_err(xml)? {
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == b"collection" => ps.dir = true,
            Event::Start(e) => {
                text.clear();
                match e.local_name().as_ref() {
                    b"response" => cur = Some(Item::default()),
                    b"propstat" => {
                        ps = Item::default();
                        ok = true;
                        depth_prop = true;
                    }
                    b"href" => in_href = true,
                    _ => {}
                }
            }
            Event::Text(t) => text.push_str(&t.decode().map_err(xml)?),
            Event::CData(t) => text.push_str(&t.decode().map_err(xml)?),
            Event::GeneralRef(e) => {
                if let Some(c) = e.resolve_char_ref().map_err(xml)? {
                    text.push(c);
                } else {
                    let n = e.decode().map_err(xml)?;
                    text.push_str(quick_xml::escape::resolve_xml_entity(&n).unwrap_or_default());
                }
            }
            Event::End(e) => {
                let t = text.trim();
                match e.local_name().as_ref() {
                    b"href" if in_href => {
                        in_href = false;
                        // <href> może też wystąpić w środku właściwości; nas obchodzi pierwszy.
                        if let Some(c) = cur.as_mut().filter(|c| c.href.is_empty() && !depth_prop) {
                            c.href = t.into();
                        }
                    }
                    b"getcontentlength" => ps.size = t.parse().unwrap_or(0),
                    b"getlastmodified" => ps.mtime = time::parse_http(t).or_else(|| time::parse_rfc3339(t)).unwrap_or(0),
                    b"quota-available-bytes" => ps.avail = t.parse().ok(),
                    b"quota-used-bytes" => ps.used = t.parse().ok(),
                    b"status" if depth_prop => ok = t.contains(" 200"),
                    b"propstat" => {
                        depth_prop = false;
                        if let Some(c) = cur.as_mut().filter(|_| ok) {
                            c.dir |= ps.dir;
                            c.size = c.size.max(ps.size);
                            c.mtime = c.mtime.max(ps.mtime);
                            c.avail = c.avail.or(ps.avail);
                            c.used = c.used.or(ps.used);
                        }
                    }
                    b"response" => out.extend(cur.take()),
                    _ => {}
                }
                text.clear();
            }
            Event::Eof => return Ok(out),
            _ => {}
        }
    }
}
fn meta(i: &Item) -> Meta {
    Meta { dir: i.dir, size: if i.dir { 0 } else { i.size }, mtime: i.mtime }
}

#[async_trait]
impl Backend for WebDav {
    fn caps(&self) -> Caps {
        Caps { range_write: false, max_read: 4 << 20, read_parallel: 6, upload_parallel: 3 }
    }
    async fn connect(&self) -> Result<()> {
        let v = self.propfind(&self.url("", true), "0", PROPS).await?;
        match v.first() {
            Some(i) if !i.dir => Err(Error::NotDir),
            _ => Ok(()),
        }
    }
    async fn list(&self, path: &str) -> Result<Vec<Entry>> {
        let v = self.propfind(&self.url(path, true), "1", PROPS).await?;
        Ok(v.iter()
            .filter_map(|i| {
                let r = self.rel(&i.href)?;
                let n = if path.is_empty() { &r[..] } else { r.strip_prefix(path)?.strip_prefix('/')? };
                (!n.is_empty() && !n.contains('/')).then(|| Entry { name: n.into(), meta: meta(i) })
            })
            .collect())
    }
    async fn stat(&self, path: &str) -> Result<Meta> {
        let v = self.propfind(&self.url(path, false), "0", PROPS).await?;
        v.first().map(meta).ok_or_else(|| Error::NotFound(path.into()))
    }
    async fn read(&self, path: &str, off: u64, len: u64) -> Result<Bytes> {
        let u = self.url(path, false);
        let r = self
            .send(|| self.req("GET", &u).header("range", net::range(off, len)).header("accept-encoding", "identity"))
            .await?;
        net::ranged(r, off, len).await
    }
    async fn put(&self, path: &str, src: &Source) -> Result<Meta> {
        let u = self.url(path, false);
        let r = self
            .send(|| {
                self.req("PUT", &u)
                    .header("content-length", src.size)
                    .header("content-type", "application/octet-stream")
                    // Nextcloud i ownCloud zachowają datę pliku.
                    .header("x-oc-mtime", to_unix(src.mtime))
                    .body(net::body(src, 0, src.size))
            })
            .await?;
        // 409 przy PUT oznacza brak katalogu nadrzędnego.
        if r.status().as_u16() == 409 {
            return Err(Error::PathNotFound(path.into()));
        }
        net::check(r).await?;
        let m = self.stat(path).await?;
        if m.size != src.size {
            return Err(Error::Net("serwer zapisał niepełny plik".into()));
        }
        Ok(m)
    }
    async fn mkdir(&self, path: &str) -> Result<()> {
        let u = self.url(path, true);
        let r = self.send(|| self.req("MKCOL", &u)).await?;
        match r.status().as_u16() {
            405 => Err(Error::Exists(path.into())),
            409 => Err(Error::PathNotFound(path.into())),
            _ => net::check(r).await.map(|_| ()),
        }
    }
    async fn remove_file(&self, path: &str) -> Result<()> {
        let u = self.url(path, false);
        net::check(self.send(|| self.req("DELETE", &u)).await?).await.map(|_| ())
    }
    async fn remove_dir(&self, path: &str) -> Result<()> {
        // DELETE w WebDAV kasuje całe drzewo, więc sami pilnujemy, że katalog jest pusty.
        if !self.list(path).await?.is_empty() {
            return Err(Error::NotEmpty);
        }
        let u = self.url(path, true);
        net::check(self.send(|| self.req("DELETE", &u)).await?).await.map(|_| ())
    }
    async fn rename(&self, from: &str, to: &str, dir: bool, replace: bool) -> Result<()> {
        let (a, b) = (self.url(from, dir), self.url(to, dir));
        let r = self
            .send(|| {
                self.req("MOVE", &a)
                    .header("destination", &b)
                    .header("overwrite", if replace { "T" } else { "F" })
                    .timeout(Duration::from_secs(600))
            })
            .await?;
        match r.status().as_u16() {
            412 => Err(Error::Exists(to.into())),
            409 => Err(Error::PathNotFound(to.into())),
            _ => net::check(r).await.map(|_| ()),
        }
    }
    async fn space(&self) -> Result<Option<(u64, u64)>> {
        let v = self.propfind(&self.url("", true), "0", QUOTA).await?;
        Ok(v.first().and_then(|i| {
            let a = i.avail.filter(|a| *a < 1 << 60)?;
            Some((a + i.used.unwrap_or(0), a))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn multistatus() {
        let x = br#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:"><d:response><d:href>/dav/a%20b/</d:href>
          <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>
          <d:propstat><d:prop><d:getcontentlength/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat></d:response>
          <d:response><d:href>/dav/x&amp;y.txt</d:href><d:propstat><d:prop><d:getcontentlength>12</d:getcontentlength>
          <d:getlastmodified>Wed, 09 Dec 2026 18:20:30 GMT</d:getlastmodified><d:resourcetype/></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
        let v = parse(x).unwrap();
        assert_eq!(v.len(), 2);
        assert!(v[0].dir && v[0].href == "/dav/a%20b/");
        assert!(!v[1].dir && v[1].size == 12 && v[1].href == "/dav/x&y.txt" && v[1].mtime > 0);
    }
    #[test]
    fn params() {
        let h = r#"Digest realm="a b", qop="auth,auth-int", cnonce="zle", nonce="abc", stale=TRUE"#;
        assert_eq!(param(h, "nonce").as_deref(), Some("abc"));
        assert_eq!(param(h, "qop").as_deref(), Some("auth,auth-int"));
        assert_eq!(param(h, "stale").as_deref(), Some("TRUE"));
    }
}
