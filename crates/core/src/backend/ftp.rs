//! FTP i FTPS (jawny TLS, a na porcie 990 niejawny).
use super::*;
use crate::config::{Connection, Protocol, Secrets};
use crate::{net, time, Error};
use parking_lot::Mutex;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use tokio::time::timeout;

const CONNS: usize = 4;
const WAIT: Duration = Duration::from_secs(30);
/// Otwarty strumień odczytu czeka tyle na ciąg dalszy.
const STREAM_AGE: Duration = Duration::from_secs(5);

trait Io: AsyncRead + AsyncWrite + Send + Sync + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Sync + Unpin> Io for T {}

struct Stream {
    path: String,
    pos: u64,
    io: Box<dyn Io>,
}
struct Ctrl {
    io: BufReader<Box<dyn Io>>,
    peer: std::net::IpAddr,
    stream: Option<Stream>,
    used: Instant,
    epsv: bool,
    /// Kanały danych muszą wznawiać sesję TLS właśnie tego połączenia.
    tls: Option<tokio_rustls::TlsConnector>,
}
#[derive(Default, Clone)]
struct Feats {
    mlsd: bool,
    mlst: bool,
    mfmt: bool,
    home: String,
}
struct Reply {
    code: u16,
    text: String,
}

pub struct Ftp {
    host: String,
    port: u16,
    user: String,
    pass: String,
    root: String,
    tls: Option<rustls::ClientConfig>,
    idle: Mutex<Vec<Ctrl>>,
    permits: Semaphore,
    feats: OnceLock<Feats>,
}

fn late() -> Error {
    Error::Net("serwer nie odpowiada".into())
}
async fn lim<T>(f: impl std::future::Future<Output = std::io::Result<T>>) -> Result<T> {
    timeout(WAIT, f).await.map_err(|_| late())?.map_err(|e| Error::Net(e.to_string()))
}
impl Reply {
    fn err(&self, path: &str) -> Error {
        let low = self.text.to_lowercase();
        let m = format!("{path}: {} {}", self.code, self.text.trim());
        match self.code {
            530 | 532 => Error::Auth(self.text.clone()),
            452 | 552 => Error::NoSpace,
            500 | 502 | 504 => Error::Unsupported,
            c if c < 500 => Error::Net(m),
            _ if low.contains("not empty") => Error::NotEmpty,
            _ if low.contains("exists") => Error::Exists(path.into()),
            _ if low.contains("denied") || low.contains("permi") || low.contains("not allowed") => Error::Denied(m),
            550 | 553 => Error::NotFound(format!("{path}: {}", self.text.trim())),
            _ => Error::Other(m),
        }
    }
    fn need(self, class: u16, path: &str) -> Result<Reply> {
        if self.code / 100 == class { Ok(self) } else { Err(self.err(path)) }
    }
}
impl Ctrl {
    async fn reply(&mut self) -> Result<Reply> {
        let (mut text, mut code) = (String::new(), String::new());
        loop {
            let mut b = vec![];
            lim(self.io.read_until(b'\n', &mut b)).await?;
            if b.is_empty() {
                return Err(Error::Net("serwer zamknął połączenie".into()));
            }
            let l = String::from_utf8_lossy(&b).trim_end().to_string();
            text.push_str(l.get(4..).unwrap_or(&l));
            text.push('\n');
            if code.is_empty() {
                code = l.get(..3).unwrap_or_default().into();
                if l.as_bytes().get(3) != Some(&b'-') {
                    break;
                }
            } else if l.starts_with(&format!("{code} ")) {
                break;
            }
            if text.len() > 1 << 16 {
                break;
            }
        }
        let code = code.parse().map_err(|_| Error::Net("to nie jest serwer FTP".into()))?;
        Ok(Reply { code, text })
    }
    async fn cmd(&mut self, c: &str) -> Result<Reply> {
        if c.contains(['\r', '\n', '\0']) {
            return Err(Error::Other("niedozwolony znak w nazwie".into()));
        }
        lim(async {
            self.io.write_all(format!("{c}\r\n").as_bytes()).await?;
            self.io.flush().await
        })
        .await?;
        self.reply().await
    }
    /// Kończy niedoczytany strumień, żeby połączenie nadawało się do innych poleceń.
    async fn abort(&mut self) -> Result<()> {
        if self.stream.take().is_some() {
            timeout(Duration::from_secs(3), self.reply()).await.map_err(|_| late())??;
        }
        Ok(())
    }
}

impl Ftp {
    pub fn new(c: &Connection, s: &Secrets) -> Result<Self> {
        let tls = if c.protocol == Protocol::Ftps {
            Some(net::tls12(c.extra.insecure_tls)?)
        } else {
            None
        };
        let p = c.remote_path.trim();
        Ok(Self {
            host: c.host().into(),
            port: c.port.unwrap_or(21),
            user: if c.user().is_empty() { "anonymous".into() } else { c.user().into() },
            pass: s.password.clone().unwrap_or_else(|| "anonymous@".into()),
            root: if p.len() > 1 { p.trim_end_matches('/').into() } else { p.into() },
            tls,
            idle: Mutex::default(),
            permits: Semaphore::new(CONNS),
            feats: OnceLock::new(),
        })
    }
    async fn secure(&self, tls: &Option<tokio_rustls::TlsConnector>, t: Box<dyn Io>) -> Result<Box<dyn Io>> {
        let Some(tls) = tls else { return Ok(t) };
        let n = rustls::pki_types::ServerName::try_from(self.host.clone()).map_err(|e| Error::Other(e.to_string()))?;
        match timeout(WAIT, tls.connect(n, t)).await {
            Err(_) => Err(late()),
            Ok(Ok(s)) => Ok(Box::new(s)),
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::InvalidData => {
                Err(Error::Auth(format!("certyfikat lub szyfrowanie: {e}")))
            }
            Ok(Err(e)) => Err(Error::Net(e.to_string())),
        }
    }
    async fn dial(&self) -> Result<Ctrl> {
        let t = lim(TcpStream::connect((&self.host[..], self.port))).await?;
        let _ = t.set_nodelay(true);
        let peer = t.peer_addr()?.ip();
        let tls = self.tls.clone().map(|mut c| {
            c.resumption = rustls::client::Resumption::in_memory_sessions(8);
            tokio_rustls::TlsConnector::from(Arc::new(c))
        });
        let implicit = self.tls.is_some() && self.port == 990;
        let mut io: Box<dyn Io> = Box::new(t);
        if implicit {
            io = self.secure(&tls, io).await?;
        }
        let mut c = Ctrl { io: BufReader::new(io), peer, stream: None, used: Instant::now(), epsv: true, tls };
        c.reply().await?.need(2, "połączenie")?;
        if self.tls.is_some() && !implicit {
            if c.cmd("AUTH TLS").await?.code / 100 != 2 {
                return Err(Error::Auth("serwer nie obsługuje szyfrowania TLS".into()));
            }
            let plain = std::mem::replace(&mut c.io, BufReader::new(Box::new(tokio::io::empty())));
            c.io = BufReader::new(self.secure(&c.tls, plain.into_inner()).await?);
        }
        let r = c.cmd(&format!("USER {}", self.user)).await?;
        let r = if r.code == 331 { c.cmd(&format!("PASS {}", self.pass)).await? } else { r };
        match r.code {
            230 | 202 | 232 => {}
            421 | 450 => return Err(Error::Net(r.text)),
            _ => {
                let low = r.text.to_lowercase();
                // Limit połączeń bywa zgłaszany jako błąd logowania.
                if low.contains("too many") || low.contains("maximum") {
                    return Err(Error::Net(r.text));
                }
                return Err(Error::Auth(r.text.trim().into()));
            }
        }
        if self.tls.is_some() {
            c.cmd("PBSZ 0").await?;
            c.cmd("PROT P").await?.need(2, "PROT P")?;
        }
        c.cmd("TYPE I").await?.need(2, "TYPE I")?;
        if self.feats.get().is_none() {
            let f = c.cmd("FEAT").await?.text.to_uppercase();
            let has = |x: &str| f.lines().any(|l| l.trim().starts_with(x));
            let pwd = c.cmd("PWD").await?.text;
            let home = pwd.split_once('"').and_then(|x| x.1.rsplit_once('"')).map_or("/".into(), |x| x.0.replace("\"\"", "\""));
            let _ = self.feats.set(Feats { mlsd: has("MLSD") || has("MLST"), mlst: has("MLST"), mfmt: has("MFMT"), home });
        }
        let _ = c.cmd("OPTS UTF8 ON").await?;
        Ok(c)
    }
    /// Wolne połączenie; `want` to strumień, który można kontynuować.
    async fn get(&self, want: Option<(&str, u64)>) -> Result<Ctrl> {
        let start = Instant::now();
        loop {
            let c = {
                let mut g = self.idle.lock();
                let same = want.and_then(|(p, off)| {
                    g.iter().position(|c| {
                        let near = |s: &Stream| s.path == p && s.pos <= off && off - s.pos <= 512 << 10;
                        c.used.elapsed() < STREAM_AGE && c.stream.as_ref().is_some_and(near)
                    })
                });
                let i = same
                    .or_else(|| g.iter().position(|c| c.stream.is_none()))
                    .or_else(|| g.iter().position(|c| c.used.elapsed() > STREAM_AGE))
                    .or_else(|| (g.len() >= CONNS).then_some(0));
                i.map(|i| (g.swap_remove(i), same.is_some()))
            };
            if let Some((mut c, same)) = c {
                if same {
                    return Ok(c);
                }
                if c.abort().await.is_err() {
                    continue;
                }
                let ok = c.used.elapsed() < Duration::from_secs(15) || c.cmd("NOOP").await.is_ok_and(|r| r.code / 100 == 2);
                if ok {
                    return Ok(c);
                }
                continue;
            }
            match self.dial().await {
                Err(e) if e.transient() && self.permits.available_permits() < CONNS - 1 && start.elapsed() < WAIT => {
                    // Serwer nie chce więcej połączeń: poczekaj, aż zwolni się któreś z istniejących.
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                r => return r,
            }
        }
    }
    fn give(&self, mut c: Ctrl) {
        c.used = Instant::now();
        self.idle.lock().push(c);
    }
    fn p(&self, path: &str) -> String {
        let home = || self.feats.get().map_or("/", |f| &f.home[..]).trim_end_matches('/').to_string();
        let r = match &self.root[..] {
            "" | "~" => home(),
            "/" => String::new(),
            r if r.starts_with('/') => r.into(),
            r => format!("{}/{}", home(), r.trim_start_matches("~/")),
        };
        if path.is_empty() && !r.is_empty() { r } else { format!("{r}/{path}") }
    }
    fn f(&self) -> Feats {
        self.feats.get().cloned().unwrap_or_default()
    }
    async fn data(&self, c: &mut Ctrl) -> Result<TcpStream> {
        let mut port = None;
        if c.epsv {
            let r = c.cmd("EPSV").await?;
            port = (r.code == 229).then(|| r.text.split("|||").nth(1)?.split('|').next()?.parse().ok()).flatten();
            c.epsv = port.is_some();
        }
        if port.is_none() {
            let r = c.cmd("PASV").await?.need(2, "PASV")?;
            let t = r.text.split_once('(').map_or(&r.text[..], |x| x.1);
            let n: Vec<u16> =
                t.split(|x: char| !x.is_ascii_digit()).filter(|x| !x.is_empty()).filter_map(|x| x.parse().ok()).collect();
            // Adres z odpowiedzi pomijamy: za NAT-em bywa wewnętrzny.
            port = match n[..] {
                [_, _, _, _, a, b, ..] if a < 256 && b < 256 => Some(a * 256 + b),
                _ => None,
            };
        }
        let port = port.ok_or_else(|| Error::Net("tryb pasywny nie działa".into()))?;
        let t = lim(TcpStream::connect((c.peer, port))).await?;
        let _ = t.set_nodelay(true);
        Ok(t)
    }
    /// Otwiera kanał danych i wydaje polecenie.
    async fn open(&self, c: &mut Ctrl, cmd: &str, rest: u64, path: &str) -> Result<Box<dyn Io>> {
        let t = self.data(c).await?;
        if rest > 0 {
            c.cmd(&format!("REST {rest}")).await?.need(3, path)?;
        }
        c.cmd(cmd).await?.need(1, path)?;
        self.secure(&c.tls, Box::new(t)).await
    }
    /// Wykonuje operację na połączeniu z puli. Po błędzie sieci połączenie jest porzucane.
    async fn run<T, F>(&self, f: F) -> Result<T>
    where
        F: for<'a> FnOnce(&'a Self, &'a mut Ctrl) -> futures::future::BoxFuture<'a, Result<T>>,
    {
        let _p = self.permits.acquire().await.map_err(|_| late())?;
        let mut c = self.get(None).await?;
        let r = f(self, &mut c).await;
        if !matches!(&r, Err(e) if e.transient()) {
            self.give(c);
        }
        r
    }
    async fn simple(&self, cmd: String, path: &str) -> Result<()> {
        let path = path.to_string();
        self.run(|_, c| Box::pin(async move { c.cmd(&cmd).await?.need(2, &path).map(|_| ()) })).await
    }
    fn forget(&self, path: &str) {
        // Strumień pliku, który się zmienia, jest już nieaktualny.
        for c in self.idle.lock().iter_mut() {
            if c.stream.as_ref().is_some_and(|s| s.path == path || s.path.starts_with(&format!("{path}/"))) {
                c.used = Instant::now() - STREAM_AGE * 2;
            }
        }
    }
    async fn listing(&self, path: &str) -> Result<Vec<Entry>> {
        let p = self.p(path);
        let mlsd = self.f().mlsd;
        self.run(|me, c| {
            Box::pin(async move {
                c.cmd(&format!("CWD {p}")).await?.need(2, &p)?;
                let list = if mlsd { "MLSD" } else { "LIST -a" };
                let mut io = match me.open(c, list, 0, &p).await {
                    // Katalog istnieje (CWD się udało), więc to chwilowy kłopot albo „brak plików”.
                    Err(Error::NotFound(m)) => {
                        let low = m.to_lowercase();
                        if low.contains("no files") || low.contains("empty") {
                            return Ok(vec![]);
                        }
                        return Err(Error::Net(format!("serwer nie podał listy katalogu {m}")));
                    }
                    r => r?,
                };
                let mut b = vec![];
                read_all(&mut io, &mut b).await?;
                drop(io);
                let r = c.reply().await?;
                if r.code / 100 != 2 {
                    return Err(Error::Net(format!("lista katalogu {p}: {}", r.text.trim())));
                }
                let t = String::from_utf8_lossy(&b);
                let mut out = vec![];
                for l in t.lines() {
                    let e = if mlsd { mlsd_line(l) } else { list_line(l) };
                    let Some((mut e, link)) = e else { continue };
                    if e.name == "." || e.name == ".." || e.name.contains('/') {
                        continue;
                    }
                    if link {
                        let full = format!("{}/{}", p.trim_end_matches('/'), e.name);
                        e.meta.dir = c.cmd(&format!("CWD {full}")).await?.code == 250;
                    }
                    if e.meta.dir {
                        e.meta.size = 0;
                    }
                    out.push(e);
                }
                Ok(out)
            })
        })
        .await
    }
}
async fn read_all(io: &mut Box<dyn Io>, b: &mut Vec<u8>) -> Result<()> {
    let mut tmp = vec![0; 64 << 10];
    loop {
        match lim(io.read(&mut tmp)).await {
            Ok(0) => return Ok(()),
            Ok(n) => b.extend_from_slice(&tmp[..n]),
            // Wiele serwerów zrywa TLS bez pożegnania; koniec i tak potwierdza odpowiedź 226.
            Err(Error::Net(m)) if m.contains("close_notify") => return Ok(()),
            Err(e) => return Err(e),
        }
    }
}
/// 20261209182030[.123]
fn stamp(s: &str) -> Option<FileTime> {
    let g = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    Some(from_unix(time::unix(g(0, 4)?, g(4, 6)?, g(6, 8)?, g(8, 10)?, g(10, 12)?, g(12, 14)?), 0))
}
fn mlsd_line(l: &str) -> Option<(Entry, bool)> {
    let l = l.trim_end_matches(['\r', '\n']);
    let (facts, name) = l.split_once(' ').or_else(|| Some((l, "")))?;
    let mut m = Meta::default();
    let mut link = false;
    for f in facts.split(';') {
        let Some((k, v)) = f.split_once('=') else { continue };
        match &k.to_ascii_lowercase()[..] {
            "type" => {
                let v = v.to_ascii_lowercase();
                if v == "cdir" || v == "pdir" {
                    return None;
                }
                m.dir = v == "dir";
                link = v.contains("link");
            }
            "size" => m.size = v.parse().unwrap_or(0),
            "modify" => m.mtime = stamp(v).unwrap_or(0),
            _ => {}
        }
    }
    (!name.is_empty()).then(|| (Entry { name: name.into(), meta: m }, link))
}
fn list_line(l: &str) -> Option<(Entry, bool)> {
    let l = l.trim_end_matches(['\r', '\n']);
    // Kolejne pola wraz z resztą linii.
    let field = |s: &mut &str| -> Option<String> {
        let t = s.trim_start();
        let i = t.find(' ').unwrap_or(t.len());
        let f = t[..i].to_string();
        *s = &t[i..];
        (!f.is_empty()).then_some(f)
    };
    let mut s = l;
    let first = field(&mut s)?;
    if first.as_bytes()[0].is_ascii_digit() && first.contains('-') {
        // Styl DOS: 12-09-26  06:20PM  <DIR>  nazwa
        let d: Vec<i64> = first.split('-').filter_map(|x| x.parse().ok()).collect();
        let [a, b, c] = d[..] else { return None };
        let (y, mo, day) = if a > 31 { (a, b, c) } else { (if c < 70 { c + 2000 } else if c < 100 { c + 1900 } else { c }, a, b) };
        let t = field(&mut s)?;
        let pm = t.to_uppercase().ends_with("PM");
        let am = t.to_uppercase().ends_with("AM");
        let hm: Vec<i64> = t.trim_end_matches(|x: char| x.is_alphabetic()).split(':').filter_map(|x| x.parse().ok()).collect();
        let h = *hm.first()?;
        let h = if pm && h < 12 { h + 12 } else if am && h == 12 { 0 } else { h };
        let size = field(&mut s)?;
        let dir = size.eq_ignore_ascii_case("<dir>");
        let mtime = from_unix(time::unix(y, mo, day, h, *hm.get(1)?, 0), 0);
        let meta = Meta { dir, size: if dir { 0 } else { size.replace(',', "").parse().ok()? }, mtime };
        return Some((Entry { name: s.trim_start().into(), meta }, false));
    }
    let kind = first.chars().next()?;
    if first.len() < 10 || !"-dl".contains(kind) {
        return None;
    }
    // Liczba pól przed rozmiarem bywa różna: szukamy „rozmiar miesiąc dzień”.
    let (mut prev, mut cur) = (field(&mut s)?, field(&mut s)?);
    let mon = loop {
        if prev.bytes().all(|c| c.is_ascii_digit()) && cur.len() == 3 && time::month(&cur).is_some() {
            break time::month(&cur)?;
        }
        prev = std::mem::replace(&mut cur, field(&mut s)?);
    };
    let size: u64 = prev.parse().ok()?;
    let day: i64 = field(&mut s)?.parse().ok()?;
    let when = field(&mut s)?;
    let mtime = match when.split_once(':') {
        Some((h, m)) => {
            let n = to_unix(now());
            let y = time::civil(n).0;
            let mk = |y| Some(time::unix(y, mon, day, h.parse().ok()?, m.parse().ok()?, 0));
            let t = mk(y)?;
            if t > n + 86_400 { mk(y - 1)? } else { t }
        }
        None => time::unix(when.parse().ok()?, mon, day, 0, 0, 0),
    };
    let name = s.strip_prefix(' ').unwrap_or(s);
    let link = kind == 'l';
    let name = if link { name.split_once(" -> ").map_or(name, |x| x.0) } else { name };
    Some((Entry { name: name.into(), meta: Meta { dir: kind == 'd', size, mtime: from_unix(mtime, 0) } }, link))
}

#[async_trait]
impl Backend for Ftp {
    fn caps(&self) -> Caps {
        Caps { range_write: false, max_read: 4 << 20, read_parallel: 2, upload_parallel: 2 }
    }
    async fn connect(&self) -> Result<()> {
        self.run(|me, c| {
            Box::pin(async move {
                let p = me.p("");
                c.cmd(&format!("CWD {p}")).await?.need(2, &p).map(|_| ())
            })
        })
        .await
    }
    async fn list(&self, path: &str) -> Result<Vec<Entry>> {
        self.listing(path).await
    }
    async fn stat(&self, path: &str) -> Result<Meta> {
        if path.is_empty() {
            return Ok(Meta { dir: true, ..Default::default() });
        }
        if self.f().mlst {
            let p = self.p(path);
            return self
                .run(|_, c| {
                    Box::pin(async move {
                        let r = c.cmd(&format!("MLST {p}")).await?.need(2, &p)?;
                        let l = r.text.lines().find(|l| l.contains('=') && l.contains(';'));
                        // Typ „cdir” oznacza tu po prostu katalog.
                        let l = l.unwrap_or_default().trim_start().replace("type=cdir", "type=dir").replace("Type=cdir", "type=dir");
                        mlsd_line(&l).map(|x| x.0.meta).ok_or_else(|| Error::NotFound(p))
                    })
                })
                .await;
        }
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        let v = self.listing(dir).await?;
        v.into_iter().find(|e| e.name == name).map(|e| e.meta).ok_or_else(|| Error::NotFound(path.into()))
    }
    async fn read(&self, path: &str, off: u64, len: u64) -> Result<Bytes> {
        let p = self.p(path);
        let _permit = self.permits.acquire().await.map_err(|_| late())?;
        let mut c = self.get(Some((&p, off))).await?;
        let mut s = match c.stream.take() {
            Some(s) => s,
            None => {
                let r = self.open(&mut c, &format!("RETR {p}"), off, &p).await;
                match r {
                    Ok(io) => Stream { path: p.clone(), pos: off, io },
                    Err(e) => {
                        if !e.transient() {
                            self.give(c);
                        }
                        return Err(e);
                    }
                }
            }
        };
        let mut skip = off - s.pos;
        let mut out: Vec<u8> = Vec::with_capacity(len as usize);
        let mut tmp = vec![0; 128 << 10];
        while (out.len() as u64) < len {
            let max = (skip + len - out.len() as u64).min(tmp.len() as u64) as usize;
            let n = match lim(s.io.read(&mut tmp[..max])).await {
                Ok(n) => n,
                Err(Error::Net(m)) if m.contains("close_notify") => 0,
                Err(e) => return Err(e),
            };
            if n == 0 {
                drop(s);
                c.reply().await?.need(2, &p)?;
                self.give(c);
                return Ok(out.into());
            }
            s.pos += n as u64;
            let k = skip.min(n as u64);
            skip -= k;
            out.extend_from_slice(&tmp[k as usize..n]);
        }
        c.stream = Some(s);
        self.give(c);
        Ok(out.into())
    }
    async fn put(&self, path: &str, src: &Source) -> Result<Meta> {
        let p = self.p(path);
        self.forget(&p);
        let (q, s) = (p.clone(), src.clone());
        self.run(|me, c| {
            Box::pin(async move {
                let mut io = me.open(c, &format!("STOR {q}"), 0, &q).await?;
                let mut o = 0;
                while o < s.size {
                    let b = s.read_at(o, 256 << 10)?;
                    if b.is_empty() {
                        return Err(Error::Net("plik skrócono w trakcie wysyłki".into()));
                    }
                    if let Err(e) = lim(io.write_all(&b)).await {
                        // Serwer zwykle wyjaśnia, czemu przerwał (np. brak miejsca).
                        drop(io);
                        return match timeout(Duration::from_secs(2), c.reply()).await {
                            Ok(Ok(r)) if r.code >= 400 => Err(r.err(&q)),
                            _ => Err(e),
                        };
                    }
                    o += b.len() as u64;
                    (s.progress)(b.len() as u64);
                }
                lim(io.flush()).await?;
                let _ = lim(io.shutdown()).await;
                drop(io);
                c.reply().await?.need(2, &q)?;
                if me.f().mfmt {
                    let (y, mo, d, h, mi, se) = time::civil(to_unix(s.mtime));
                    let _ = c.cmd(&format!("MFMT {y:04}{mo:02}{d:02}{h:02}{mi:02}{se:02} {q}")).await?;
                }
                Ok(())
            })
        })
        .await?;
        let m = self.stat(path).await?;
        if m.size != src.size {
            return Err(Error::Net("serwer zapisał niepełny plik".into()));
        }
        Ok(m)
    }
    async fn mkdir(&self, path: &str) -> Result<()> {
        match self.simple(format!("MKD {}", self.p(path)), path).await {
            Err(e) if !e.transient() && self.stat(path).await.is_ok() => {
                let _ = e;
                Err(Error::Exists(path.into()))
            }
            r => r,
        }
    }
    async fn remove_file(&self, path: &str) -> Result<()> {
        let p = self.p(path);
        self.forget(&p);
        self.simple(format!("DELE {p}"), path).await
    }
    async fn remove_dir(&self, path: &str) -> Result<()> {
        // Część serwerów kasuje katalog razem z zawartością, więc sprawdzamy sami.
        if !self.listing(path).await?.is_empty() {
            return Err(Error::NotEmpty);
        }
        // Serwery odmawiają usunięcia katalogu bieżącego.
        let (up, p) = (self.p(""), self.p(path));
        let name = path.to_string();
        self.run(|_, c| {
            Box::pin(async move {
                c.cmd(&format!("CWD {up}")).await?;
                c.cmd(&format!("RMD {p}")).await?.need(2, &name).map(|_| ())
            })
        })
        .await
    }
    async fn rename(&self, from: &str, to: &str, _dir: bool, replace: bool) -> Result<()> {
        let (a, b) = (self.p(from), self.p(to));
        self.forget(&a);
        self.forget(&b);
        let old = match self.stat(to).await {
            Ok(_) => true,
            Err(Error::NotFound(_)) => false,
            Err(e) => return Err(e),
        };
        if old && !replace {
            return Err(Error::Exists(to.into()));
        }
        let name = from.to_string();
        self.run(|_, c| {
            Box::pin(async move {
                for attempt in 0..2 {
                    c.cmd(&format!("RNFR {a}")).await?.need(3, &name)?;
                    let r = c.cmd(&format!("RNTO {b}")).await?;
                    if r.code / 100 == 2 {
                        return Ok(());
                    }
                    if attempt == 1 || !old {
                        return Err(r.err(&name));
                    }
                    // Serwer nie zastępuje istniejących plików.
                    c.cmd(&format!("DELE {b}")).await?.need(2, &b)?;
                }
                Ok(())
            })
        })
        .await
    }
    async fn set_mtime(&self, path: &str, t: FileTime) -> Result<()> {
        if !self.f().mfmt {
            return Ok(());
        }
        let (y, mo, d, h, mi, s) = time::civil(to_unix(t));
        self.simple(format!("MFMT {y:04}{mo:02}{d:02}{h:02}{mi:02}{s:02} {}", self.p(path)), path).await
    }
    async fn close(&self) {
        let v = std::mem::take(&mut *self.idle.lock());
        for mut c in v {
            if c.stream.is_none() {
                let _ = timeout(Duration::from_secs(1), c.cmd("QUIT")).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lists() {
        let (e, l) = list_line("drwxr-xr-x   2 u  g    4096 Dec  9  2025 moje pliki").unwrap();
        assert!(e.meta.dir && !l && e.name == "moje pliki");
        let (e, _) = list_line("-rw-r--r-- 1 1000 1000 1234 Jan  5 12:30  spacja").unwrap();
        assert_eq!((e.name.as_str(), e.meta.size), (" spacja", 1234));
        let (e, l) = list_line("lrwxrwxrwx 1 u g 7 Dec 9 2025 a -> b").unwrap();
        assert!(l && e.name == "a");
        let (e, _) = list_line("12-09-26  06:20PM       <DIR>          Kat alog").unwrap();
        assert!(e.meta.dir && e.name == "Kat alog" && to_unix(e.meta.mtime) == 1_796_840_400);
        let (e, _) = list_line("12-09-26  06:20PM             1,234 x.txt").unwrap();
        assert_eq!(e.meta.size, 1234);
        assert!(list_line("total 12").is_none());
        let (e, _) = mlsd_line("type=file;size=5;modify=20261209182030; a b.txt").unwrap();
        assert_eq!((e.name.as_str(), e.meta.size, to_unix(e.meta.mtime)), ("a b.txt", 5, 1_796_840_430));
        assert!(mlsd_line("type=cdir;modify=20261209182030; .").is_none());
    }
}
