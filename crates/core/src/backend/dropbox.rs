//! Dropbox (API v2).
use super::*;
use crate::oauth::{message, Api};
use crate::{net, time, Error};
use serde_json::{json, Value};

const RPC: &str = "https://api.dropboxapi.com/2";
const DATA: &str = "https://content.dropboxapi.com/2";
const CHUNK: u64 = 32 << 20;

pub struct Dropbox {
    api: Api,
    root: String,
}
fn meta(v: &Value) -> Meta {
    let dir = v[".tag"] == "folder";
    Meta {
        dir,
        size: v["size"].as_u64().unwrap_or(0),
        mtime: v["client_modified"].as_str().and_then(time::parse_rfc3339).unwrap_or(0),
    }
}
/// Nagłówek HTTP musi być w ASCII.
fn ascii(v: &Value) -> String {
    let mut o = String::new();
    for c in v.to_string().encode_utf16() {
        match u8::try_from(c) {
            Ok(b) if b.is_ascii() && b != 0x7f => o.push(b as char),
            _ => o += &format!("\\u{c:04x}"),
        }
    }
    o
}
fn fail(code: u16, body: &str, path: &str) -> Error {
    let m = message(body);
    match code {
        409 if m.contains("not_found") => Error::NotFound(path.into()),
        409 if m.contains("conflict") => Error::Exists(path.into()),
        409 if m.contains("insufficient_space") => Error::NoSpace,
        409 if m.contains("too_many_write_operations") => Error::Net(m),
        409 if m.contains("no_write_permission") || m.contains("restricted_content") => Error::Denied(m),
        409 => Error::Other(format!("Dropbox: {m}")),
        c => net::http_error(c, &m),
    }
}
impl Dropbox {
    pub fn new(api: Api, root: &str) -> Self {
        Self { api, root: root.into() }
    }
    fn p(&self, path: &str) -> String {
        match (&self.root[..], path) {
            ("", "") => String::new(),
            ("", p) => format!("/{p}"),
            (r, "") => format!("/{r}"),
            (r, p) => format!("/{r}/{p}"),
        }
    }
    async fn rpc(&self, op: &str, arg: Value, path: &str) -> Result<Value> {
        let url = format!("{RPC}/{op}");
        let b = arg.to_string();
        let null = arg.is_null();
        let r = self
            .api
            .send(|h| {
                let r = h.post(&url);
                if null { r } else { r.header("content-type", "application/json").body(b.clone()) }
            })
            .await?;
        let c = r.status();
        let t = r.text().await?;
        if !c.is_success() {
            return Err(fail(c.as_u16(), &t, path));
        }
        Ok(serde_json::from_str(&t)?)
    }
    async fn send(&self, op: &str, arg: Value, src: &Source, a: u64, b: u64, path: &str) -> Result<Value> {
        let url = format!("{DATA}/{op}");
        let arg = ascii(&arg);
        let r = self
            .api
            .send(|h| {
                h.post(&url)
                    .header("dropbox-api-arg", &arg)
                    .header("content-type", "application/octet-stream")
                    .header("content-length", b - a)
                    .body(net::body(src, a, b))
            })
            .await?;
        let c = r.status();
        let t = r.text().await?;
        if !c.is_success() {
            return Err(fail(c.as_u16(), &t, path));
        }
        Ok(serde_json::from_str(&t).unwrap_or(Value::Null))
    }
}
#[async_trait]
impl Backend for Dropbox {
    fn caps(&self) -> Caps {
        Caps { range_write: false, max_read: 8 << 20, read_parallel: 6, upload_parallel: 2 }
    }
    async fn connect(&self) -> Result<()> {
        if self.root.is_empty() {
            return self.rpc("users/get_current_account", Value::Null, "").await.map(|_| ());
        }
        if self.stat("").await?.dir { Ok(()) } else { Err(Error::NotDir) }
    }
    async fn list(&self, path: &str) -> Result<Vec<Entry>> {
        let p = self.p(path);
        let mut v = self.rpc("files/list_folder", json!({"path": p, "limit": 2000}), &p).await?;
        let mut out = vec![];
        loop {
            for x in v["entries"].as_array().into_iter().flatten() {
                // Dokumentów Paper nie da się pobrać jako pliku.
                if x["is_downloadable"] == false {
                    continue;
                }
                if let Some(n) = x["name"].as_str() {
                    out.push(Entry { name: n.into(), meta: meta(x) });
                }
            }
            if v["has_more"] != true {
                return Ok(out);
            }
            v = self.rpc("files/list_folder/continue", json!({"cursor": v["cursor"]}), &p).await?;
        }
    }
    async fn stat(&self, path: &str) -> Result<Meta> {
        let p = self.p(path);
        if p.is_empty() {
            return Ok(Meta { dir: true, ..Default::default() });
        }
        Ok(meta(&self.rpc("files/get_metadata", json!({"path": p}), &p).await?))
    }
    async fn read(&self, path: &str, off: u64, len: u64) -> Result<Bytes> {
        let p = self.p(path);
        let url = format!("{DATA}/files/download");
        let arg = ascii(&json!({"path": p}));
        let r = self
            .api
            .send(|h| h.post(&url).header("dropbox-api-arg", &arg).header("range", net::range(off, len)))
            .await?;
        let c = r.status().as_u16();
        if c == 416 || (200..300).contains(&c) {
            return net::ranged(r, off, len).await;
        }
        Err(fail(c, &r.text().await.unwrap_or_default(), &p))
    }
    async fn put(&self, path: &str, src: &Source) -> Result<Meta> {
        let p = self.p(path);
        let commit = json!({"path": p, "mode": "overwrite", "client_modified": time::rfc3339(src.mtime), "mute": true});
        if src.size <= CHUNK {
            return Ok(meta(&self.send("files/upload", commit, src, 0, src.size, &p).await?));
        }
        let mut off = CHUNK;
        let v = self.send("files/upload_session/start", json!({"close": false}), src, 0, off, &p).await?;
        let id = v["session_id"].as_str().ok_or_else(|| Error::Net("Dropbox nie rozpoczął wysyłki".into()))?;
        let mut fails = 0;
        while off < src.size {
            let end = (off + CHUNK).min(src.size);
            let cur = json!({"session_id": id, "offset": off});
            let last = end == src.size;
            let r = if last {
                self.send("files/upload_session/finish", json!({"cursor": cur, "commit": commit}), src, off, end, &p).await
            } else {
                self.send("files/upload_session/append_v2", json!({"cursor": cur, "close": false}), src, off, end, &p).await
            };
            match r {
                Ok(v) if last => return Ok(meta(&v)),
                Ok(_) => {
                    off = end;
                    fails = 0;
                }
                Err(Error::Other(m)) if m.contains("incorrect_offset") && !last && fails < 3 => {
                    // Część dotarła, choć odpowiedź się zgubiła.
                    fails += 1;
                    off = end;
                }
                Err(e) if e.transient() && fails < 5 => {
                    fails += 1;
                    tokio::time::sleep(std::time::Duration::from_secs(1 << fails)).await;
                }
                Err(e) => return Err(e),
            }
        }
        Err(Error::Net("wysyłka".into()))
    }
    async fn mkdir(&self, path: &str) -> Result<()> {
        let p = self.p(path);
        self.rpc("files/create_folder_v2", json!({"path": p, "autorename": false}), &p).await.map(|_| ())
    }
    async fn remove_file(&self, path: &str) -> Result<()> {
        let p = self.p(path);
        self.rpc("files/delete_v2", json!({"path": p}), &p).await.map(|_| ())
    }
    async fn remove_dir(&self, path: &str) -> Result<()> {
        if !self.list(path).await?.is_empty() {
            return Err(Error::NotEmpty);
        }
        self.remove_file(path).await
    }
    async fn rename(&self, from: &str, to: &str, _dir: bool, replace: bool) -> Result<()> {
        let (a, b) = (self.p(from), self.p(to));
        let arg = json!({"from_path": a, "to_path": b, "autorename": false});
        match self.rpc("files/move_v2", arg.clone(), &b).await {
            Err(Error::Exists(_)) if replace => {
                self.remove_file(to).await?;
                self.rpc("files/move_v2", arg, &b).await.map(|_| ())
            }
            r => r.map(|_| ()),
        }
    }
    async fn space(&self) -> Result<Option<(u64, u64)>> {
        let v = self.rpc("users/get_space_usage", Value::Null, "").await?;
        let used = v["used"].as_u64().unwrap_or(0);
        Ok(v["allocation"]["allocated"].as_u64().filter(|t| *t > 0).map(|t| (t, t.saturating_sub(used))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn header_is_ascii() {
let a = ascii(&json!({"path": "/ż😀"}));
        assert!(a.is_ascii() && a.contains("\\u017c\\ud83d\\ude00"), "{a}");
    }
}
