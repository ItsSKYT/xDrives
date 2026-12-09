//! SFTP v3 z potokowaniem żądań: nie czekamy na odpowiedź przed wysłaniem następnego.
use super::ssh::{self, HostKeys};
use super::*;
use crate::config::{Connection, Secrets};
use crate::Error;
use bytes::{Buf, BufMut, BytesMut};
use futures::future::join_all;
use futures::stream::{FuturesUnordered, StreamExt};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::*};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

const BLOCK: u64 = 32 << 10;
/// Ile bloków zapisu jednego pliku może czekać na potwierdzenie.
const WINDOW: usize = 128;
const HANDLE_AGE: Duration = Duration::from_secs(5);

const OPEN: u8 = 3;
const CLOSE: u8 = 4;
const READ: u8 = 5;
const WRITE: u8 = 6;
const LSTAT: u8 = 7;
const SETSTAT: u8 = 9;
const FSETSTAT: u8 = 10;
const OPENDIR: u8 = 11;
const READDIR: u8 = 12;
const REMOVE: u8 = 13;
const MKDIR: u8 = 14;
const RMDIR: u8 = 15;
const REALPATH: u8 = 16;
const STAT: u8 = 17;
const RENAME: u8 = 18;
const EXTENDED: u8 = 200;

const F_READ: u32 = 1;
const F_WRITE: u32 = 2;
const F_CREAT: u32 = 8;
const F_TRUNC: u32 = 16;

enum Reply {
    Status(u32, String),
    Handle(Bytes),
    Data(Bytes),
    Name(Bytes),
    Attrs(Bytes),
    Ext(Bytes),
}
fn status(code: u32, msg: &str, path: &str) -> Error {
    let low = msg.to_lowercase();
    match code {
        2 | 10 => Error::NotFound(path.into()),
        3 => Error::Denied(path.into()),
        6 | 7 => Error::Net(msg.into()),
        8 => Error::Unsupported,
        11 => Error::Exists(path.into()),
        14 | 15 => Error::NoSpace,
        _ if low.contains("space") || low.contains("quota") => Error::NoSpace,
        _ if low.contains("not empty") => Error::NotEmpty,
        _ => Error::Other(format!("{path}: {}", if msg.is_empty() { "błąd serwera" } else { msg })),
    }
}
fn bad() -> Error {
    Error::Net("niezrozumiała odpowiedź serwera SFTP".into())
}

/// Kolejne pola żądania.
struct Req(BytesMut);
impl Req {
    fn new() -> Self {
        let mut b = BytesMut::with_capacity(128);
        b.put_bytes(0, 9);
        Self(b)
    }
    fn s(mut self, x: &[u8]) -> Self {
        self.0.put_u32(x.len() as u32);
        self.0.put_slice(x);
        self
    }
    fn u(mut self, x: u32) -> Self {
        self.0.put_u32(x);
        self
    }
    fn q(mut self, x: u64) -> Self {
        self.0.put_u64(x);
        self
    }
}

#[derive(Default)]
struct Pending {
    map: HashMap<u32, oneshot::Sender<Reply>>,
    dead: Option<String>,
}
struct Conn {
    tx: mpsc::UnboundedSender<Bytes>,
    pending: Mutex<Pending>,
    next: AtomicU32,
    rx_at: Mutex<Instant>,
    ext: HashMap<String, String>,
    _ssh: russh::client::Handle<ssh::Client>,
}
impl Conn {
    fn alive(&self) -> bool {
        self.pending.lock().dead.is_none()
    }
    fn kill(&self, why: &str) {
        let mut p = self.pending.lock();
        if p.dead.is_none() {
            p.dead = Some(why.into());
            p.map.clear();
            // Pusty pakiet kończy zadanie wysyłające, a z nim kanał.
            let _ = self.tx.send(Bytes::new());
        }
    }
    fn send(&self, ty: u8, r: Req, want: bool) -> Result<Option<(u32, oneshot::Receiver<Reply>)>> {
        let id = self.next.fetch_add(1, Relaxed);
        let mut b = r.0;
        let len = b.len() as u32 - 4;
        b[..4].copy_from_slice(&len.to_be_bytes());
        b[4] = ty;
        b[5..9].copy_from_slice(&id.to_be_bytes());
        let mut p = self.pending.lock();
        if let Some(d) = &p.dead {
            return Err(Error::Net(d.clone()));
        }
        let rx = want.then(|| {
            let (tx, rx) = oneshot::channel();
            p.map.insert(id, tx);
            (id, rx)
        });
        let _ = self.tx.send(b.freeze());
        Ok(rx)
    }
    async fn call(&self, ty: u8, r: Req) -> Result<Reply> {
        let Some((id, mut rx)) = self.send(ty, r, true)? else { return Err(bad()) };
        struct Forget<'a>(&'a Conn, u32);
        impl Drop for Forget<'_> {
            fn drop(&mut self) {
                self.0.pending.lock().map.remove(&self.1);
            }
        }
        let _f = Forget(self, id);
        let dead = || Error::Net(self.pending.lock().dead.clone().unwrap_or_else(|| "rozłączono".into()));
        let start = Instant::now();
        loop {
            match tokio::time::timeout(Duration::from_secs(5), &mut rx).await {
                Ok(Ok(r)) => return Ok(r),
                Ok(Err(_)) => return Err(dead()),
                Err(_) => {
                    let quiet = self.rx_at.lock().elapsed();
                    if start.elapsed() > Duration::from_secs(20) && quiet > Duration::from_secs(20) {
                        self.kill("serwer przestał odpowiadać");
                        return Err(dead());
                    }
                }
            }
        }
    }
    async fn ok(&self, ty: u8, r: Req, path: &str) -> Result<()> {
        match self.call(ty, r).await? {
            Reply::Status(0, _) => Ok(()),
            Reply::Status(c, m) => Err(status(c, &m, path)),
            _ => Err(bad()),
        }
    }
    async fn open(self: &Arc<Self>, ty: u8, r: Req, path: &str) -> Result<Open> {
        match self.call(ty, r).await? {
            Reply::Handle(h) => Ok(Open { conn: self.clone(), h, at: Instant::now(), closed: false }),
            Reply::Status(c, m) => Err(status(c, &m, path)),
            _ => Err(bad()),
        }
    }
    async fn attrs(&self, ty: u8, path: &str) -> Result<Attrs> {
        match self.call(ty, Req::new().s(path.as_bytes())).await? {
            Reply::Attrs(mut b) => attrs(&mut b).ok_or_else(bad),
            Reply::Status(c, m) => Err(status(c, &m, path)),
            _ => Err(bad()),
        }
    }
    fn has(&self, e: &str) -> bool {
        self.ext.contains_key(e)
    }
}

/// Otwarty uchwyt na serwerze; zamyka się sam.
struct Open {
    conn: Arc<Conn>,
    h: Bytes,
    at: Instant,
    closed: bool,
}
impl Open {
    async fn close(mut self, path: &str) -> Result<()> {
        self.closed = true;
        self.conn.ok(CLOSE, Req::new().s(&self.h), path).await
    }
    /// Odczytuje [off, off+len); krócej tylko na końcu pliku.
    async fn read(&self, off: u64, len: u64) -> Result<Bytes> {
        let parts = (0..len.div_ceil(BLOCK)).map(|i| async move {
            let (a, n) = (off + i * BLOCK, BLOCK.min(len - i * BLOCK));
            let mut got: Vec<Bytes> = vec![];
            let mut k = 0;
            while k < n {
                let r = Req::new().s(&self.h).q(a + k).u((n - k) as u32);
                match self.conn.call(READ, r).await? {
                    Reply::Data(d) if !d.is_empty() => {
                        k += d.len() as u64;
                        got.push(d);
                    }
                    Reply::Status(1, _) | Reply::Data(_) => break,
                    Reply::Status(c, m) => return Err(status(c, &m, "odczyt")),
                    _ => return Err(bad()),
                }
            }
            Ok((got, k == n))
        });
        let mut out = BytesMut::with_capacity(len as usize);
        for p in join_all(parts).await {
            let (got, full) = p?;
            got.iter().for_each(|d| out.extend_from_slice(d));
            if !full {
                break;
            }
        }
        Ok(out.freeze())
    }
    /// Wysyła fragmenty pliku lokalnego.
    async fn write(&self, src: &Source, ranges: &[(u64, u64)]) -> Result<()> {
        let mut todo =
            ranges.iter().flat_map(|&(a, b)| (a..b).step_by(BLOCK as usize).map(move |o| (o, BLOCK.min(b - o))));
        let mut busy = FuturesUnordered::new();
        loop {
            while busy.len() < WINDOW {
                let Some((o, n)) = todo.next() else { break };
                let d = src.read_at(o, n as usize)?;
                if (d.len() as u64) < n {
                    return Err(Error::Other("plik skrócono w trakcie wysyłki".into()));
                }
                let mut r = Req::new();
                r.0.reserve(d.len() + self.h.len() + 16);
                let r = r.s(&self.h).q(o).s(&d);
                busy.push(async move {
                    self.conn.ok(WRITE, r, "zapis").await?;
                    (src.progress)(n);
                    Ok::<_, Error>(())
                });
            }
            match busy.next().await {
                Some(r) => r?,
                None => return Ok(()),
            }
        }
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        if !self.closed {
            let _ = self.conn.send(CLOSE, Req::new().s(&self.h), false);
        }
    }
}

struct Attrs {
    size: u64,
    mode: Option<u32>,
    mtime: u32,
}
impl Attrs {
    fn kind(&self) -> u32 {
        self.mode.unwrap_or(0o100_000) & 0o170_000
    }
    fn meta(&self) -> Meta {
        let dir = self.kind() == 0o040_000;
        Meta { dir, size: if dir { 0 } else { self.size }, mtime: from_unix(self.mtime as i64, 0) }
    }
}
fn u32_(b: &mut Bytes) -> Option<u32> {
    (b.len() >= 4).then(|| b.get_u32())
}
fn u64_(b: &mut Bytes) -> Option<u64> {
    (b.len() >= 8).then(|| b.get_u64())
}
fn str_(b: &mut Bytes) -> Option<Bytes> {
    let n = u32_(b)? as usize;
    (b.len() >= n).then(|| b.split_to(n))
}
fn text(b: &mut Bytes) -> Option<String> {
    Some(String::from_utf8_lossy(&str_(b)?).into_owned())
}
fn attrs(b: &mut Bytes) -> Option<Attrs> {
    let f = u32_(b)?;
    let mut a = Attrs { size: 0, mode: None, mtime: 0 };
    if f & 1 != 0 {
        a.size = u64_(b)?;
    }
    if f & 2 != 0 {
        u64_(b)?;
    }
    if f & 4 != 0 {
        a.mode = Some(u32_(b)?);
    }
    if f & 8 != 0 {
        u32_(b)?;
        a.mtime = u32_(b)?;
    }
    if f & 0x8000_0000 != 0 {
        for _ in 0..u32_(b)? {
            str_(b)?;
            str_(b)?;
        }
    }
    Some(a)
}

type Handles = HashMap<(String, usize), Arc<tokio::sync::OnceCell<Open>>>;

/// Połączenie 0 obsługuje katalogi i atrybuty, pozostałe przesyłają dane.
const CONNS: usize = 3;
pub struct Sftp {
    cfg: Connection,
    sec: Secrets,
    hosts: Arc<HostKeys>,
    conns: [tokio::sync::Mutex<Option<Arc<Conn>>>; CONNS],
    /// Dodatkowe połączenia się nie udały (np. limit serwera): nie próbuj do tej chwili.
    solo: Mutex<Option<Instant>>,
    root: OnceLock<String>,
    handles: Mutex<Handles>,
    turn: AtomicUsize,
    stopped: AtomicBool,
}
impl Sftp {
    pub fn new(cfg: Connection, sec: Secrets, hosts: Arc<HostKeys>) -> Self {
        Self {
            cfg,
            sec,
            hosts,
            conns: Default::default(),
            solo: Mutex::default(),
            root: OnceLock::new(),
            handles: Mutex::default(),
            turn: AtomicUsize::new(0),
            stopped: AtomicBool::new(false),
        }
    }
    async fn dial(&self) -> Result<Arc<Conn>> {
        if self.stopped.load(SeqCst) {
            return Err(Error::Other("dysk odłączony".into()));
        }
        let h = ssh::connect(&self.cfg, &self.sec, &self.hosts).await?;
        let go = async {
            let ch = h.channel_open_session().await.map_err(ssh::err)?;
            ch.request_subsystem(true, "sftp").await.map_err(ssh::err)?;
            let (mut rd, wr) = ch.split();
            let mut init = BytesMut::new();
            init.put_slice(&[0, 0, 0, 5, 1, 0, 0, 0, 3]);
            wr.data_bytes(init.freeze()).await.map_err(ssh::err)?;
            let mut buf = BytesMut::new();
            let mut v = loop {
                if let Some(p) = packet(&mut buf)? {
                    break p;
                }
                match rd.wait().await {
                    Some(russh::ChannelMsg::Data { data }) => buf.extend_from_slice(&data),
                    Some(russh::ChannelMsg::Failure) => {
                        return Err(Error::Other("serwer nie ma włączonego SFTP".into()));
                    }
                    Some(russh::ChannelMsg::Eof | russh::ChannelMsg::Close) | None => {
                        return Err(Error::Net("serwer zamknął sesję SFTP".into()));
                    }
                    Some(_) => {}
                }
            };
            if v.len() < 5 || v.get_u8() != 2 {
                return Err(bad());
            }
            v.advance(4);
            let mut ext = HashMap::new();
            while let (Some(a), Some(b)) = (text(&mut v), text(&mut v)) {
                ext.insert(a, b);
            }
            Ok((rd, wr, buf, ext))
        };
        let (mut rd, wr, mut buf, ext) = tokio::time::timeout(Duration::from_secs(20), go)
            .await
            .map_err(|_| Error::Net("serwer nie odpowiada".into()))??;
        let (tx, mut q) = mpsc::unbounded_channel::<Bytes>();
        let conn = Arc::new(Conn {
            tx,
            pending: Mutex::default(),
            next: AtomicU32::new(1),
            rx_at: Mutex::new(Instant::now()),
            ext,
            _ssh: h,
        });
        tokio::spawn(async move {
            while let Some(b) = q.recv().await {
                if b.is_empty() || wr.data_bytes(b).await.is_err() {
                    break;
                }
            }
            let _ = tokio::time::timeout(Duration::from_secs(2), wr.close()).await;
        });
        let w = Arc::downgrade(&conn);
        tokio::spawn(async move {
            loop {
                let m = rd.wait().await;
                let Some(c) = w.upgrade() else { return };
                match m {
                    Some(russh::ChannelMsg::Data { data }) => {
                        *c.rx_at.lock() = Instant::now();
                        buf.extend_from_slice(&data);
                        loop {
                            match packet(&mut buf) {
                                Ok(Some(p)) => dispatch(&c, p),
                                Ok(None) => break,
                                Err(_) => return c.kill("błędne dane od serwera"),
                            }
                        }
                    }
                    Some(russh::ChannelMsg::Eof | russh::ChannelMsg::Close) | None => {
                        return c.kill("połączenie z serwerem przerwane");
                    }
                    Some(_) => {}
                }
            }
        });
        Ok(conn)
    }
    async fn conn(&self, i: usize) -> Result<Arc<Conn>> {
        let solo = self.solo.lock().is_some_and(|t| t > Instant::now());
        if i > 0 && solo {
            return Box::pin(self.conn(0)).await;
        }
        let mut g = self.conns[i].lock().await;
        if let Some(c) = g.as_ref().filter(|c| c.alive()) {
            return Ok(c.clone());
        }
        if i > 0 {
            // Najpierw główne połączenie: jeśli padło, nie ma sensu próbować dodatkowych.
            let main = Box::pin(self.conn(0)).await?;
            return Ok(match self.dial().await {
                Ok(c) => {
                    *g = Some(c.clone());
                    c
                }
                Err(e) => {
                    tracing::info!("dodatkowe połączenie SFTP: {e}");
                    *self.solo.lock() = Some(Instant::now() + Duration::from_secs(120));
                    main
                }
            });
        }
        let c = self.dial().await?;
        *g = Some(c.clone());
        Ok(c)
    }
    async fn meta(&self) -> Result<Arc<Conn>> {
        self.conn(0).await
    }
    async fn data(&self) -> Result<Arc<Conn>> {
        self.conn(1 + self.turn.fetch_add(1, Relaxed) % (CONNS - 1)).await
    }
    fn p(&self, path: &str) -> String {
        let r = self.root.get().map_or("/", String::as_str);
        match (r, path) {
            (r, "") => r.into(),
            ("/", p) => format!("/{p}"),
            (r, p) => format!("{r}/{p}"),
        }
    }
    fn forget(&self, path: &str) {
        self.handles.lock().retain(|k, _| k.0 != path);
    }
    fn forget_tree(&self, path: &str) {
        let pre = format!("{path}/");
        self.handles.lock().retain(|k, _| k.0 != path && !k.0.starts_with(&pre));
    }
    async fn finish(&self, f: Open, p: &str, t: FileTime) -> Result<Meta> {
        let c = f.conn.clone();
        let m = to_unix(t) as u32;
        // Nieudane ustawienie daty nie jest powodem, by uznać wysyłkę za nieudaną.
        match c.ok(FSETSTAT, Req::new().s(&f.h).u(8).u(m).u(m), p).await {
            Err(e) if e.transient() => return Err(e),
            _ => {}
        }
        f.close(p).await?;
        Ok(c.attrs(STAT, p).await?.meta())
    }
}
fn packet(b: &mut BytesMut) -> Result<Option<Bytes>> {
    if b.len() < 4 {
        return Ok(None);
    }
    let n = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize;
    if n > 4 << 20 || n == 0 {
        return Err(bad());
    }
    if b.len() < n + 4 {
        return Ok(None);
    }
    b.advance(4);
    Ok(Some(b.split_to(n).freeze()))
}
fn dispatch(c: &Conn, mut p: Bytes) {
    let ty = p.get_u8();
    let Some(id) = u32_(&mut p) else { return };
    let Some(tx) = c.pending.lock().map.remove(&id) else { return };
    let r = match ty {
        101 => {
            let code = u32_(&mut p).unwrap_or(4);
            Some(Reply::Status(code, text(&mut p).unwrap_or_default()))
        }
        102 => str_(&mut p).map(Reply::Handle),
        103 => str_(&mut p).map(Reply::Data),
        104 => Some(Reply::Name(p)),
        105 => Some(Reply::Attrs(p)),
        201 => Some(Reply::Ext(p)),
        _ => None,
    };
    if let Some(r) = r {
        let _ = tx.send(r);
    }
}

#[async_trait]
impl Backend for Sftp {
    fn caps(&self) -> Caps {
        Caps { range_write: true, max_read: 1 << 20, read_parallel: 16, upload_parallel: 4 }
    }
    async fn connect(&self) -> Result<()> {
        let c = self.meta().await?;
        let want = self.cfg.remote_path.trim();
        let want = if want.len() > 1 { want.trim_end_matches('/') } else { want };
        let want = want.strip_prefix("~/").unwrap_or(want);
        let want = if want.is_empty() || want == "~" { "." } else { want };
        let root = match c.call(REALPATH, Req::new().s(want.as_bytes())).await? {
            Reply::Name(mut b) => {
                u32_(&mut b);
                text(&mut b).ok_or_else(bad)?
            }
            Reply::Status(s, m) => return Err(status(s, &m, want)),
            _ => return Err(bad()),
        };
        let a = c.attrs(STAT, &root).await?;
        if a.mode.is_some() && !a.meta().dir {
            return Err(Error::NotDir);
        }
        let _ = self.root.set(root);
        Ok(())
    }
    async fn list(&self, path: &str) -> Result<Vec<Entry>> {
        let p = self.p(path);
        let c = self.meta().await?;
        let d = c.open(OPENDIR, Req::new().s(p.as_bytes()), &p).await?;
        let (mut out, mut links) = (vec![], vec![]);
        let mut batch = 1;
        'all: loop {
            let r = join_all((0..batch).map(|_| c.call(READDIR, Req::new().s(&d.h)))).await;
            batch = 6;
            for x in r {
                match x? {
                    Reply::Name(mut b) => {
                        for _ in 0..u32_(&mut b).ok_or_else(bad)? {
                            let n = text(&mut b).ok_or_else(bad)?;
                            str_(&mut b).ok_or_else(bad)?;
                            let a = attrs(&mut b).ok_or_else(bad)?;
                            if n == "." || n == ".." {
                                continue;
                            }
                            match a.kind() {
                                0o120_000 => links.push(n),
                                0o100_000 | 0o040_000 | 0 => out.push(Entry { name: n, meta: a.meta() }),
                                _ => {}
                            }
                        }
                    }
                    Reply::Status(1, _) => break 'all,
                    Reply::Status(s, m) => return Err(status(s, &m, &p)),
                    _ => return Err(bad()),
                }
            }
        }
        // Dowiązania pokazujemy jako to, na co wskazują.
        for chunk in links.chunks(64) {
            let r = join_all(chunk.iter().map(|n| {
                let full = if p == "/" { format!("/{n}") } else { format!("{p}/{n}") };
                let c = &c;
                async move { c.attrs(STAT, &full).await }
            }))
            .await;
            for (n, a) in chunk.iter().zip(r) {
                match a {
                    Ok(a) => out.push(Entry { name: n.clone(), meta: a.meta() }),
                    Err(e) if e.transient() => return Err(e),
                    Err(_) => {}
                }
            }
        }
        Ok(out)
    }
    async fn stat(&self, path: &str) -> Result<Meta> {
        let p = self.p(path);
        Ok(self.meta().await?.attrs(STAT, &p).await?.meta())
    }
    async fn read(&self, path: &str, off: u64, len: u64) -> Result<Bytes> {
        let p = self.p(path);
        let i = 1 + (off >> 20) as usize % (CONNS - 1);
        let key = (p.clone(), i);
        let cell = {
            let mut g = self.handles.lock();
            g.retain(|_, v| v.get().is_none_or(|o| o.at.elapsed() < HANDLE_AGE && o.conn.alive()));
            g.entry(key.clone()).or_default().clone()
        };
        let open = || async {
            let c = self.conn(i).await?;
            c.open(OPEN, Req::new().s(p.as_bytes()).u(F_READ).u(0), &p).await
        };
        let r = match cell.get_or_try_init(open).await {
            Ok(o) => o.read(off, len).await,
            Err(e) => Err(e),
        };
        if r.is_err() {
            self.handles.lock().remove(&key);
        }
        r
    }
    async fn put(&self, path: &str, src: &Source) -> Result<Meta> {
        let p = self.p(path);
        self.forget(&p);
        let c = self.data().await?;
        let f = c.open(OPEN, Req::new().s(p.as_bytes()).u(F_WRITE | F_CREAT | F_TRUNC).u(0), &p).await?;
        f.write(src, &[(0, src.size)]).await?;
        self.finish(f, &p, src.mtime).await
    }
    async fn patch(&self, path: &str, src: &Source, keep: u64, ranges: &[(u64, u64)]) -> Result<Meta> {
        let p = self.p(path);
        self.forget(&p);
        let c = self.data().await?;
        let f = c.open(OPEN, Req::new().s(p.as_bytes()).u(F_WRITE).u(0), &p).await?;
        let mut size = c.attrs(STAT, &p).await?.size;
        if size > keep {
            c.ok(FSETSTAT, Req::new().s(&f.h).u(1).q(keep), &p).await?;
            size = keep;
        }
        f.write(src, ranges).await?;
        let end = ranges.iter().map(|r| r.1).max().unwrap_or(0).max(size);
        if end != src.size {
            c.ok(FSETSTAT, Req::new().s(&f.h).u(1).q(src.size), &p).await?;
        }
        self.finish(f, &p, src.mtime).await
    }
    async fn mkdir(&self, path: &str) -> Result<()> {
        let p = self.p(path);
        let c = self.meta().await?;
        match c.ok(MKDIR, Req::new().s(p.as_bytes()).u(0), &p).await {
            Err(Error::Other(_)) if c.attrs(STAT, &p).await.is_ok() => Err(Error::Exists(p)),
            r => r,
        }
    }
    async fn remove_file(&self, path: &str) -> Result<()> {
        let p = self.p(path);
        self.forget(&p);
        self.meta().await?.ok(REMOVE, Req::new().s(p.as_bytes()), &p).await
    }
    async fn remove_dir(&self, path: &str) -> Result<()> {
        let p = self.p(path);
        let c = self.meta().await?;
        match c.ok(RMDIR, Req::new().s(p.as_bytes()), &p).await {
            Err(Error::Other(_)) => {
                // Dowiązanie do katalogu usuwa się jak plik.
                if c.attrs(LSTAT, &p).await.is_ok_and(|a| a.kind() == 0o120_000) {
                    return c.ok(REMOVE, Req::new().s(p.as_bytes()), &p).await;
                }
                Err(Error::NotEmpty)
            }
            r => r,
        }
    }
    async fn rename(&self, from: &str, to: &str, dir: bool, replace: bool) -> Result<()> {
        let (a, b) = (self.p(from), self.p(to));
        self.forget_tree(&a);
        self.forget_tree(&b);
        let c = self.meta().await?;
        if replace && c.has("posix-rename@openssh.com") {
            let r = Req::new().s(b"posix-rename@openssh.com").s(a.as_bytes()).s(b.as_bytes());
            return c.ok(EXTENDED, r, &a).await;
        }
        let go = || c.ok(RENAME, Req::new().s(a.as_bytes()).s(b.as_bytes()), &a);
        match go().await {
            Err(Error::Other(m)) => {
                if c.attrs(STAT, &b).await.is_err() {
                    return Err(Error::Other(m));
                }
                if !replace || dir {
                    return Err(Error::Exists(b));
                }
                c.ok(REMOVE, Req::new().s(b.as_bytes()), &b).await?;
                go().await
            }
            r => r,
        }
    }
    async fn set_mtime(&self, path: &str, t: FileTime) -> Result<()> {
        let p = self.p(path);
        let m = to_unix(t) as u32;
        self.meta().await?.ok(SETSTAT, Req::new().s(p.as_bytes()).u(8).u(m).u(m), &p).await
    }
    async fn space(&self) -> Result<Option<(u64, u64)>> {
        let c = self.meta().await?;
        if !c.has("statvfs@openssh.com") {
            return Ok(None);
        }
        let r = Req::new().s(b"statvfs@openssh.com").s(self.p("").as_bytes());
        match c.call(EXTENDED, r).await? {
            Reply::Ext(mut b) => {
                let v: Vec<u64> = (0..5).filter_map(|_| u64_(&mut b)).collect();
                let [bsize, frsize, blocks, _, avail] = v[..] else { return Ok(None) };
                let k = if frsize > 0 { frsize } else { bsize };
                Ok(Some((blocks.saturating_mul(k), avail.saturating_mul(k))))
            }
            _ => Ok(None),
        }
    }
    async fn close(&self) {
        self.stopped.store(true, SeqCst);
        self.handles.lock().clear();
        for c in &self.conns {
            if let Some(c) = c.lock().await.take() {
                c.kill("dysk odłączony");
            }
        }
    }
}
