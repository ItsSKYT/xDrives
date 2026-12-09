//! Silnik dysku: cache katalogów, cache treści z odczytem wyprzedzającym i zapis w tle.
mod io;
pub mod local;
pub mod names;
pub mod node;
pub mod ranges;

use crate::backend::{now, Backend, Caps, Entry, Meta};
use crate::{Error, Result};
use names::*;
pub use node::Node;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, watch, Semaphore};

/// Tak długo lista katalogu uchodzi za aktualną przy wyszukiwaniu nazw.
const FRESH: Duration = Duration::from_secs(10);
/// Starsza niż FRESH, ale młodsza niż STALE: używamy od razu i odświeżamy w tle.
const STALE: Duration = Duration::from_secs(180);
/// Świeżość wymagana, by uznać, że pliku nie ma.
const NEG_FRESH: Duration = Duration::from_secs(4);
/// Świeżość wymagana, gdy ktoś jawnie listuje katalog.
const LIST_FRESH: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Added = 1,
    Removed = 2,
    Modified = 3,
    RenamedOld = 4,
    RenamedNew = 5,
}
#[derive(Debug, Clone)]
pub struct Event {
    pub path: String,
    pub act: Act,
    pub dir: bool,
    /// Zmiana przyszła z serwera, a nie z tego komputera.
    pub remote: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Link {
    Online,
    Retrying(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Transfer {
    pub name: String,
    pub done: u64,
    pub total: u64,
    pub active: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Options {
    pub cache_dir: PathBuf,
    pub cache_limit: u64,
    pub readonly: bool,
    /// Rozróżniaj wielkość liter w nazwach (Linux).
    pub exact: bool,
}

#[derive(Default)]
pub(crate) struct DirData {
    at: Option<Instant>,
    items: HashMap<String, Meta>,
    lower: HashMap<String, String>,
    /// Zmiany zrobione w trakcie pobierania listy z serwera, która może ich jeszcze nie znać.
    log: Option<Vec<(String, Option<Meta>)>>,
}
impl DirData {
    fn put(&mut self, n: &str, m: Meta) {
        if let Some(l) = &mut self.log {
            l.push((n.into(), Some(m)));
        }
        self.items.insert(n.into(), m);
        self.lower.insert(n.to_lowercase(), n.into());
    }
    fn del(&mut self, n: &str) -> Option<Meta> {
        if let Some(l) = &mut self.log {
            l.push((n.into(), None));
        }
        let m = self.items.remove(n);
        let l = n.to_lowercase();
        if self.lower.get(&l).is_some_and(|x| x == n) {
            self.lower.remove(&l);
            if m.is_some() && self.items.len() != self.lower.len() {
                // Serwer rozróżnia wielkość liter: mógł zostać inny wariant nazwy.
                if let Some(o) = self.items.keys().find(|k| k.to_lowercase() == l).cloned() {
                    self.lower.insert(l, o);
                }
            }
        }
        m
    }
    fn find(&self, n: &str, exact: bool) -> Option<(String, Meta)> {
        if let Some(m) = self.items.get(n) {
            return Some((n.into(), *m));
        }
        if exact {
            return None;
        }
        let k = self.lower.get(&n.to_lowercase())?;
        Some((k.clone(), *self.items.get(k)?))
    }
}
#[derive(Default)]
pub(crate) struct Dir {
    d: Mutex<DirData>,
    load: tokio::sync::Mutex<()>,
    refreshing: AtomicBool,
    /// Ile ms trwało ostatnie pobranie listy.
    cost: AtomicU64,
}

type Space = Option<(u64, u64)>;

pub struct Volume {
    me: Weak<Volume>,
    be: Arc<dyn Backend>,
    pub caps: Caps,
    pub opt: Options,
    dirs: Mutex<HashMap<String, Arc<Dir>>>,
    watched: Mutex<HashMap<String, u32>>,
    nodes: Mutex<HashMap<String, Arc<Node>>>,
    fetches: Arc<Semaphore>,
    uploads: Arc<Semaphore>,
    ops: tokio::sync::Mutex<()>,
    pub events: broadcast::Sender<Event>,
    link: Mutex<Link>,
    space: Mutex<(Option<Instant>, Space)>,
    pub down: AtomicU64,
    pub up: AtomicU64,
    /// Pliki zapisane pod nową nazwą, bo zmieniły się też na serwerze.
    pub conflicts: Mutex<Vec<String>>,
    stopped: watch::Sender<bool>,
}

impl Volume {
    /// Łączy się z serwerem i wczytuje cache z dysku, w tym niewysłane zmiany.
    pub async fn open(be: Arc<dyn Backend>, opt: Options) -> Result<Arc<Self>> {
        be.connect().await?;
        std::fs::create_dir_all(&opt.cache_dir)?;
        let caps = be.caps();
        let v = Arc::new_cyclic(|me| Volume {
            me: me.clone(),
            be,
            caps,
            opt,
            dirs: Mutex::default(),
            watched: Mutex::default(),
            nodes: Mutex::default(),
            fetches: Arc::new(Semaphore::new(caps.read_parallel.max(2))),
            uploads: Arc::new(Semaphore::new(caps.upload_parallel.max(1))),
            ops: Default::default(),
            events: broadcast::channel(4096).0,
            link: Mutex::new(Link::Online),
            space: Mutex::new((None, None)),
            down: AtomicU64::new(0),
            up: AtomicU64::new(0),
            conflicts: Mutex::default(),
            stopped: watch::channel(false).0,
        });
        // Pierwsze listowanie od razu wykrywa zły katalog zdalny.
        v.dir("", Duration::ZERO).await?;
        v.load_cache();
        let w = v.me.clone();
        let mut stop = v.stopped.subscribe();
        tokio::spawn(async move {
            let mut n = 0u32;
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                    _ = stop.changed() => break,
                }
                let Some(v) = w.upgrade() else { break };
                n += 1;
                v.tick(n);
            }
        });
        Ok(v)
    }

    // ---- stan dla interfejsu ----

    pub fn link(&self) -> Link {
        self.link.lock().clone()
    }
    pub fn transfers(&self) -> Vec<Transfer> {
        let mut t: Vec<_> = self
            .all_nodes()
            .iter()
            .filter_map(|n| {
                let s = n.s.lock();
                s.dirty().then(|| Transfer {
                    name: name(&s.path).into(),
                    done: n.sent.load(Relaxed).min(s.size),
                    total: s.size,
                    active: s.uploading,
                    error: s.error.clone(),
                })
            })
            .collect();
        t.sort_by(|a, b| b.active.cmp(&a.active).then_with(|| a.name.cmp(&b.name)));
        t
    }
    pub fn pending(&self) -> usize {
        self.all_nodes().iter().filter(|n| n.s.lock().dirty()).count()
    }
    fn all_nodes(&self) -> Vec<Arc<Node>> {
        self.nodes.lock().values().cloned().collect()
    }
    fn node(&self, p: &str) -> Option<Arc<Node>> {
        self.nodes.lock().get(p).cloned()
    }
    fn set_link(&self, l: Link) {
        *self.link.lock() = l;
    }

    /// Ponawia błędy sieci.
    async fn retry<T, F, Fut>(&self, f: F) -> Result<T>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        self.retry_in(30, f).await
    }
    async fn retry_in<T, F, Fut>(&self, secs: u64, f: F) -> Result<T>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let mut n = 0u32;
        loop {
            let r = match tokio::time::timeout(Duration::from_secs(secs), f()).await {
                Ok(r) => r,
                Err(_) => Err(Error::Net("serwer nie odpowiada".into())),
            };
            match r {
                Err(e) if e.transient() => {
                    self.set_link(Link::Retrying(e.to_string()));
                    if n >= 4 || *self.stopped.borrow() {
                        return Err(e);
                    }
                    tokio::time::sleep(Duration::from_millis(250 << n)).await;
                    n += 1;
                }
                r => {
                    self.set_link(Link::Online);
                    return r;
                }
            }
        }
    }

    // ---- katalogi ----

    fn slot(&self, p: &str) -> Arc<Dir> {
        self.dirs.lock().entry(p.into()).or_default().clone()
    }
    /// Dane katalogu nie starsze niż `max`.
    async fn dir(&self, p: &str, max: Duration) -> Result<Arc<Dir>> {
        let d = self.slot(p);
        let ok = |d: &Dir| d.d.lock().at.is_some_and(|t| t.elapsed() < max);
        if ok(&d) {
            return Ok(d);
        }
        let asked = Instant::now();
        {
            let _g = d.load.lock().await;
            // Ktoś inny mógł wczytać katalog, gdy czekaliśmy.
            let done = ok(&d) || d.d.lock().at.is_some_and(|t| t > asked);
            if !done {
                self.load_dir(p, &d).await?;
            }
        }
        Ok(d)
    }
    async fn load_dir(&self, p: &str, d: &Dir) -> Result<()> {
        let rp = to_remote(p);
        d.d.lock().log = Some(vec![]);
        // Czas ostatniej próby, bez przerw między próbami.
        let t = Mutex::new(Instant::now());
        let list = self
            .retry_in(120, || {
                *t.lock() = Instant::now();
                self.be.list(&rp)
            })
            .await;
        match list {
            Ok(l) => {
                d.cost.store(t.lock().elapsed().as_millis() as u64, Relaxed);
                self.apply(p, d, l);
                Ok(())
            }
            Err(e) => {
                d.d.lock().log = None;
                if matches!(e, Error::NotFound(_)) && !p.is_empty() {
                    self.dirs.lock().remove(p);
                }
                Err(e)
            }
        }
    }
    fn apply(&self, p: &str, d: &Dir, list: Vec<Entry>) {
        let mut new = DirData { at: Some(Instant::now()), ..Default::default() };
        for e in list {
            let n = to_local(&e.name);
            if n.is_empty() || n.contains('/') || n == "." || n == ".." {
                continue;
            }
            new.put(&n, e.meta);
        }
        for n in self.all_nodes() {
            let s = n.s.lock();
            if s.dirty() && parent(&s.path) == p {
                new.put(name(&s.path), Meta { dir: false, size: s.size, mtime: s.mtime });
            }
        }
        let mut ev = vec![];
        {
            let mut g = d.d.lock();
            for (n, m) in g.log.take().unwrap_or_default() {
                match m {
                    Some(m) => new.put(&n, m),
                    None => drop(new.del(&n)),
                }
            }
            if g.at.is_some() {
                for (n, m) in &new.items {
                    match g.items.get(n) {
                        None => ev.push((join(p, n), Act::Added, *m)),
                        Some(o) if o.dir != m.dir || (!m.dir && o != m) => ev.push((join(p, n), Act::Modified, *m)),
                        _ => {}
                    }
                }
                for (n, m) in &g.items {
                    if !new.items.contains_key(n) {
                        ev.push((join(p, n), Act::Removed, *m));
                    }
                }
            }
            *g = new;
        }
        for (path, act, m) in ev {
            if act == Act::Removed && m.dir {
                self.dirs.lock().retain(|k, _| !under(k, &path));
            }
            if act == Act::Modified && !m.dir {
                if let Some(n) = self.node(&path) {
                    let mut s = n.s.lock();
                    if !s.dirty() && !s.deleted && s.remote != Some((m.size, m.mtime)) {
                        s.invalidate(m.size, m.mtime);
                    }
                }
            }
            let _ = self.events.send(Event { path, act, dir: m.dir, remote: true });
        }
    }
    fn refresh_bg(&self, p: &str, d: &Arc<Dir>) {
        if d.refreshing.swap(true, SeqCst) {
            return;
        }
        let (Some(me), p, d) = (self.me.upgrade(), p.to_string(), d.clone()) else { return };
        tokio::spawn(async move {
            {
                let _g = d.load.lock().await;
                if let Err(e) = me.load_dir(&p, &d).await {
                    tracing::debug!("odświeżanie {p}: {e}");
                }
            }
            d.refreshing.store(false, SeqCst);
        });
    }
    /// Katalog do wyszukiwania nazw: starsze dane są dopuszczalne i odświeżane w tle.
    async fn dir_lookup(&self, p: &str) -> Result<Arc<Dir>> {
        let d = self.dir(p, STALE).await?;
        let old = d.d.lock().at.is_some_and(|t| t.elapsed() > FRESH);
        if old {
            self.refresh_bg(p, &d);
        }
        Ok(d)
    }
    fn edit_dir<R>(&self, p: &str, f: impl FnOnce(&mut DirData) -> R) -> R {
        let d = self.slot(p);
        let mut g = d.d.lock();
        f(&mut g)
    }
    fn emit(&self, path: &str, act: Act, dir: bool) {
        let _ = self.events.send(Event { path: path.into(), act, dir, remote: false });
    }
    /// Katalog otwarty w Eksploratorze: okresowo sprawdzamy zmiany na serwerze.
    pub fn watch(&self, p: &str, on: bool) {
        let mut g = self.watched.lock();
        let c = g.entry(p.into()).or_default();
        *c = if on { *c + 1 } else { c.saturating_sub(1) };
        if *c == 0 {
            g.remove(p);
        }
    }

    fn overlay(&self, p: &str, m: Meta) -> Meta {
        if m.dir {
            return m;
        }
        match self.node(p) {
            Some(n) => {
                let s = n.s.lock();
                if s.deleted || (!s.dirty() && n.opens.load(Relaxed) == 0) {
                    m
                } else {
                    Meta { dir: false, size: s.size, mtime: s.mtime }
                }
            }
            None => m,
        }
    }
    /// Prawdziwa ścieżka (z właściwą wielkością liter) i atrybuty.
    pub async fn resolve(&self, p: &str) -> Result<(String, Meta)> {
        let mut cur = String::new();
        let mut meta = Meta { dir: true, ..Default::default() };
        if p.is_empty() {
            return Ok((cur, meta));
        }
        let mut it = p.split('/').peekable();
        while let Some(c) = it.next() {
            if !meta.dir {
                return Err(Error::PathNotFound(p.into()));
            }
            let d = match self.dir_lookup(&cur).await {
                Err(Error::NotFound(_)) => return Err(Error::PathNotFound(p.into())),
                r => r?,
            };
            let mut hit = d.d.lock().find(c, self.opt.exact);
            if hit.is_none() {
                // Nazwy nie ma: zanim odpowiemy „brak”, upewniamy się, że lista nie jest stara.
                // Im droższe listowanie, tym rzadziej.
                let max = NEG_FRESH.max(Duration::from_millis(20 * d.cost.load(Relaxed)));
                if d.d.lock().at.is_some_and(|t| t.elapsed() > max) && self.dir(&cur, max).await.is_ok() {
                    hit = d.d.lock().find(c, self.opt.exact);
                }
            }
            match hit {
                Some((n, m)) => {
                    cur = join(&cur, &n);
                    meta = m;
                }
                None if it.peek().is_some() => return Err(Error::PathNotFound(p.into())),
                None => return Err(Error::NotFound(join(&cur, c))),
            }
        }
        let m = self.overlay(&cur, meta);
        Ok((cur, m))
    }
    pub async fn list(&self, p: &str) -> Result<Vec<Entry>> {
        let d = match tokio::time::timeout(Duration::from_secs(20), self.dir(p, LIST_FRESH)).await {
            Ok(Ok(d)) => d,
            Ok(Err(e)) if !e.transient() => return Err(e),
            r => {
                // Serwer chwilowo niedostępny: lepsza lista z pamięci niż błąd.
                let d = self.slot(p);
                let known = d.d.lock().at.is_some();
                if !known {
                    return Err(match r {
                        Ok(Err(e)) => e,
                        _ => Error::Net("przekroczono czas".into()),
                    });
                }
                d
            }
        };
        let mut v: Vec<Entry> =
            d.d.lock().items.iter().map(|(n, m)| Entry { name: n.clone(), meta: *m }).collect();
        for e in &mut v {
            e.meta = self.overlay(&join(p, &e.name), e.meta);
        }
        v.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(v)
    }
    /// (całkowite, wolne) bajty; gdy serwer nie podaje, umowne 1 PB / 0,5 PB.
    pub async fn space(&self) -> (u64, u64) {
        let dflt = (1u64 << 50, 1u64 << 49);
        let (at, val) = *self.space.lock();
        match at {
            Some(t) if t.elapsed() < Duration::from_secs(60) => {}
            Some(_) => {
                self.space.lock().0 = Some(Instant::now());
                if let Some(me) = self.me.upgrade() {
                    tokio::spawn(async move { me.load_space().await });
                }
            }
            None => {
                let _ = tokio::time::timeout(Duration::from_secs(5), self.load_space()).await;
                let mut g = self.space.lock();
                g.0 = Some(Instant::now());
                return g.1.unwrap_or(dflt);
            }
        }
        val.unwrap_or(dflt)
    }
    async fn load_space(&self) {
        if let Ok(s) = self.be.space().await {
            *self.space.lock() = (Some(Instant::now()), s);
        }
    }
    pub fn known_space(&self) -> Space {
        self.space.lock().1
    }

    // ---- zmiany struktury ----

    fn check_rw(&self) -> Result<()> {
        if self.opt.readonly {
            Err(Error::Denied("dysk tylko do odczytu".into()))
        } else {
            Ok(())
        }
    }
    pub async fn mkdir(&self, p: &str) -> Result<()> {
        self.check_rw()?;
        let rp = to_remote(p);
        self.retry(|| self.be.mkdir(&rp)).await?;
        self.edit_dir(parent(p), |d| d.put(name(p), Meta { dir: true, size: 0, mtime: now() }));
        // Nowy katalog jest pusty: nie trzeba o niego pytać serwera.
        *self.slot(p).d.lock() = DirData { at: Some(Instant::now()), ..Default::default() };
        self.emit(p, Act::Added, true);
        Ok(())
    }
    pub async fn remove_dir(&self, p: &str) -> Result<()> {
        self.check_rw()?;
        let rp = to_remote(p);
        match self.retry_in(600, || self.be.remove_dir(&rp)).await {
            Ok(()) | Err(Error::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
        self.dirs.lock().retain(|k, _| !under(k, p));
        self.edit_dir(parent(p), |d| d.del(name(p)));
        self.emit(p, Act::Removed, true);
        Ok(())
    }
    pub async fn remove_file(&self, p: &str) -> Result<()> {
        self.check_rw()?;
        let node = self.node(p);
        let mut on_server = true;
        if let Some(n) = &node {
            n.s.lock().deleted = true;
            // Trwająca wysyłka zauważy `deleted` i przerwie.
            let mut sent = false;
            loop {
                if !n.s.lock().uploading {
                    break;
                }
                sent = true;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let s = n.s.lock();
            on_server = sent || s.tried || s.remote.is_some();
        }
        if on_server {
            let rp = to_remote(p);
            match self.retry(|| self.be.remove_file(&rp)).await {
                Ok(()) | Err(Error::NotFound(_)) => {}
                Err(e) => {
                    if let Some(n) = &node {
                        n.s.lock().deleted = false;
                        self.enqueue(n, Duration::from_secs(1));
                    }
                    return Err(e);
                }
            }
        }
        if let Some(n) = node {
            n.s.lock().discard();
            let mut g = self.nodes.lock();
            if g.get(p).is_some_and(|x| x.id == n.id) {
                g.remove(p);
            }
        }
        self.edit_dir(parent(p), |d| d.del(name(p)));
        self.emit(p, Act::Removed, false);
        Ok(())
    }
    pub async fn rename(&self, from: &str, to: &str, dir: bool, replace: bool) -> Result<()> {
        self.check_rw()?;
        if from == to {
            return Ok(());
        }
        let _g = self.ops.lock().await;
        let mut local_only = false;
        if dir {
            for n in self.all_nodes() {
                if under(&n.path(), from) {
                    self.flush_node(&n).await?;
                }
            }
        } else if let Some(n) = self.node(from) {
            let fresh = {
                let mut s = n.s.lock();
                let f = s.dirty() && s.remote.is_none() && !s.tried;
                if f {
                    // Od tej chwili wysyłka trafi już pod nową nazwę.
                    s.path = to.into();
                }
                f
            };
            if fresh {
                // Pliku nie ma jeszcze na serwerze: wystarczy zmienić nazwę lokalnie.
                local_only = true;
            } else {
                self.flush_node(&n).await?;
            }
        }
        if !local_only {
            let (a, b) = (to_remote(from), to_remote(to));
            let same = a.to_lowercase() == b.to_lowercase();
            match self.retry_in(600, || self.be.rename(&a, &b, dir, replace)).await {
                // Serwer nie rozróżnia wielkości liter i uważa, że cel już istnieje.
                Err(e) if same && !e.transient() => {
                    let t = format!("{a}.xdtmp");
                    self.retry_in(600, || self.be.rename(&a, &t, dir, false)).await?;
                    self.retry_in(600, || self.be.rename(&t, &b, dir, false)).await?;
                }
                r => r?,
            }
        }
        {
            let mut g = self.nodes.lock();
            // Zastąpiony cel przestaje istnieć.
            if let Some(o) = g.remove(to) {
                o.s.lock().discard();
            }
            let keys: Vec<String> = g.keys().filter(|k| under(k, from)).cloned().collect();
            for k in keys {
                let Some(n) = g.remove(&k) else { continue };
                let np = format!("{to}{}", &k[from.len()..]);
                {
                    let mut s = n.s.lock();
                    s.path = np.clone();
                    if s.dirty() || !s.valid.is_empty() {
                        let _ = s.save();
                    }
                }
                g.insert(np, n);
            }
        }
        if dir {
            let mut g = self.dirs.lock();
            let keys: Vec<String> = g.keys().filter(|k| under(k, from)).cloned().collect();
            for k in keys {
                if let Some(d) = g.remove(&k) {
                    g.insert(format!("{to}{}", &k[from.len()..]), d);
                }
            }
        }
        let m = self.edit_dir(parent(from), |d| d.del(name(from)));
        let m = m.unwrap_or(Meta { dir, size: 0, mtime: now() });
        self.edit_dir(parent(to), |d| {
            d.del(name(to));
            d.put(name(to), m)
        });
        if parent(from) == parent(to) {
            self.emit(from, Act::RenamedOld, dir);
            self.emit(to, Act::RenamedNew, dir);
        } else {
            self.emit(from, Act::Removed, dir);
            self.emit(to, Act::Added, dir);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::local::LocalBackend;
    use std::path::Path;

    struct Tmp(PathBuf);
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    async fn volume(d: &Path, cache: &str) -> Arc<Volume> {
        let be = Arc::new(LocalBackend::new(d.join("serwer"), Duration::ZERO, true));
        let opt = Options { cache_dir: d.join(cache), cache_limit: 1 << 30, readonly: false, exact: false };
        Volume::open(be, opt).await.unwrap()
    }
    /// Nagły koniec programu: kopia cache z tej chwili to wszystko, co po nim zostaje.
    fn crash(d: &Path, to: &str) {
        std::fs::create_dir_all(d.join(to)).unwrap();
        for e in std::fs::read_dir(d.join("cache")).unwrap().flatten() {
            std::fs::copy(e.path(), d.join(to).join(e.file_name())).unwrap();
        }
    }
    fn data(n: usize, k: u8) -> Vec<u8> {
        (0..n).map(|i| (i / 7) as u8 ^ k).collect()
    }
    /// Po awarii na serwer trafia cała treść plików, a nie puste pliki.
    #[tokio::test(flavor = "multi_thread")]
    async fn awaria() {
        let t = Tmp(std::env::temp_dir().join(format!("xd_awaria_{}", uuid::Uuid::new_v4().simple())));
        let d = &t.0;
        std::fs::create_dir_all(d.join("serwer")).unwrap();
        std::fs::write(d.join("serwer/stary"), data(500_000, 9)).unwrap();
        let v = volume(d, "cache").await;
        let put = |n: &Arc<Node>, b: &[u8]| {
            for (i, c) in b.chunks(65536).enumerate() {
                n.write(i as u64 * 65536, c).unwrap();
            }
        };
        let (a, b, c, e) = (data(3_000_000, 1), data(100_000, 2), data(700_000, 3), data(300_000, 4));
        // Pliki nie mogą się wysłać, zanim „padnie” program.
        let hold = v.uploads.clone().acquire_many_owned(v.uploads.available_permits() as u32).await.unwrap();
        let closed = v.create_node("zamkniety").unwrap();
        put(&closed, &a);
        v.close(&closed, true);
        let synced = v.create_node("fsync").unwrap();
        put(&synced, &b);
        synced.sync().unwrap();
        // Plik wciąż zapisywany, bez zamknięcia.
        let open = v.create_node("otwarty").unwrap();
        put(&open, &c);
        // Nadpisanie istniejącego pliku od zera.
        let (p, m) = v.resolve("stary").await.unwrap();
        let old = v.open_node(&p, m, true).unwrap();
        old.set_size(0).unwrap();
        put(&old, &e);
        v.close(&old, true);
        crash(d, "cache2");
        v.stop().await;
        drop(hold);
        for f in ["zamkniety", "fsync", "otwarty"] {
            let _ = std::fs::remove_file(d.join("serwer").join(f));
        }
        std::fs::write(d.join("serwer/stary"), data(500_000, 9)).unwrap();

        let v = volume(d, "cache2").await;
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if v.flush_all(Duration::from_secs(10)).await == 0 {
                break;
            }
        }
        for (f, want) in [("zamkniety", &a), ("fsync", &b), ("otwarty", &c)] {
            let got = std::fs::read(d.join("serwer").join(f)).unwrap();
            assert!(got == *want, "{f}: {} zamiast {} B", got.len(), want.len());
        }
        // Nadpisany plik: nowa treść albo stara obok kopii konfliktu, nigdy pusto.
        let all: Vec<Vec<u8>> =
            std::fs::read_dir(d.join("serwer")).unwrap().flatten().map(|f| std::fs::read(f.path()).unwrap()).collect();
        assert!(all.contains(&e), "zgubiona nowa treść");
        assert!(all.iter().all(|x| !x.is_empty()), "pusty plik na serwerze");
        v.stop().await;
    }
    /// Lista pobrana z serwera przed naszą zmianą nie może tej zmiany cofnąć.
    #[tokio::test]
    async fn stara_lista() {
        let t = Tmp(std::env::temp_dir().join(format!("xd_lista_{}", uuid::Uuid::new_v4().simple())));
        let d = &t.0;
        std::fs::create_dir_all(d.join("serwer")).unwrap();
        std::fs::write(d.join("serwer/usuwany"), b"x").unwrap();
        let v = volume(d, "cache").await;
        let slot = v.slot("");
        slot.d.lock().log = Some(vec![]);
        let list = v.be.list("").await.unwrap();
        v.remove_file("usuwany").await.unwrap();
        v.mkdir("nowy").await.unwrap();
        v.apply("", &slot, list);
        assert!(v.resolve("usuwany").await.is_err(), "wrócił skasowany plik");
        assert!(v.resolve("nowy").await.is_ok(), "zniknął nowy katalog");
        v.stop().await;
    }
    /// Utrata zasilania: opis jest, a treści brak. Serwer ma pozostać nietknięty.
    #[tokio::test(flavor = "multi_thread")]
    async fn brak_tresci() {
        let t = Tmp(std::env::temp_dir().join(format!("xd_prad_{}", uuid::Uuid::new_v4().simple())));
        let d = &t.0;
        std::fs::create_dir_all(d.join("serwer")).unwrap();
        let v = volume(d, "cache").await;
        let n = v.create_node("plik").unwrap();
        n.write(0, &data(1000, 1)).unwrap();
        n.checkpoint().unwrap();
        crash(d, "cache2");
        v.stop().await;
        let _ = std::fs::remove_file(d.join("serwer/plik"));
        for e in std::fs::read_dir(d.join("cache2")).unwrap().flatten() {
            if e.path().extension().is_some_and(|x| x == "dat") {
                std::fs::OpenOptions::new().write(true).open(e.path()).unwrap().set_len(10).unwrap();
            }
        }
        let v = volume(d, "cache2").await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!d.join("serwer/plik").exists());
        assert!(std::fs::read_dir(d.join("cache2")).unwrap().count() >= 2, "cache skasowany");
        v.stop().await;
    }
}
