//! Udział = jeden zamontowany dysk. Pilnuje otwartych plików, trybów współdzielenia,
//! dzierżaw (lease), blokad zakresów i powiadomień o zmianach.
use super::conn::{Conn, Hdr};
use super::status;
use crate::backend::Entry;
use crate::vfs::{names, Act, Event, Node, Volume};
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

pub const L_READ: u32 = 1;
pub const L_HANDLE: u32 = 2;
pub const L_WRITE: u32 = 4;
pub type Key = [u8; 16];

pub struct Open {
    pub fid: u64,
    pub share: Arc<Share>,
    pub path: Mutex<String>,
    pub dir: bool,
    /// Uchwyt strumienia danych (ADS), np. `plik:AFP_AfpInfo:$DATA`.
    pub stream: bool,
    pub access: u32,
    pub mode: u32,
    pub node: Option<Arc<Node>>,
    pub write: bool,
    pub delete_on_close: AtomicBool,
    pub key: Option<Key>,
    pub list: Mutex<Listing>,
    pub notify: Mutex<Notify>,
    pub closed: AtomicBool,
}
#[derive(Default)]
pub struct Listing {
    pub items: Option<Vec<Entry>>,
    pub pos: usize,
    pub pattern: String,
}
#[derive(Default)]
pub struct Notify {
    pub on: bool,
    pub tree: bool,
    pub queue: VecDeque<(Act, String)>,
    pub lost: bool,
    pub wait: Option<(Weak<Conn>, Hdr, usize)>,
}
impl Open {
    pub fn path(&self) -> String {
        self.path.lock().clone()
    }
}

#[derive(Default)]
struct PathState {
    opens: Vec<Arc<Open>>,
    delete: bool,
    leases: Vec<Lease>,
    locks: Vec<Lock>,
}
struct Lease {
    key: Key,
    state: u32,
    epoch: u16,
    v2: bool,
    breaking: Option<u32>,
    conn: Weak<Conn>,
}
struct Lock {
    a: u64,
    b: u64,
    excl: bool,
    fid: u64,
}

pub struct Share {
    pub name: String,
    pub label: String,
    pub serial: u32,
    pub vol: Arc<Volume>,
    t: Mutex<HashMap<String, PathState>>,
    ack: tokio::sync::Notify,
    stripes: Vec<tokio::sync::Mutex<()>>,
    next: AtomicU64,
}

fn k(p: &str) -> String {
    p.to_lowercase()
}
fn hash(p: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    p.hash(&mut h);
    h.finish()
}
/// Numer pliku. Liczymy go ze ścieżki, więc po zmianie nazwy byłby inny. Klient macOS uznaje
/// wtedy plik za podmieniony i zgłasza jego brak; zero każe mu nie polegać na numerach.
pub fn file_id(p: &str) -> u64 {
    if cfg!(target_os = "macos") {
        return 0;
    }
    hash(&k(p)).max(1)
}

impl Share {
    pub fn new(name: &str, label: &str, vol: Arc<Volume>) -> Arc<Self> {
        let s = Arc::new(Self {
            name: name.into(),
            label: label.into(),
            serial: hash(name) as u32,
            vol,
            t: Mutex::default(),
            ack: tokio::sync::Notify::new(),
            stripes: (0..64).map(|_| tokio::sync::Mutex::new(())).collect(),
            next: AtomicU64::new(1),
        });
        let (w, mut rx) = (Arc::downgrade(&s), s.vol.events.subscribe());
        tokio::spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                let e = match rx.recv().await {
                    Ok(e) => Some(e),
                    Err(RecvError::Lagged(_)) => None,
                    Err(RecvError::Closed) => break,
                };
                let Some(s) = w.upgrade() else { break };
                s.event(e);
            }
        });
        s
    }
    /// Serializuje tworzenie tej samej ścieżki.
    pub async fn stripe(&self, p: &str) -> tokio::sync::MutexGuard<'_, ()> {
        self.stripes[hash(&k(p)) as usize % self.stripes.len()].lock().await
    }
    pub fn next_fid(&self) -> u64 {
        self.next.fetch_add(1, SeqCst)
    }

    // ---- otwarcia ----

    fn conflicts(ps: &PathState, access: u32, mode: u32) -> Vec<Arc<Open>> {
        const R: u32 = 0x1 | 0x20;
        const W: u32 = 0x2 | 0x4;
        const D: u32 = 0x10000;
        let bad = |access: u32, mode: u32| {
            (access & R != 0 && mode & 1 == 0) || (access & W != 0 && mode & 2 == 0) || (access & D != 0 && mode & 4 == 0)
        };
        // Otwarcia tylko po atrybuty nie biorą udziału w kontroli współdzielenia.
        let real = |a: u32| a & (R | W | D) != 0;
        ps.opens
            .iter()
            .filter(|o| !o.stream && real(o.access) && real(access) && (bad(access, o.mode) || bad(o.access, mode)))
            .cloned()
            .collect()
    }
    /// Sprawdza, czy otwarcie jest dozwolone; w razie potrzeby odbiera dzierżawy i chwilę czeka.
    pub async fn admit(&self, path: &str, access: u32, mode: u32, key: Option<Key>) -> Result<(), u32> {
        let p = k(path);
        // Inny uchwyt buforuje zapisy: niech je odeśle, zanim ktoś inny przeczyta plik.
        if access & !0x0012_0180 != 0 {
            self.break_where(&p, |l| Some(l.key) != key && l.state & L_WRITE != 0, |s| s & !L_WRITE).await;
        }
        let end = Instant::now() + Duration::from_millis(1500);
        let mut asked = false;
        loop {
            {
                let t = self.t.lock();
                let Some(ps) = t.get(&p) else { return Ok(()) };
                if ps.delete {
                    if Instant::now() > end {
                        return Err(status::DELETE_PENDING);
                    }
                } else {
                    let c = Self::conflicts(ps, access, mode);
                    if c.is_empty() {
                        return Ok(());
                    }
                    let cached =
                        |o: &Arc<Open>| o.key.is_some_and(|k| ps.leases.iter().any(|l| l.key == k && l.state & L_HANDLE != 0));
                    if Instant::now() > end || (!asked && !c.iter().all(cached)) {
                        return Err(status::SHARING_VIOLATION);
                    }
                }
            }
            if !asked {
                asked = true;
                self.break_where(&p, |l| l.state & L_HANDLE != 0, |s| s & !L_HANDLE).await;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }
    pub fn insert(&self, o: &Arc<Open>) {
        self.t.lock().entry(k(&o.path())).or_default().opens.push(o.clone());
    }
    /// Usuwa otwarcie; zwraca true, gdy plik czeka na skasowanie i nikt go już nie trzyma.
    pub fn remove(&self, o: &Arc<Open>) -> bool {
        let p = k(&o.path());
        let mut t = self.t.lock();
        let Some(ps) = t.get_mut(&p) else { return false };
        ps.opens.retain(|x| x.fid != o.fid);
        ps.locks.retain(|l| l.fid != o.fid);
        if o.delete_on_close.load(SeqCst) {
            ps.delete = true;
        }
        let opens = &ps.opens;
        ps.leases.retain(|l| opens.iter().any(|o| o.key == Some(l.key)));
        // Zamknięcie pliku też jest odpowiedzią na odebranie dzierżawy.
        self.ack.notify_waiters();
        if ps.opens.is_empty() {
            // Przy kasowaniu wpis zostaje, żeby nikt nie otworzył znikającego pliku.
            if ps.delete {
                return true;
            }
            t.remove(&p);
        }
        false
    }
    pub fn deleted(&self, path: &str) {
        self.t.lock().remove(&k(path));
    }
    pub fn set_delete(&self, path: &str, on: bool) {
        if let Some(ps) = self.t.lock().get_mut(&k(path)) {
            ps.delete = on;
        }
    }
    pub fn is_delete(&self, path: &str) -> bool {
        self.t.lock().get(&k(path)).is_some_and(|p| p.delete)
    }
    /// Czy wolno zastąpić plik przez zmianę nazwy. Windows pozwala na to, gdy wszystkie
    /// otwarcia celu udostępniają kasowanie (FILE_SHARE_DELETE); macOS zamyka je tuż potem.
    pub async fn replaceable(&self, path: &str, me: u64) -> bool {
        let p = k(path);
        let blocked = || {
            let t = self.t.lock();
            t.get(&p).is_some_and(|ps| ps.opens.iter().any(|o| o.fid != me && !o.dir && !o.stream && o.mode & 4 == 0))
        };
        if !blocked() {
            return true;
        }
        self.break_where(&p, |l| l.state & L_HANDLE != 0, |s| s & !L_HANDLE).await;
        for _ in 0..40 {
            if !blocked() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        false
    }
    /// Czy są otwarte pliki pod ścieżką (poza uchwytem `me`).
    pub async fn busy(&self, path: &str, me: u64) -> bool {
        let p = k(path);
        let check = || {
            let t = self.t.lock();
            t.iter().any(|(x, s)| names::under(x, &p) && s.opens.iter().any(|o| o.fid != me && !o.dir && !o.stream))
        };
        if !check() {
            return false;
        }
        let keys: Vec<String> = self.t.lock().keys().filter(|x| names::under(x, &p)).cloned().collect();
        for x in keys {
            self.break_where(&x, |l| l.state & L_HANDLE != 0, |s| s & !L_HANDLE).await;
        }
        for _ in 0..40 {
            if !check() {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        true
    }
    pub fn renamed(&self, from: &str, to: &str) {
        let (f, d) = (k(from), k(to));
        let mut t = self.t.lock();
        // Zastąpiony cel właśnie przestał istnieć. Jego uchwyty nie mogą już skasować
        // nowego pliku ani zostawić nazwy w stanie „do usunięcia”.
        if d != f {
            if let Some(old) = t.remove(&d) {
                for o in &old.opens {
                    o.delete_on_close.store(false, SeqCst);
                }
            }
        }
        let keys: Vec<String> = t.keys().filter(|x| names::under(x, &f)).cloned().collect();
        for x in keys {
            let Some(ps) = t.remove(&x) else { continue };
            for o in &ps.opens {
                let mut p = o.path.lock();
                // Długości z małymi i wielkimi literami mogą się różnić, więc liczymy po składnikach.
                let depth = from.split('/').count();
                let rest: Vec<&str> = p.split('/').skip(depth).collect();
                let np = if rest.is_empty() { to.to_string() } else { format!("{to}/{}", rest.join("/")) };
                *p = np;
            }
            t.insert(format!("{d}{}", &x[f.len()..]), ps);
        }
    }

    // ---- dzierżawy ----

    /// Przyznaje buforowanie po stronie Windows. Zwraca (stan, epoka).
    pub fn lease(&self, o: &Open, key: Key, want: u32, epoch: u16, v2: bool, conn: &Arc<Conn>) -> (u32, u16) {
        let mut t = self.t.lock();
        let ps = t.entry(k(&o.path())).or_default();
        let others: Vec<&Arc<Open>> =
            ps.opens.iter().filter(|x| x.fid != o.fid && !x.stream && x.key != Some(key) && x.access & 0x27 != 0).collect();
        let allowed = if others.is_empty() {
            want & 7
        } else if !o.write && others.iter().all(|x| !x.write) {
            want & (L_READ | L_HANDLE)
        } else {
            0
        };
        // Dozwolone są tylko kombinacje zawierające odczyt.
        let allowed = if allowed & L_READ == 0 { 0 } else { allowed };
        if let Some(l) = ps.leases.iter_mut().find(|l| l.key == key) {
            if l.breaking.is_none() && (l.state | allowed) != l.state {
                l.state |= allowed;
                l.epoch = l.epoch.wrapping_add(1);
            }
            return (l.state, l.epoch);
        }
        let l = Lease { key, state: allowed, epoch: epoch.wrapping_add(1), v2, breaking: None, conn: Arc::downgrade(conn) };
        let r = (l.state, l.epoch);
        ps.leases.push(l);
        r
    }
    pub fn lease_ack(&self, key: Key, state: u32) -> bool {
        let mut hit = false;
        for ps in self.t.lock().values_mut() {
            for l in ps.leases.iter_mut().filter(|l| l.key == key) {
                if let Some(to) = l.breaking.take() {
                    l.state = state & to;
                }
                hit = true;
            }
        }
        self.ack.notify_waiters();
        hit
    }
    async fn break_where(&self, p: &str, f: impl Fn(&Lease) -> bool, to: impl Fn(u32) -> u32) {
        let mut wait = false;
        {
            let mut t = self.t.lock();
            let Some(ps) = t.get_mut(p) else { return };
            for l in ps.leases.iter_mut().filter(|l| f(l)) {
                if l.breaking.is_some() {
                    wait = true;
                    continue;
                }
                let new = to(l.state);
                let new = if new & L_READ == 0 { 0 } else { new };
                if new == l.state {
                    continue;
                }
                l.epoch = l.epoch.wrapping_add(1);
                let need = l.state & (L_HANDLE | L_WRITE) != 0;
                match l.conn.upgrade() {
                    Some(c) => c.lease_break(&l.key, l.state, new, if l.v2 { l.epoch } else { 0 }, need),
                    None => {
                        l.state = 0;
                        continue;
                    }
                }
                if need {
                    l.breaking = Some(new);
                    wait = true;
                } else {
                    l.state = new;
                }
            }
        }
        if !wait {
            return;
        }
        let end = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let n = self.ack.notified();
            tokio::pin!(n);
            n.as_mut().enable();
            let busy = self.t.lock().get(p).is_some_and(|ps| ps.leases.iter().any(|l| l.breaking.is_some()));
            if !busy {
                return;
            }
            if tokio::time::timeout_at(end, n).await.is_err() {
                // Klient nie odpowiedział: uznajemy dzierżawę za odebraną.
                if let Some(ps) = self.t.lock().get_mut(p) {
                    for l in &mut ps.leases {
                        if let Some(s) = l.breaking.take() {
                            l.state = s;
                        }
                    }
                }
                return;
            }
        }
    }
    /// Ktoś zmienia treść: pozostali muszą wyrzucić swoje bufory odczytu.
    pub async fn changed(&self, o: &Open) {
        let p = k(&o.path());
        let other = self.t.lock().get(&p).is_some_and(|ps| ps.leases.iter().any(|l| Some(l.key) != o.key && l.state != 0));
        if other {
            let key = o.key;
            self.break_where(&p, |l| Some(l.key) != key && l.state != 0, |_| 0).await;
        }
    }

    // ---- blokady ----

    pub fn lock(&self, o: &Open, a: u64, b: u64, excl: bool) -> bool {
        let mut t = self.t.lock();
        let ps = t.entry(k(&o.path())).or_default();
        if ps.locks.iter().any(|l| a < l.b && l.a < b && (excl || l.excl) && (l.fid != o.fid || l.excl || excl)) {
            return false;
        }
        ps.locks.push(Lock { a, b, excl, fid: o.fid });
        true
    }
    pub fn unlock(&self, o: &Open, a: u64, b: u64) -> bool {
        let mut t = self.t.lock();
        let Some(ps) = t.get_mut(&k(&o.path())) else { return false };
        let Some(i) = ps.locks.iter().position(|l| l.fid == o.fid && l.a == a && l.b == b) else { return false };
        ps.locks.remove(i);
        true
    }
    pub fn locked(&self, o: &Open, a: u64, b: u64, write: bool) -> bool {
        let t = self.t.lock();
        let Some(ps) = t.get(&k(&o.path())) else { return false };
        ps.locks.iter().any(|l| {
            a < l.b && l.a < b && if l.fid == o.fid { write && !l.excl } else { write || l.excl }
        })
    }

    // ---- powiadomienia ----

    fn event(self: &Arc<Self>, e: Option<Event>) {
        if let Some(e) = e.as_ref().filter(|e| e.remote && !e.dir && e.act != Act::Added) {
            let (s, p) = (self.clone(), k(&e.path));
            tokio::spawn(async move { s.break_where(&p, |l| l.state != 0, |_| 0).await });
        }
        let dirs: Vec<Arc<Open>> =
            self.t.lock().values().flat_map(|p| &p.opens).filter(|o| o.dir && o.notify.lock().on).cloned().collect();
        for o in dirs {
            let base = o.path();
            {
                let mut n = o.notify.lock();
                match &e {
                    None => n.lost = true,
                    Some(e) => {
                        if e.path == base || !names::under(&e.path, &base) {
                            continue;
                        }
                        let rel = if base.is_empty() { &e.path[..] } else { &e.path[base.len() + 1..] };
                        if !n.tree && rel.contains('/') {
                            continue;
                        }
                        if n.queue.len() > 1000 {
                            n.lost = true;
                            n.queue.clear();
                        }
                        if !n.lost {
                            n.queue.push_back((e.act, rel.replace('/', "\\")));
                        }
                    }
                }
            }
            Self::pump(&o);
        }
    }
    /// Odpowiada na czekające zapytanie o zmiany, jeśli coś się uzbierało.
    pub fn pump(o: &Open) {
        let mut n = o.notify.lock();
        if n.queue.is_empty() && !n.lost {
            return;
        }
        let Some((c, h, max)) = n.wait.take() else { return };
        let mut out: Vec<u8> = vec![];
        let mut last = 0;
        if !std::mem::take(&mut n.lost) {
            while let Some((act, name)) = n.queue.front() {
                let nm = super::auth::utf16(name);
                let at = out.len().next_multiple_of(4);
                if at + 12 + nm.len() > max {
                    break;
                }
                if !out.is_empty() {
                    out.resize(at, 0);
                    let d = (at - last) as u32;
                    out[last..last + 4].copy_from_slice(&d.to_le_bytes());
                }
                last = at;
                out.extend(0u32.to_le_bytes());
                out.extend((*act as u32).to_le_bytes());
                out.extend((nm.len() as u32).to_le_bytes());
                out.extend(nm);
                n.queue.pop_front();
            }
        }
        if out.is_empty() {
            n.queue.clear();
        }
        let st = if out.is_empty() { status::NOTIFY_ENUM_DIR } else { status::OK };
        if let Some(c) = c.upgrade() {
            c.finish_async(&h, st, super::conn::body_buf(&out));
        }
    }
}
