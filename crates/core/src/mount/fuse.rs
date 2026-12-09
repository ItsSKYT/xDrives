//! System plików FUSE: tłumaczy żądania jądra Linuksa na operacje `Volume`.
use crate::backend::{from_unix, Entry, FileTime, Meta};
use crate::vfs::names::{join, name, parent, to_local, to_remote, under};
use crate::vfs::{Node, Volume};
use crate::{Error, Result};
use fuser::*;
use libc::c_int;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::runtime::Handle as Rt;

/// Tak długo jądro może ufać nazwom i atrybutom.
const TTL: Duration = Duration::from_secs(1);
const ROOT: u64 = 1;

fn errno(e: &Error) -> c_int {
    match e {
        Error::NotFound(_) | Error::PathNotFound(_) => libc::ENOENT,
        Error::Exists(_) => libc::EEXIST,
        Error::Denied(_) | Error::Auth(_) | Error::HostKey(_) => libc::EACCES,
        Error::NotEmpty => libc::ENOTEMPTY,
        Error::NotDir => libc::ENOTDIR,
        Error::IsDir => libc::EISDIR,
        Error::NoSpace => libc::ENOSPC,
        Error::Unsupported => libc::EOPNOTSUPP,
        Error::Net(_) | Error::Other(_) => libc::EIO,
    }
}
fn to_sys(t: FileTime) -> SystemTime {
    UNIX_EPOCH + Duration::from_nanos(t.saturating_sub(from_unix(0, 0)).saturating_mul(100))
}
fn from_sys(t: SystemTime) -> FileTime {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    from_unix(d.as_secs() as i64, d.subsec_nanos())
}

/// Numery i-węzłów.
struct Table {
    paths: HashMap<u64, (String, u64)>,
    inos: HashMap<String, u64>,
    next: u64,
}
impl Table {
    fn ino(&mut self, p: &str, lookups: u64) -> u64 {
        if p.is_empty() {
            return ROOT;
        }
        let i = match self.inos.get(p) {
            Some(i) => *i,
            None => {
                self.next += 1;
                self.inos.insert(p.into(), self.next);
                self.paths.insert(self.next, (p.into(), 0));
                self.next
            }
        };
        if let Some(e) = self.paths.get_mut(&i) {
            e.1 += lookups;
        }
        i
    }
    fn drop_path(&mut self, p: &str) {
        if let Some(i) = self.inos.remove(p) {
            self.paths.remove(&i);
        }
    }
    fn forget(&mut self, i: u64, n: u64) {
        if let Some(e) = self.paths.get_mut(&i) {
            e.1 = e.1.saturating_sub(n);
            if e.1 == 0 {
                let p = std::mem::take(&mut e.0);
                self.paths.remove(&i);
                if self.inos.get(&p) == Some(&i) {
                    self.inos.remove(&p);
                }
            }
        }
    }
    fn rename(&mut self, from: &str, to: &str) {
        self.drop_path(to);
        let keys: Vec<String> = self.inos.keys().filter(|k| under(k, from)).cloned().collect();
        for k in keys {
            let Some(i) = self.inos.remove(&k) else { continue };
            let np = format!("{to}{}", &k[from.len()..]);
            if let Some(e) = self.paths.get_mut(&i) {
                e.0 = np.clone();
            }
            self.inos.insert(np, i);
        }
    }
}

enum Fh {
    /// Plik, czy do zapisu, numer i-węzła.
    File(Arc<Node>, bool, u64),
    Dir(u64, Vec<Entry>),
}
struct In {
    vol: Arc<Volume>,
    rt: Rt,
    t: Mutex<Table>,
    fhs: Mutex<HashMap<u64, Arc<Fh>>>,
    /// Pliki skasowane, które ktoś ma jeszcze otwarte: znikną z serwera po zamknięciu.
    gone: Mutex<HashSet<String>>,
    next: AtomicU64,
    /// Zmiany struktury idą po kolei.
    ops: tokio::sync::Mutex<()>,
    uid: u32,
    gid: u32,
    born: SystemTime,
}
type R<T> = std::result::Result<T, c_int>;
fn e<T>(r: Result<T>) -> R<T> {
    r.map_err(|x| {
        if matches!(x, Error::Net(_) | Error::Other(_)) {
            tracing::warn!("dysk: {x}");
        }
        errno(&x)
    })
}

impl In {
    fn path(&self, i: u64) -> R<String> {
        if i == ROOT {
            return Ok(String::new());
        }
        self.t.lock().paths.get(&i).map(|p| p.0.clone()).ok_or(libc::ESTALE)
    }
    fn child(&self, parent: u64, n: &OsStr) -> R<String> {
        let n = n.to_str().ok_or(libc::EILSEQ)?;
        if n.len() > 255 {
            return Err(libc::ENAMETOOLONG);
        }
        Ok(join(&self.path(parent)?, &to_local(n)))
    }
    fn fh(&self, f: Fh) -> u64 {
        let i = self.next.fetch_add(1, SeqCst);
        self.fhs.lock().insert(i, Arc::new(f));
        i
    }
    fn file(&self, fh: u64) -> R<(Arc<Node>, bool)> {
        match self.fhs.lock().get(&fh).map(|f| f.clone()).as_deref() {
            Some(Fh::File(n, w, _)) => Ok((n.clone(), *w)),
            _ => Err(libc::EBADF),
        }
    }
    fn is_open(&self, p: &str) -> bool {
        self.fhs.lock().values().any(|f| matches!(&**f, Fh::File(n, ..) if n.path() == p))
    }
    fn attr(&self, ino: u64, m: &Meta) -> FileAttr {
        let t = if m.mtime == 0 { self.born } else { to_sys(m.mtime) };
        let perm = if m.dir { 0o755 } else { 0o644 };
        FileAttr {
            ino,
            size: if m.dir { 4096 } else { m.size },
            blocks: m.size.div_ceil(512),
            atime: t,
            mtime: t,
            ctime: t,
            crtime: t,
            kind: if m.dir { FileType::Directory } else { FileType::RegularFile },
            perm: if self.vol.opt.readonly { perm & 0o555 } else { perm },
            nlink: if m.dir { 2 } else { 1 },
            uid: self.uid,
            gid: self.gid,
            rdev: 0,
            blksize: 1 << 17,
            flags: 0,
        }
    }
    async fn meta(&self, p: &str) -> R<Meta> {
        Ok(e(self.vol.resolve(p).await)?.1)
    }
    async fn lookup(&self, p: &str) -> R<FileAttr> {
        if self.gone.lock().contains(p) {
            return Err(libc::ENOENT);
        }
        let m = self.meta(p).await?;
        let i = self.t.lock().ino(p, 1);
        Ok(self.attr(i, &m))
    }
    async fn getattr(&self, ino: u64, fh: Option<u64>) -> R<FileAttr> {
        // Jądro nie zawsze podaje uchwyt, a otwarty plik może już nie mieć nazwy.
        let open = || {
            let g = self.fhs.lock();
            g.values().find_map(|f| match &**f {
                Fh::File(n, w, i) if *i == ino => Some((n.clone(), *w)),
                _ => None,
            })
        };
        if let Some((n, _)) = fh.and_then(|f| self.file(f).ok()).or_else(open) {
            let (size, mtime) = n.size_mtime();
            return Ok(self.attr(ino, &Meta { dir: false, size, mtime }));
        }
        let m = self.meta(&self.path(ino)?).await?;
        Ok(self.attr(ino, &m))
    }
    async fn setattr(&self, ino: u64, size: Option<u64>, mtime: Option<FileTime>, fh: Option<u64>) -> R<FileAttr> {
        let p = self.path(ino)?;
        if let Some(s) = size {
            match fh.map(|f| self.file(f)) {
                Some(Ok((n, true))) => e(n.set_size(s))?,
                _ => {
                    let m = self.meta(&p).await?;
                    if m.dir {
                        return Err(libc::EISDIR);
                    }
                    let n = e(self.vol.open_node(&p, m, true))?;
                    let r = n.set_size(s);
                    self.vol.close(&n, true);
                    e(r)?;
                }
            }
        }
        if let Some(t) = mtime {
            if !self.meta(&p).await?.dir {
                e(self.vol.set_mtime(&p, t).await)?;
            }
        }
        self.getattr(ino, fh).await
    }
    async fn entries(&self, p: &str) -> R<Vec<Entry>> {
        let mut v = e(self.vol.list(p).await)?;
        let g = self.gone.lock();
        if !g.is_empty() {
            v.retain(|x| !g.contains(&join(p, &x.name)));
        }
        Ok(v)
    }
    /// Kasuje naprawdę plik, który czekał na zamknięcie.
    async fn purge(&self, p: &str) -> R<()> {
        if self.gone.lock().remove(p) {
            // Numer i-węzła należy do kasowanego pliku; nowy pod tą nazwą dostanie własny.
            self.t.lock().drop_path(p);
            e(self.vol.remove_file(p).await)?;
        }
        Ok(())
    }
    async fn open(&self, ino: u64, flags: i32) -> R<u64> {
        let p = self.path(ino)?;
        let m = self.meta(&p).await?;
        if m.dir {
            return Err(libc::EISDIR);
        }
        let write = flags & libc::O_ACCMODE != libc::O_RDONLY;
        let n = e(self.vol.open_node(&p, m, write))?;
        Ok(self.fh(Fh::File(n, write, ino)))
    }
    async fn create(&self, p: &str, flags: i32) -> R<(FileAttr, u64)> {
        let _g = self.ops.lock().await;
        self.purge(p).await?;
        let n = match self.vol.resolve(p).await {
            Ok((_, m)) if m.dir => return Err(libc::EISDIR),
            Ok(_) if flags & libc::O_EXCL != 0 => return Err(libc::EEXIST),
            Ok((p, m)) => {
                let n = e(self.vol.open_node(&p, m, true))?;
                if flags & libc::O_TRUNC != 0 {
                    if let Err(x) = n.set_size(0) {
                        self.vol.close(&n, true);
                        return e(Err(x));
                    }
                }
                n
            }
            Err(Error::NotFound(_)) => e(self.vol.create_node(p))?,
            Err(x) => return e(Err(x)),
        };
        let (size, mtime) = n.size_mtime();
        let i = self.t.lock().ino(p, 1);
        Ok((self.attr(i, &Meta { dir: false, size, mtime }), self.fh(Fh::File(n, true, i))))
    }
    async fn release(&self, fh: u64) -> R<()> {
        let Some(f) = self.fhs.lock().remove(&fh) else { return Ok(()) };
        if let Fh::File(n, w, _) = &*f {
            self.vol.close(n, *w);
            let p = n.path();
            if self.gone.lock().contains(&p) && !self.is_open(&p) {
                let _g = self.ops.lock().await;
                // W międzyczasie ktoś mógł go znów otworzyć.
                if !self.is_open(&p) {
                    self.purge(&p).await?;
                }
            }
        }
        Ok(())
    }
    async fn mkdir(&self, p: &str) -> R<FileAttr> {
        let _g = self.ops.lock().await;
        self.purge(p).await?;
        if self.vol.resolve(p).await.is_ok() {
            return Err(libc::EEXIST);
        }
        e(self.vol.mkdir(p).await)?;
        let i = self.t.lock().ino(p, 1);
        Ok(self.attr(i, &self.meta(p).await?))
    }
    async fn unlink(&self, p: &str) -> R<()> {
        let _g = self.ops.lock().await;
        if self.gone.lock().contains(p) {
            return Err(libc::ENOENT);
        }
        if self.meta(p).await?.dir {
            return Err(libc::EISDIR);
        }
        if self.vol.opt.readonly {
            return Err(libc::EROFS);
        }
        if self.is_open(p) {
            self.gone.lock().insert(p.into());
            return Ok(());
        }
        e(self.vol.remove_file(p).await)?;
        self.t.lock().drop_path(p);
        Ok(())
    }
    /// Usuwa katalog; niepustego nie rusza.
    async fn remove_dir(&self, p: &str) -> R<()> {
        if !self.entries(p).await?.is_empty() {
            return Err(libc::ENOTEMPTY);
        }
        let left: Vec<String> = self.gone.lock().iter().filter(|g| parent(g) == p).cloned().collect();
        for g in left {
            self.purge(&g).await?;
        }
        e(self.vol.remove_dir(p).await)?;
        self.t.lock().drop_path(p);
        Ok(())
    }
    async fn rmdir(&self, p: &str) -> R<()> {
        let _g = self.ops.lock().await;
        if !self.meta(p).await?.dir {
            return Err(libc::ENOTDIR);
        }
        self.remove_dir(p).await
    }
    async fn rename(&self, from: &str, to: &str, flags: u32) -> R<()> {
        if flags & !1 != 0 {
            return Err(libc::EINVAL);
        }
        let _g = self.ops.lock().await;
        if from == to {
            return Ok(());
        }
        if self.gone.lock().contains(from) {
            return Err(libc::ENOENT);
        }
        let dir = self.meta(from).await?.dir;
        if dir && under(to, from) {
            return Err(libc::EINVAL);
        }
        self.purge(to).await?;
        let mut replace = false;
        match self.vol.resolve(to).await {
            Ok(_) if flags & 1 != 0 => return Err(libc::EEXIST),
            Ok((_, m)) if m.dir && !dir => return Err(libc::EISDIR),
            Ok((_, m)) if !m.dir && dir => return Err(libc::ENOTDIR),
            Ok((_, m)) if m.dir => self.remove_dir(to).await?,
            Ok(_) => replace = true,
            Err(Error::NotFound(_)) => {}
            Err(x) => return e(Err(x)),
        }
        e(self.vol.rename(from, to, dir, replace).await)?;
        self.t.lock().rename(from, to);
        // Skasowane, ale wciąż otwarte pliki przenoszą się razem z katalogiem.
        let mut g = self.gone.lock();
        let moved: Vec<String> = g.iter().filter(|x| under(x, from)).cloned().collect();
        for x in moved {
            g.remove(&x);
            g.insert(format!("{to}{}", &x[from.len()..]));
        }
        Ok(())
    }
}

pub struct Fs(Arc<In>);
impl Fs {
    pub fn new(vol: Arc<Volume>, rt: Rt, uid: u32, gid: u32) -> Self {
        Self(Arc::new(In {
            vol,
            rt,
            t: Mutex::new(Table { paths: HashMap::new(), inos: HashMap::new(), next: ROOT }),
            fhs: Mutex::default(),
            gone: Mutex::default(),
            next: AtomicU64::new(1),
            ops: Default::default(),
            uid,
            gid,
            born: SystemTime::now(),
        }))
    }
    fn go<F: Future<Output = ()> + Send + 'static>(&self, f: impl FnOnce(Arc<In>) -> F) {
        self.0.rt.spawn(f(self.0.clone()));
    }
}
/// Odpowiada wynikiem albo kodem błędu.
macro_rules! reply {
    ($r:expr, $o:ident, |$v:pat_param| $ok:expr) => {
        match $r {
            Ok($v) => $ok,
            Err(c) => $o.error(c),
        }
    };
}

impl Filesystem for Fs {
    fn init(&mut self, _: &Request<'_>, c: &mut KernelConfig) -> std::result::Result<(), c_int> {
        // Gdy jądro ma mniejszy limit, podaje go i bierzemy największy dozwolony.
        let _ = c.set_max_write(1 << 20).or_else(|m| c.set_max_write(m));
        let _ = c.set_max_readahead(4 << 20).or_else(|m| c.set_max_readahead(m));
        let _ = c.set_max_background(64);
        let _ = c.add_capabilities(consts::FUSE_PARALLEL_DIROPS);
        Ok(())
    }
    fn lookup(&mut self, _: &Request<'_>, parent: u64, n: &OsStr, o: ReplyEntry) {
        let p = self.0.child(parent, n);
        self.go(|s| async move {
            let r = async { s.lookup(&p?).await }.await;
            reply!(r, o, |a| o.entry(&TTL, &a, 0))
        });
    }
    fn forget(&mut self, _: &Request<'_>, ino: u64, n: u64) {
        self.0.t.lock().forget(ino, n);
    }
    fn getattr(&mut self, _: &Request<'_>, ino: u64, fh: Option<u64>, o: ReplyAttr) {
        self.go(|s| async move { reply!(s.getattr(ino, fh).await, o, |a| o.attr(&TTL, &a)) });
    }
    fn setattr(
        &mut self, _: &Request<'_>, ino: u64, _mode: Option<u32>, _uid: Option<u32>, _gid: Option<u32>, size: Option<u64>,
        _atime: Option<TimeOrNow>, mtime: Option<TimeOrNow>, _ctime: Option<SystemTime>, fh: Option<u64>,
        _crtime: Option<SystemTime>, _chgtime: Option<SystemTime>, _bkuptime: Option<SystemTime>, _flags: Option<u32>,
        o: ReplyAttr,
    ) {
        // Uprawnień ani właściciela zdalne dyski nie zapisują; nie jest to błąd, żeby kopiowanie działało.
        let t = mtime.map(|t| match t {
            TimeOrNow::SpecificTime(t) => from_sys(t),
            TimeOrNow::Now => crate::backend::now(),
        });
        self.go(|s| async move { reply!(s.setattr(ino, size, t, fh).await, o, |a| o.attr(&TTL, &a)) });
    }
    fn mkdir(&mut self, _: &Request<'_>, parent: u64, n: &OsStr, _mode: u32, _umask: u32, o: ReplyEntry) {
        let p = self.0.child(parent, n);
        self.go(|s| async move {
            let r = async { s.mkdir(&p?).await }.await;
            reply!(r, o, |a| o.entry(&TTL, &a, 0))
        });
    }
    fn unlink(&mut self, _: &Request<'_>, parent: u64, n: &OsStr, o: ReplyEmpty) {
        let p = self.0.child(parent, n);
        self.go(|s| async move {
            let r = async { s.unlink(&p?).await }.await;
            reply!(r, o, |()| o.ok())
        });
    }
    fn rmdir(&mut self, _: &Request<'_>, parent: u64, n: &OsStr, o: ReplyEmpty) {
        let p = self.0.child(parent, n);
        self.go(|s| async move {
            let r = async { s.rmdir(&p?).await }.await;
            reply!(r, o, |()| o.ok())
        });
    }
    fn rename(&mut self, _: &Request<'_>, parent: u64, n: &OsStr, np: u64, nn: &OsStr, flags: u32, o: ReplyEmpty) {
        let (a, b) = (self.0.child(parent, n), self.0.child(np, nn));
        self.go(|s| async move {
            let r = async { s.rename(&a?, &b?, flags).await }.await;
            reply!(r, o, |()| o.ok())
        });
    }
    fn open(&mut self, _: &Request<'_>, ino: u64, flags: i32, o: ReplyOpen) {
        self.go(|s| async move { reply!(s.open(ino, flags).await, o, |f| o.opened(f, 0)) });
    }
    fn create(&mut self, _: &Request<'_>, parent: u64, n: &OsStr, _mode: u32, _umask: u32, flags: i32, o: ReplyCreate) {
        let p = self.0.child(parent, n);
        self.go(|s| async move {
            let r = async { s.create(&p?, flags).await }.await;
            reply!(r, o, |(a, f)| o.created(&TTL, &a, 0, f, 0))
        });
    }
    fn read(
        &mut self, _: &Request<'_>, _ino: u64, fh: u64, off: i64, size: u32, _flags: i32, _lock: Option<u64>, o: ReplyData,
    ) {
        let f = self.0.file(fh);
        self.go(|s| async move {
            let r = async { e(s.vol.read(&f?.0, off as u64, size as usize).await) }.await;
            reply!(r, o, |b| o.data(&b))
        });
    }
    fn write(
        &mut self, _: &Request<'_>, _ino: u64, fh: u64, off: i64, data: &[u8], _wf: u32, _flags: i32, _lock: Option<u64>,
        o: ReplyWrite,
    ) {
        // Zapis trafia tylko do lokalnego cache, więc nie ma na co czekać.
        let r = self.0.file(fh).and_then(|(n, w)| if w { e(n.write(off as u64, data)) } else { Err(libc::EBADF) });
        reply!(r, o, |()| o.written(data.len() as u32))
    }
    fn flush(&mut self, _: &Request<'_>, _ino: u64, fh: u64, _lock: u64, o: ReplyEmpty) {
        // `close` programu nie czeka na `release`, więc stan pliku utrwalamy już tutaj.
        match self.0.file(fh).and_then(|(n, w)| if w { e(n.checkpoint()) } else { Ok(()) }) {
            Ok(()) => o.ok(),
            Err(c) => o.error(c),
        }
    }
    fn fsync(&mut self, _: &Request<'_>, _ino: u64, fh: u64, _data: bool, o: ReplyEmpty) {
        let f = self.0.file(fh);
        self.0.rt.spawn_blocking(move || {
            let r = f.and_then(|(n, _)| e(n.sync()));
            reply!(r, o, |()| o.ok())
        });
    }
    fn release(&mut self, _: &Request<'_>, _ino: u64, fh: u64, _flags: i32, _lock: Option<u64>, _flush: bool, o: ReplyEmpty) {
        self.go(|s| async move { reply!(s.release(fh).await, o, |()| o.ok()) });
    }
    fn opendir(&mut self, _: &Request<'_>, ino: u64, _flags: i32, o: ReplyOpen) {
        self.go(|s| async move {
            let r = async {
                let p = s.path(ino)?;
                let v = s.entries(&p).await?;
                let up = s.t.lock().ino(parent(&p), 0);
                Ok(s.fh(Fh::Dir(up, v)))
            }
            .await;
            reply!(r, o, |f| o.opened(f, 0))
        });
    }
    fn readdir(&mut self, _: &Request<'_>, ino: u64, fh: u64, off: i64, mut o: ReplyDirectory) {
        let f = self.0.fhs.lock().get(&fh).cloned();
        let (Some(f), Ok(p)) = (f, self.0.path(ino)) else { return o.error(libc::EBADF) };
        let Fh::Dir(up, v) = &*f else { return o.error(libc::ENOTDIR) };
        for i in off as usize.. {
            let next = i as i64 + 1;
            let full = match i {
                0 => o.add(ino, next, FileType::Directory, "."),
                1 => o.add(*up, next, FileType::Directory, ".."),
                _ => {
                    let Some(x) = v.get(i - 2) else { break };
                    let n = self.0.t.lock().ino(&join(&p, &x.name), 0);
                    let k = if x.meta.dir { FileType::Directory } else { FileType::RegularFile };
                    o.add(n, next, k, to_remote(name(&x.name)))
                }
            };
            if full {
                break;
            }
        }
        o.ok();
    }
    fn releasedir(&mut self, _: &Request<'_>, _ino: u64, fh: u64, _flags: i32, o: ReplyEmpty) {
        self.0.fhs.lock().remove(&fh);
        o.ok();
    }
    fn fsyncdir(&mut self, _: &Request<'_>, _ino: u64, _fh: u64, _data: bool, o: ReplyEmpty) {
        o.ok();
    }
    fn statfs(&mut self, _: &Request<'_>, _ino: u64, o: ReplyStatfs) {
        self.go(|s| async move {
            let (total, free) = s.vol.space().await;
            o.statfs(total / 4096, free / 4096, free / 4096, 0, 0, 4096, 255, 4096);
        });
    }
}
