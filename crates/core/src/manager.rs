//! Zarządza dyskami: montuje, pilnuje połączeń, liczy prędkości. Interfejs tylko pyta o stan.
use crate::backend::ssh::{host_id, HostKeys};
use crate::backend::{self, Ctx};
use crate::config::{self, Connection, Protocol, Secrets, Settings, Stored};
use crate::vfs::{Link, Options, Transfer, Volume};
use crate::{mount, Error, Result};
use parking_lot::Mutex;
use std::collections::HashSet;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Off,
    Connecting,
    On,
    /// Wysyła resztę plików i odłącza.
    Stopping,
    /// Serwer chwilowo niedostępny; próbujemy dalej.
    Retrying(String),
    Failed(Failure),
}
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub text: String,
    /// Klucz serwera się nie zgadza: użytkownik może mu zaufać.
    pub host_key: bool,
}

/// To, o czym warto powiadomić użytkownika.
#[derive(Debug, Clone)]
pub enum Note {
    Mounted { name: String, place: String },
    Failed { name: String, error: String },
    Transfer { name: String, file: String, error: String },
    Conflict { name: String, file: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct View {
    pub conn: Connection,
    pub status: Status,
    /// Gdzie jest dysk: „S:” w Windows, katalog w innych systemach.
    pub place: Option<String>,
    /// Bajty na sekundę.
    pub down: u64,
    pub up: u64,
    /// (całkowite, wolne)
    pub space: Option<(u64, u64)>,
    pub offline: Option<String>,
    pub transfers: Vec<Transfer>,
    pub conflicts: Vec<String>,
    /// Udział Windows: nie znamy prędkości ani kolejki.
    pub direct: bool,
}
impl View {
    /// Czy przełącznik ma stać w pozycji „włączony”.
    pub fn wanted(&self) -> bool {
        matches!(self.status, Status::Connecting | Status::On | Status::Retrying(_))
    }
}

struct Live {
    vol: Option<Arc<Volume>>,
    handle: Arc<mount::Handle>,
    last: (u64, u64),
    speed: (u64, u64),
    space: Option<(u64, u64)>,
    missing: u8,
    failed: HashSet<String>,
    conflicts: usize,
}
struct Drive {
    id: Uuid,
    conn: Mutex<Connection>,
    status: Mutex<Status>,
    live: Mutex<Option<Live>>,
    gate: tokio::sync::Mutex<()>,
    want: watch::Sender<bool>,
}
impl Drive {
    fn new(c: Connection) -> Arc<Self> {
        Arc::new(Self {
            id: c.id,
            conn: Mutex::new(c),
            status: Mutex::new(Status::Off),
            live: Mutex::new(None),
            gate: Default::default(),
            want: watch::channel(false).0,
        })
    }
    fn set(&self, s: Status) {
        *self.status.lock() = s;
    }
}

pub struct Manager {
    rt: tokio::runtime::Runtime,
    host: mount::Host,
    hosts: Arc<HostKeys>,
    drives: Mutex<Vec<Arc<Drive>>>,
    settings: Mutex<Settings>,
    /// Konfiguracji nie dało się wczytać; nie wolno jej nadpisać bez kopii.
    pub load_error: Option<String>,
    notes: Box<dyn Fn(Note) + Send + Sync>,
    update: Mutex<Option<String>>,
}

fn name_of(c: &Connection) -> String {
    if c.name.trim().is_empty() { c.protocol.label().into() } else { c.name.trim().into() }
}
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| Error::Other(e.to_string()))
}

impl Manager {
    pub fn new(notes: impl Fn(Note) + Send + Sync + 'static) -> Result<Arc<Self>> {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().thread_name("xdrives").build()?;
        let (st, load_error) = match config::load() {
            Ok(s) => (s, None),
            Err(e) => {
                tracing::error!("konfiguracja: {e}");
                let f = config::data_dir().join("config.json.enc");
                let _ = std::fs::copy(&f, f.with_extension("enc.bak"));
                (Stored::default(), Some(e.to_string()))
            }
        };
        mount::clean_stale();
        let m = Arc::new(Self {
            rt,
            host: Default::default(),
            hosts: Arc::new(HostKeys::load(config::data_dir().join("hosts.json"))),
            drives: Mutex::new(st.connections.into_iter().map(Drive::new).collect()),
            settings: Mutex::new(st.settings),
            load_error,
            notes: Box::new(notes),
            update: Default::default(),
        });
        let w = Arc::downgrade(&m);
        m.rt.spawn(async move {
            let mut n = 0u64;
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let Some(m) = w.upgrade() else { break };
                m.tick(n);
                n += 1;
            }
        });
        let w = Arc::downgrade(&m);
        m.rt.spawn(async move {
            // Ile minut do następnego sprawdzenia.
            let mut wait = 0u32;
            loop {
                tokio::time::sleep(Duration::from_secs(if wait == 0 { 5 } else { 60 })).await;
                wait = wait.saturating_sub(1);
                let Some(m) = w.upgrade() else { break };
                if wait > 0 || !m.settings().check_updates {
                    wait = wait.max(1);
                    continue;
                }
                match crate::update::check().await {
                    Ok(v) => {
                        *m.update.lock() = v;
                        wait = 24 * 60;
                    }
                    Err(e) => {
                        tracing::info!("nowa wersja: {e}");
                        wait = 60;
                    }
                }
            }
        });
        Ok(m)
    }
    /// Nowsza wersja programu, o której warto powiedzieć.
    pub fn new_version(&self) -> Option<String> {
        let s = self.settings.lock();
        self.update.lock().clone().filter(|v| s.check_updates && *v != s.skip_version)
    }
    /// Nie pokazuj więcej tej wersji.
    pub fn skip_version(&self) {
        let Some(v) = self.update.lock().clone() else { return };
        let s = Settings { skip_version: v, ..self.settings() };
        if let Err(e) = self.set_settings(s) {
            tracing::error!("ustawienia: {e}");
        }
    }
    pub fn start_auto(self: &Arc<Self>) {
        let v: Vec<_> = self.drives.lock().iter().filter(|d| d.conn.lock().autostart).map(|d| d.id).collect();
        for id in v {
            self.toggle(id, true);
        }
    }
    pub fn handle(&self) -> &tokio::runtime::Handle {
        self.rt.handle()
    }
    fn drive(&self, id: Uuid) -> Option<Arc<Drive>> {
        self.drives.lock().iter().find(|d| d.id == id).cloned()
    }

    // ---- stan ----

    pub fn views(&self) -> Vec<View> {
        self.drives.lock().iter().map(|d| Self::view(d)).collect()
    }
    fn view(d: &Drive) -> View {
        let conn = d.conn.lock().clone();
        let status = d.status.lock().clone();
        let g = d.live.lock();
        let mut v = View {
            direct: conn.protocol == Protocol::Smb,
            place: conn.letter().filter(|_| cfg!(windows)).map(|l| format!("{l}:")),
            conn,
            status,
            down: 0,
            up: 0,
            space: None,
            offline: None,
            transfers: vec![],
            conflicts: vec![],
        };
        if let Some(l) = &*g {
            v.place = Some(l.handle.place());
            (v.down, v.up) = l.speed;
            v.space = l.space;
            if let Some(vol) = &l.vol {
                v.space = vol.known_space();
                v.transfers = vol.transfers();
                v.conflicts = vol.conflicts.lock().clone();
                if let Link::Retrying(e) = vol.link() {
                    v.offline = Some(e);
                }
            }
        }
        v
    }
    pub fn settings(&self) -> Settings {
        self.settings.lock().clone()
    }
    pub fn set_settings(&self, s: Settings) -> Result<()> {
        *self.settings.lock() = s;
        self.save_config()
    }
    fn save_config(&self) -> Result<()> {
        let s = Stored {
            connections: self.drives.lock().iter().map(|d| d.conn.lock().clone()).collect(),
            settings: self.settings(),
            ..Default::default()
        };
        config::save(&s)
    }
    #[cfg(windows)]
    /// Litery wolne w systemie i nieprzypisane innym połączeniom.
    pub fn letters(&self, me: Option<Uuid>) -> Vec<char> {
        let mut taken = vec![];
        let mut mine = None;
        for v in self.views() {
            if Some(v.conn.id) == me {
                mine = v.place.and_then(|p| p.chars().next());
            } else {
                taken.extend(v.place.and_then(|p| p.chars().next()));
            }
        }
        let mut f = mount::free_letters();
        f.extend(mine);
        f.sort();
        f.dedup();
        f.retain(|c| !taken.contains(c) || Some(*c) == mine);
        f
    }

    // ---- zmiany ----

    /// Zapisuje nowe lub zmienione połączenie. `secrets`: None = bez zmian.
    pub fn save(self: &Arc<Self>, mut c: Connection, secrets: Option<Secrets>) -> Result<()> {
        c.updated_at = crate::time::rfc3339(backend::now());
        if let Some(s) = &secrets {
            config::set_secrets(c.id, s)?;
        }
        match self.drive(c.id) {
            Some(d) => {
                let old = std::mem::replace(&mut *d.conn.lock(), c.clone());
                self.save_config()?;
                let same = Connection { updated_at: old.updated_at.clone(), autostart: old.autostart, ..c.clone() } == old;
                if (!same || secrets.is_some()) && Self::view(&d).wanted() {
                    let m = self.clone();
                    self.rt.spawn(async move {
                        d.want.send_replace(false);
                        m.clone().work(d.clone()).await;
                        m.toggle(d.id, true);
                    });
                }
            }
            None => {
                self.drives.lock().push(Drive::new(c));
                self.save_config()?;
            }
        }
        Ok(())
    }
    /// Usuwa połączenie, jego hasła i pliki z cache.
    pub fn delete(self: &Arc<Self>, id: Uuid) -> Result<()> {
        let Some(d) = self.drive(id) else { return Ok(()) };
        self.drives.lock().retain(|x| x.id != id);
        let r = self.save_config();
        config::delete_secrets(id);
        d.want.send_replace(false);
        let m = self.clone();
        self.rt.spawn(async move {
            m.work(d).await;
            let _ = blocking(move || std::fs::remove_dir_all(config::cache_dir().join(id.to_string()))).await;
        });
        r
    }
    pub fn toggle(self: &Arc<Self>, id: Uuid, on: bool) {
        let Some(d) = self.drive(id) else { return };
        d.want.send_replace(on);
        {
            // Od razu pokazujemy, że kliknięcie zadziałało.
            let mut s = d.status.lock();
            match &*s {
                Status::Off | Status::Failed(_) | Status::Retrying(_) if on => *s = Status::Connecting,
                Status::Connecting | Status::Retrying(_) if !on => *s = Status::Off,
                Status::On if !on => *s = Status::Stopping,
                _ => {}
            }
        }
        let m = self.clone();
        self.rt.spawn(async move { m.work(d).await });
    }
    /// Użytkownik zaufał nowemu kluczowi serwera.
    pub fn trust(self: &Arc<Self>, id: Uuid) {
        if let Some(d) = self.drive(id) {
            let h = host_id(&d.conn.lock());
            self.hosts.trust(&h);
            self.toggle(id, true);
        }
    }

    // ---- montowanie ----

    /// Doprowadza dysk do stanu, którego chce użytkownik.
    async fn work(self: Arc<Self>, d: Arc<Drive>) {
        let Ok(_g) = tokio::time::timeout(Duration::from_secs(300), d.gate.lock()).await else { return };
        let mut rx = d.want.subscribe();
        let mut fails = 0u32;
        loop {
            let want = *rx.borrow_and_update();
            let mounted = d.live.lock().is_some();
            if want == mounted {
                d.set(if want { Status::On } else { Status::Off });
                return;
            }
            if !want {
                d.set(Status::Stopping);
                self.unmount(&d, Duration::from_secs(60)).await;
                continue;
            }
            if fails == 0 {
                d.set(Status::Connecting);
            }
            let c = d.conn.lock().clone();
            let (id, name) = (d.id, name_of(&c));
            match self.mount(&d, c, &mut rx).await {
                Ok(None) => {}
                Ok(Some(place)) => {
                    tracing::info!("{name}: zamontowano {place}");
                    (self.notes)(Note::Mounted { name, place });
                }
                Err(e) if e.transient() => {
                    tracing::warn!("{name}: {e}");
                    if fails == 0 {
                        (self.notes)(Note::Failed { name, error: e.to_string() });
                    }
                    fails += 1;
                    if *rx.borrow() {
                        d.set(Status::Retrying(e.to_string()));
                    }
                    let wait = Duration::from_secs((3 << fails.min(4)).min(30));
                    let _ = tokio::time::timeout(wait, rx.wait_for(|w| !*w)).await;
                }
                Err(e) => {
                    tracing::error!("{name} ({id}): {e}");
                    d.want.send_replace(false);
                    d.set(Status::Failed(Failure { host_key: matches!(e, Error::HostKey(_)), text: e.to_string() }));
                    (self.notes)(Note::Failed { name, error: e.to_string() });
                    return;
                }
            }
        }
    }
    fn backend(&self, c: &Connection, s: Secrets) -> Result<Arc<dyn backend::Backend>> {
        let id = c.id;
        let ctx = Ctx {
            hosts: self.hosts.clone(),
            on_tokens: Arc::new(move |s| {
                if let Err(e) = config::set_secrets(id, s) {
                    tracing::error!("zapis tokenów: {e}");
                }
            }),
        };
        backend::make(c, s, ctx)
    }
    #[cfg(windows)]
    fn pick_letter(&self, c: &Connection) -> Result<Option<char>> {
        if let Some(l) = c.letter() {
            if !mount::free_letters().contains(&l) {
                return Err(Error::Other(format!("litera {l}: jest już zajęta")));
            }
            return Ok(Some(l));
        }
        self.letters(Some(c.id)).pop().map(Some).ok_or_else(|| Error::Other("brak wolnych liter dysków".into()))
    }
    #[cfg(not(windows))]
    fn pick_letter(&self, _: &Connection) -> Result<Option<char>> {
        Ok(None)
    }
    /// None: użytkownik rozmyślił się w trakcie.
    async fn mount(&self, d: &Drive, c: Connection, rx: &mut watch::Receiver<bool>) -> Result<Option<String>> {
        let letter = self.pick_letter(&c)?;
        let id = d.id;
        let s = blocking(move || config::secrets(id)).await??;
        let label = name_of(&c);
        let pass = s.password.clone().unwrap_or_default();
        let vol = if c.protocol == Protocol::Smb {
            None
        } else {
            let limit = c.extra.cache_size_mb.filter(|x| *x > 0).unwrap_or(self.settings.lock().default_cache_size_mb);
            let opt = Options {
                cache_dir: config::cache_dir().join(id.to_string()),
                cache_limit: limit.max(256) << 20,
                readonly: c.readonly,
                exact: cfg!(target_os = "linux"),
            };
            let be = self.backend(&c, s)?;
            Some(tokio::select! {
                r = Volume::open(be, opt) => r?,
                _ = rx.wait_for(|w| !*w) => return Ok(None),
            })
        };
        let handle = match self.host.attach(letter, &label, &c, &pass, vol.clone()).await {
            Ok(h) => Arc::new(h),
            Err(e) => {
                if let Some(v) = vol {
                    v.stop().await;
                }
                return Err(e);
            }
        };
        let place = handle.place();
        *d.live.lock() = Some(Live {
            vol,
            handle,
            last: (0, 0),
            speed: (0, 0),
            space: None,
            missing: 0,
            failed: HashSet::new(),
            conflicts: 0,
        });
        Ok(Some(place))
    }
    /// Odłącza dysk. Zwraca liczbę plików, których nie udało się wysłać (zostają w kolejce na dysku).
    async fn unmount(&self, d: &Drive, limit: Duration) -> usize {
        let info = d.live.lock().as_ref().map(|l| (l.handle.clone(), l.vol.clone()));
        let Some((handle, vol)) = info else { return 0 };
        self.host.detach(&handle).await;
        let mut left = 0;
        if let Some(v) = vol {
            left = v.flush_all(limit).await;
            self.host.release(&handle);
            v.stop().await;
        }
        tracing::info!("odłączono {} (w kolejce: {left})", handle.place());
        *d.live.lock() = None;
        left
    }
    fn tick(self: &Arc<Self>, n: u64) {
        let drives = self.drives.lock().clone();
        for d in drives {
            let mut g = d.live.lock();
            let Some(l) = g.as_mut() else { continue };
            let name = name_of(&d.conn.lock());
            if let Some(v) = &l.vol {
                let now = (v.down.load(Relaxed), v.up.load(Relaxed));
                l.speed = (now.0.saturating_sub(l.last.0), now.1.saturating_sub(l.last.1));
                l.last = now;
                let bad: Vec<Transfer> = v.transfers().into_iter().filter(|t| t.error.is_some()).collect();
                for t in &bad {
                    if l.failed.insert(t.name.clone()) {
                        let error = t.error.clone().unwrap_or_default();
                        (self.notes)(Note::Transfer { name: name.clone(), file: t.name.clone(), error });
                    }
                }
                l.failed.retain(|f| bad.iter().any(|t| t.name == *f));
                let c = v.conflicts.lock();
                for file in c.iter().skip(l.conflicts) {
                    (self.notes)(Note::Conflict { name: name.clone(), file: file.clone() });
                }
                l.conflicts = c.len();
            }
            if n % 30 == 0 || (l.space.is_none() && n % 5 == 0) {
                let (d, vol, h) = (d.clone(), l.vol.clone(), l.handle.clone());
                self.rt.spawn(async move {
                    match vol {
                        Some(v) => drop(v.space().await),
                        None => {
                            if let Ok(s) = blocking(move || h.space()).await {
                                if let Some(l) = d.live.lock().as_mut() {
                                    l.space = s;
                                }
                            }
                        }
                    }
                });
            }
            // Odłączony poza programem, np. w Eksploratorze.
            if l.handle.alive() {
                l.missing = 0;
            } else {
                l.missing = l.missing.saturating_add(1);
            }
            if l.missing == 3 && *d.want.borrow() {
                drop(g);
                tracing::info!("{name}: odłączony poza programem");
                self.toggle(d.id, false);
            }
        }
    }

    // ---- jednorazowe zadania ----

    /// Sprawdza, czy z tymi danymi da się połączyć.
    pub async fn test(&self, c: Connection, s: Secrets) -> Result<()> {
        if c.protocol == Protocol::Smb {
            let pass = s.password.unwrap_or_default();
            return blocking(move || mount::test(&c, &pass)).await?;
        }
        let be = self.backend(&c, s)?;
        let r = tokio::time::timeout(Duration::from_secs(60), async {
            be.connect().await?;
            be.list("").await.map(|_| ())
        })
        .await;
        be.close().await;
        r.unwrap_or_else(|_| Err(Error::Net("serwer nie odpowiada".into())))
    }
    /// Ufa kluczowi serwera z okna testu połączenia.
    pub fn trust_host(&self, c: &Connection) {
        self.hosts.trust(&host_id(c));
    }
    /// Odłącza wszystko. Niewysłane pliki zostają na dysku i wyślą się po następnym uruchomieniu.
    pub fn shutdown(&self, limit: Duration) {
        let drives = self.drives.lock().clone();
        for d in &drives {
            d.want.send_replace(false);
            if d.live.lock().is_some() {
                d.set(Status::Stopping);
            }
        }
        self.rt.block_on(async {
            let all = drives.iter().map(|d| async move {
                let _ = tokio::time::timeout(limit, d.gate.lock()).await;
                self.unmount(d, limit).await
            });
            let left: usize = futures::future::join_all(all).await.iter().sum();
            tracing::info!("zamykanie; plików w kolejce: {left}");
        });
    }
}
