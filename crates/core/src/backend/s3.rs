//! Amazon S3 i zgodne (Cloudflare R2, MinIO, Backblaze, Wasabi). Podpis AWS SigV4.
use super::*;
use crate::config::{Connection, Secrets};
use crate::{net, time, Error};
use futures::stream::{self, StreamExt, TryStreamExt};
use hmac::{Hmac, Mac};
use parking_lot::Mutex;
use quick_xml::events::Event;
use reqwest::{Client, Method, Response};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

/// Większe pliki wysyłamy w częściach.
const MULTI: u64 = 64 << 20;
const COPY_MAX: u64 = 5 << 30;

pub struct S3 {
    http: Client,
    origin: String,
    host: String,
    /// "/wiadro" przy adresowaniu ścieżką, inaczej "".
    bucket_path: String,
    bucket: String,
    root: String,
    region: String,
    key: String,
    secret: String,
    token: Option<String>,
    /// Katalogi, które na pewno mają znacznik "katalog/".
    marked: Mutex<HashSet<String>>,
}

fn hmac(k: &[u8], d: &str) -> Vec<u8> {
    let mut m = Hmac::<Sha256>::new_from_slice(k).expect("hmac");
    m.update(d.as_bytes());
    m.finalize().into_bytes().to_vec()
}
fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[derive(Default)]
struct Page {
    items: Vec<(String, Meta)>,
    dirs: Vec<String>,
    next: Option<String>,
}

impl S3 {
    pub fn new(c: &Connection, s: &Secrets) -> Result<Self> {
        let some = |x: &Option<String>| x.clone().map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
        let need = |x: Option<String>, m: &str| x.ok_or_else(|| Error::Auth(m.into()));
        let bucket = need(some(&c.extra.bucket), "podaj nazwę wiadra (bucket)")?;
        let region = some(&c.extra.region).unwrap_or_else(|| "us-east-1".into());
        let endpoint = some(&c.extra.endpoint).or_else(|| some(&c.host));
        let custom = endpoint.is_some();
        let e = endpoint.unwrap_or_else(|| format!("s3.{region}.amazonaws.com"));
        let e = if e.contains("://") { e } else { format!("https://{e}") };
        let u = url::Url::parse(&e).map_err(|x| Error::Other(format!("adres S3: {x}")))?;
        let h = u.host_str().unwrap_or_default().to_string();
        let h = u.port().map_or(h.clone(), |p| format!("{h}:{p}"));
        // Własne serwery (MinIO, NAS) zwykle nie mają DNS-u dla każdego wiadra.
        let by_path = c.extra.path_style || bucket.contains('.') || (custom && !h.contains("amazonaws.com"));
        let (host, bucket_path) = if by_path { (h, format!("/{bucket}")) } else { (format!("{bucket}.{h}"), String::new()) };
        Ok(Self {
            http: net::http(c.extra.insecure_tls)?,
            origin: format!("{}://{host}", u.scheme()),
            host,
            bucket_path,
            bucket,
            root: c.root().into(),
            region,
            key: need(some(&c.extra.access_key_id).or_else(|| some(&c.username)), "podaj identyfikator klucza")?,
            secret: need(some(&s.secret_key).or_else(|| some(&s.password)), "podaj klucz tajny")?,
            token: some(&s.session_token),
            marked: Mutex::default(),
        })
    }
    fn k(&self, path: &str) -> String {
        match (&self.root[..], path) {
            ("", p) => p.into(),
            (r, "") => r.into(),
            (r, p) => format!("{r}/{p}"),
        }
    }
    /// Przedrostek kluczy w katalogu.
    fn prefix(&self, path: &str) -> String {
        let k = self.k(path);
        if k.is_empty() { k } else { format!("{k}/") }
    }
    fn req(&self, m: Method, key: &str, q: &[(&str, &str)], extra: &[(&str, String)]) -> reqwest::RequestBuilder {
        let t = time::rfc3339(now()).replace(['-', ':'], "");
        self.req_at(&t, m, key, q, extra)
    }
    fn req_at(
        &self, t: &str, m: Method, key: &str, q: &[(&str, &str)], extra: &[(&str, String)],
    ) -> reqwest::RequestBuilder {
        let path = format!("{}/{}", self.bucket_path, net::enc_path(key));
        let mut q: Vec<String> = q.iter().map(|(a, b)| format!("{}={}", net::enc(a), net::enc(b))).collect();
        q.sort();
        let q = q.join("&");
        let mut h: Vec<(String, String)> = vec![
            ("host".into(), self.host.clone()),
            ("x-amz-content-sha256".into(), "UNSIGNED-PAYLOAD".into()),
            ("x-amz-date".into(), t.into()),
        ];
        if let Some(k) = &self.token {
            h.push(("x-amz-security-token".into(), k.clone()));
        }
        h.extend(extra.iter().map(|(a, b)| (a.to_string(), b.clone())));
        h.sort();
        let names = h.iter().map(|x| &x.0[..]).collect::<Vec<_>>().join(";");
        let canon: String = h.iter().map(|(a, b)| format!("{a}:{}\n", b.trim())).collect();
        let creq = format!("{m}\n{path}\n{q}\n{canon}\n{names}\nUNSIGNED-PAYLOAD");
        let day = &t[..8];
        let scope = format!("{day}/{}/s3/aws4_request", self.region);
        let sts = format!("AWS4-HMAC-SHA256\n{t}\n{scope}\n{}", hex(&Sha256::digest(creq)));
        let mut k = hmac(format!("AWS4{}", self.secret).as_bytes(), day);
        for p in [&self.region[..], "s3", "aws4_request"] {
            k = hmac(&k, p);
        }
        let sig = hex(&hmac(&k, &sts));
        let url = format!("{}{path}{}{q}", self.origin, if q.is_empty() { "" } else { "?" });
        let mut r = self.http.request(m, url);
        for (a, b) in h.iter().filter(|x| x.0 != "host") {
            r = r.header(a, b);
        }
        r.header(
            "authorization",
            format!("AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={sig}", self.key),
        )
    }
    async fn page(&self, prefix: &str, delim: bool, token: Option<&str>, max: &str) -> Result<Page> {
        let mut q = vec![("list-type", "2"), ("prefix", prefix), ("max-keys", max)];
        if delim {
            q.push(("delimiter", "/"));
        }
        if let Some(t) = token {
            q.push(("continuation-token", t));
        }
        let r = check(self.req(Method::GET, "", &q, &[]).send().await?).await?;
        parse(&r.bytes().await?)
    }
    async fn all(&self, prefix: &str, delim: bool) -> Result<Page> {
        let mut all = Page::default();
        let mut tok: Option<String> = None;
        loop {
            let p = self.page(prefix, delim, tok.as_deref(), "1000").await?;
            all.items.extend(p.items);
            all.dirs.extend(p.dirs);
            match p.next {
                Some(t) => tok = Some(t),
                None => return Ok(all),
            }
        }
    }
    async fn head(&self, key: &str) -> Result<Meta> {
        let r = self.req(Method::HEAD, key, &[], &[]).send().await?;
        let r = check(r).await?;
        let g = |k: &str| r.headers().get(k).and_then(|v| v.to_str().ok());
        Ok(Meta {
            dir: false,
            size: g("content-length").and_then(|x| x.parse().ok()).unwrap_or(0),
            mtime: g("last-modified").and_then(time::parse_http).unwrap_or(0),
        })
    }
    async fn put_small(&self, key: &str, body: reqwest::Body, len: u64) -> Result<()> {
        let r = self.req(Method::PUT, key, &[], &[]).header("content-length", len).body(body).send().await?;
        check(r).await.map(|_| ())
    }
    /// Katalog w S3 istnieje tylko, gdy coś w nim jest. Znacznik sprawia, że nie zniknie po skasowaniu plików.
    async fn mark(&self, dir: &str) -> Result<()> {
        if dir.is_empty() || self.marked.lock().contains(dir) {
            return Ok(());
        }
        self.put_small(&self.prefix(dir), reqwest::Body::from(""), 0).await?;
        self.marked.lock().insert(dir.into());
        Ok(())
    }
    async fn delete(&self, key: &str) -> Result<()> {
        check(self.req(Method::DELETE, key, &[], &[]).send().await?).await.map(|_| ())
    }
    async fn multipart<F, Fut>(&self, key: &str, parts: u64, part: F) -> Result<()>
    where
        F: Fn(u64, String) -> Fut,
        Fut: std::future::Future<Output = Result<String>>,
    {
        let r = check(self.req(Method::POST, key, &[("uploads", "")], &[]).send().await?).await?;
        let id = tag(&r.bytes().await?, "UploadId")?.ok_or_else(|| Error::Other("S3: brak UploadId".into()))?;
        let go = async {
            let tags: Vec<String> =
                stream::iter((0..parts).map(|i| part(i, id.clone()))).buffered(4).try_collect().await?;
            let body: String = tags
                .iter()
                .enumerate()
                .map(|(i, t)| format!("<Part><PartNumber>{}</PartNumber><ETag>{t}</ETag></Part>", i + 1))
                .collect();
            let body = format!("<CompleteMultipartUpload>{body}</CompleteMultipartUpload>");
            let r = check(self.req(Method::POST, key, &[("uploadId", &id)], &[]).body(body).send().await?).await?;
            // Ta operacja potrafi zwrócić błąd z kodem 200.
            let b = r.bytes().await?;
            match tag(&b, "Code")? {
                Some(c) => Err(Error::Net(format!("S3: {c}"))),
                None => Ok(()),
            }
        };
        let r = go.await;
        if r.is_err() {
            let _ = self.req(Method::DELETE, key, &[("uploadId", &id)], &[]).send().await;
        }
        r
    }
    async fn copy(&self, from: &str, to: &str, size: u64) -> Result<()> {
        let src = format!("/{}/{}", net::enc(&self.bucket), net::enc_path(from));
        if size < COPY_MAX {
            let r = self.req(Method::PUT, to, &[], &[("x-amz-copy-source", src)]).send().await?;
            let b = check(r).await?.bytes().await?;
            return match tag(&b, "Code")? {
                Some(c) => Err(Error::Net(format!("S3: {c}"))),
                None => Ok(()),
            };
        }
        let ps = (size / 9000).max(512 << 20);
        self.multipart(to, size.div_ceil(ps), |i, id| {
            let src = src.clone();
            async move {
                let rg = format!("bytes={}-{}", i * ps, ((i + 1) * ps).min(size) - 1);
                let h = [("x-amz-copy-source", src), ("x-amz-copy-source-range", rg)];
                let n = (i + 1).to_string();
                let q = [("partNumber", &n[..]), ("uploadId", &id)];
                let r = check(self.req(Method::PUT, to, &q, &h).send().await?).await?;
                tag(&r.bytes().await?, "ETag")?.ok_or_else(|| Error::Net("S3: brak ETag".into()))
            }
        })
        .await
    }
}
async fn check(r: Response) -> Result<Response> {
    let s = r.status();
    if s.is_success() {
        return Ok(r);
    }
    let b = r.bytes().await.unwrap_or_default();
    let get = |t| tag(&b, t).ok().flatten().unwrap_or_default();
    let (code, msg) = (get("Code"), get("Message"));
    Err(match &code[..] {
        "NoSuchBucket" => Error::Other("nie ma takiego wiadra (bucket)".into()),
        "InvalidAccessKeyId" | "SignatureDoesNotMatch" | "ExpiredToken" | "InvalidToken" => {
            Error::Auth(format!("{code}: {msg}"))
        }
        "SlowDown" | "RequestTimeout" | "InternalError" => Error::Net(code),
        "RequestTimeTooSkewed" => Error::Other("zegar komputera jest źle ustawiony".into()),
        _ => net::http_error(s.as_u16(), &format!("{code} {msg}")),
    })
}
fn bad(e: impl std::fmt::Display) -> Error {
    Error::Other(format!("odpowiedź S3: {e}"))
}
/// Przechodzi po XML i podaje (ścieżka elementów, tekst) przy każdym zamknięciu.
fn walk(b: &[u8], mut f: impl FnMut(&[String], &str)) -> Result<()> {
    let mut r = quick_xml::Reader::from_reader(b);
    let (mut path, mut text) = (Vec::<String>::new(), String::new());
    loop {
        match r.read_event().map_err(bad)? {
            Event::Start(e) => {
                path.push(String::from_utf8_lossy(e.local_name().as_ref()).into_owned());
                text.clear();
            }
            Event::Text(t) => text.push_str(&t.decode().map_err(bad)?),
            Event::GeneralRef(e) => match e.resolve_char_ref().map_err(bad)? {
                Some(c) => text.push(c),
                None => {
                    let n = e.decode().map_err(bad)?;
                    text.push_str(quick_xml::escape::resolve_xml_entity(&n).unwrap_or_default());
                }
            },
            Event::End(_) => {
                f(&path, &text);
                path.pop();
                text.clear();
            }
            Event::Eof => return Ok(()),
            _ => {}
        }
    }
}
fn tag(b: &[u8], name: &str) -> Result<Option<String>> {
    let mut v = None;
    walk(b, |p, t| {
        if v.is_none() && p.last().is_some_and(|x| x == name) {
            v = Some(t.to_string());
        }
    })?;
    Ok(v)
}
fn parse(b: &[u8]) -> Result<Page> {
    let mut o = Page::default();
    let (mut key, mut m, mut more) = (String::new(), Meta::default(), false);
    walk(b, |p, t| {
        let l = p.last().map_or("", String::as_str);
        let up = p.len().checked_sub(2).map_or("", |i| &p[i][..]);
        match (up, l) {
            ("Contents", "Key") => key = t.into(),
            ("Contents", "Size") => m.size = t.parse().unwrap_or(0),
            ("Contents", "LastModified") => {
                // Nagłówek Last-Modified ma dokładność sekundy, a lista milisekund: ujednolicamy.
                m.mtime = time::parse_rfc3339(t).unwrap_or(0) / 10_000_000 * 10_000_000;
            }
            (_, "Contents") => o.items.push((std::mem::take(&mut key), std::mem::take(&mut m))),
            ("CommonPrefixes", "Prefix") => o.dirs.push(t.into()),
            (_, "IsTruncated") => more = t == "true",
            (_, "NextContinuationToken") => o.next = Some(t.into()),
            _ => {}
        }
    })?;
    if !more {
        o.next = None;
    }
    Ok(o)
}

#[async_trait]
impl Backend for S3 {
    fn caps(&self) -> Caps {
        Caps { range_write: false, max_read: 4 << 20, read_parallel: 10, upload_parallel: 4 }
    }
    async fn connect(&self) -> Result<()> {
        self.page(&self.prefix(""), true, None, "1").await.map(|_| ())
    }
    async fn list(&self, path: &str) -> Result<Vec<Entry>> {
        let pre = self.prefix(path);
        let p = self.all(&pre, true).await?;
        let mut v: Vec<Entry> = vec![];
        let mut seen = HashSet::new();
        for d in p.dirs {
            let n = d[pre.len()..].trim_end_matches('/');
            if !n.is_empty() && seen.insert(n.to_string()) {
                v.push(Entry { name: n.into(), meta: Meta { dir: true, ..Default::default() } });
            }
        }
        for (k, m) in p.items {
            let n = &k[pre.len()..];
            if n.is_empty() {
                self.marked.lock().insert(path.into());
            } else if seen.insert(n.to_string()) {
                v.push(Entry { name: n.into(), meta: m });
            }
        }
        Ok(v)
    }
    async fn stat(&self, path: &str) -> Result<Meta> {
        let dir = Meta { dir: true, ..Default::default() };
        if path.is_empty() {
            return Ok(dir);
        }
        match self.head(&self.k(path)).await {
            Err(Error::NotFound(_)) => {
                let p = self.page(&self.prefix(path), false, None, "1").await?;
                if p.items.is_empty() { Err(Error::NotFound(path.into())) } else { Ok(dir) }
            }
            r => r,
        }
    }
    async fn read(&self, path: &str, off: u64, len: u64) -> Result<Bytes> {
        let r = self.req(Method::GET, &self.k(path), &[], &[]).header("range", net::range(off, len)).send().await?;
        if r.status().as_u16() == 416 || r.status().is_success() {
            return net::ranged(r, off, len).await;
        }
        check(r).await.map(|_| Bytes::new())
    }
    async fn put(&self, path: &str, src: &Source) -> Result<Meta> {
        let key = self.k(path);
        if src.size <= MULTI {
            self.put_small(&key, net::body(src, 0, src.size), src.size).await?;
        } else {
            let ps = (src.size / 9000).max(16 << 20);
            let key = &key;
            self.multipart(key, src.size.div_ceil(ps), |i, id| async move {
                let (a, b) = (i * ps, ((i + 1) * ps).min(src.size));
                let n = (i + 1).to_string();
                let q = [("partNumber", &n[..]), ("uploadId", &id)];
                let mut last = Error::Net("S3".into());
                for t in 0..4u64 {
                    tokio::time::sleep(std::time::Duration::from_secs(t * 2)).await;
                    let quiet = Source { progress: Arc::new(|_| {}), ..src.clone() };
                    let body = net::body(if t == 0 { src } else { &quiet }, a, b);
                    let r = self.req(Method::PUT, key, &q, &[]).header("content-length", b - a).body(body).send().await;
                    let r = match r {
                        Ok(r) => check(r).await,
                        Err(e) => Err(e.into()),
                    };
                    match r {
                        Ok(r) => {
                            let e = r.headers().get("etag").and_then(|e| e.to_str().ok());
                            return e.map(String::from).ok_or_else(|| Error::Net("S3: brak ETag".into()));
                        }
                        Err(e) if e.transient() => last = e,
                        Err(e) => return Err(e),
                    }
                }
                Err(last)
            })
            .await?;
        }
        self.head(&key).await
    }
    async fn mkdir(&self, path: &str) -> Result<()> {
        self.marked.lock().remove(path);
        self.mark(path).await
    }
    async fn remove_file(&self, path: &str) -> Result<()> {
        self.mark(path.rsplit_once('/').map_or("", |x| x.0)).await?;
        self.delete(&self.k(path)).await
    }
    async fn remove_dir(&self, path: &str) -> Result<()> {
        let pre = self.prefix(path);
        let p = self.page(&pre, false, None, "2").await?;
        if p.items.iter().any(|(k, _)| *k != pre) {
            return Err(Error::NotEmpty);
        }
        self.mark(path.rsplit_once('/').map_or("", |x| x.0)).await?;
        self.marked.lock().remove(path);
        self.delete(&pre).await
    }
    async fn rename(&self, from: &str, to: &str, dir: bool, replace: bool) -> Result<()> {
        if from.to_lowercase() == to.to_lowercase() {
            // Serwer, który nie rozróżnia wielkości liter, po kopii na siebie i skasowaniu zgubiłby plik.
            let t = format!("{from}.xdtmp");
            self.rename(from, &t, dir, true).await?;
            return self.rename(&t, to, dir, true).await;
        }
        if !replace {
            match self.stat(to).await {
                Ok(_) => return Err(Error::Exists(to.into())),
                Err(Error::NotFound(_)) => {}
                Err(e) => return Err(e),
            }
        }
        self.mark(from.rsplit_once('/').map_or("", |x| x.0)).await?;
        if !dir {
            let (a, b) = (self.k(from), self.k(to));
            let m = self.head(&a).await?;
            self.copy(&a, &b, m.size).await?;
            return self.delete(&a).await;
        }
        let (a, b) = (self.prefix(from), self.prefix(to));
        let items = self.all(&a, false).await?.items;
        // Najpierw kopia wszystkiego, dopiero potem kasowanie: awaria w połowie nic nie gubi.
        for chunk in items.chunks(16) {
            let mut v = vec![];
            for (k, m) in chunk {
                let t = format!("{b}{}", &k[a.len()..]);
                v.push(async move { self.copy(k, &t, m.size).await });
            }
            futures::future::try_join_all(v).await?;
        }
        for chunk in items.chunks(16) {
            let mut v = vec![];
            for (k, _) in chunk {
                v.push(self.delete(k));
            }
            futures::future::try_join_all(v).await?;
        }
        let pre = format!("{from}/");
        self.marked.lock().retain(|d| d != from && !d.starts_with(&pre));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sigv4_is_stable() {
        let mut c = Connection::new(crate::config::Protocol::S3);
        c.extra.bucket = Some("examplebucket".into());
        c.extra.access_key_id = Some("AKIAIOSFODNN7EXAMPLE".into());
        let s = Secrets { secret_key: Some("wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into()), ..Default::default() };
        let b = S3::new(&c, &s).unwrap();
        let r = b.req_at("20130524T000000Z", Method::GET, "a b.txt", &[], &[]).build().unwrap();
        assert_eq!(r.url().as_str(), "https://examplebucket.s3.us-east-1.amazonaws.com/a%20b.txt");
        let a = r.headers()["authorization"].to_str().unwrap();
        assert!(a.contains("Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request"));
    }
    #[test]
    fn listing() {
        let x = b"<ListBucketResult><IsTruncated>true</IsTruncated><NextContinuationToken>t</NextContinuationToken><Contents><Key>d/a&amp;b</Key><LastModified>2026-12-09T18:20:30.123Z</LastModified><Size>5</Size></Contents><CommonPrefixes><Prefix>d/e/</Prefix></CommonPrefixes></ListBucketResult>";
        let p = parse(x).unwrap();
        assert_eq!(p.items[0].0, "d/a&b");
        assert_eq!(p.items[0].1.size, 5);
        assert_eq!(p.dirs, ["d/e/"]);
        assert_eq!(p.next.as_deref(), Some("t"));
    }
}
