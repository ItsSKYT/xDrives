//! Jeden plik widziany przez dysk. Lokalna, rzadka kopia pełni naraz rolę cache odczytu i bufora zapisu.
use super::{local, ranges::Ranges};
use crate::backend::FileTime;
use crate::{Error, Result};
use bytes::Bytes;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::watch;

/// Ziarno pobierania.
pub const UNIT: u64 = 256 << 10;
pub type Wait = watch::Receiver<Option<Result<()>>>;

pub struct Node {
    pub id: u64,
    pub opens: AtomicU32,
    pub writers: AtomicU32,
    /// Bajty wysłane w trwającym transferze.
    pub sent: AtomicU64,
    pub s: Mutex<St>,
}

pub struct St {
    pub path: String,
    pub size: u64,
    pub mtime: FileTime,
    /// Wersja na serwerze, z której pochodzi cache. None = pliku jeszcze tam nie ma.
    pub remote: Option<(u64, FileTime)>,
    /// Bajty [0, rlen) można pobrać z serwera; dalej (poza `valid`) są zera.
    pub rlen: u64,
    pub base: PathBuf,
    pub file: Option<Arc<File>>,
    pub valid: Ranges,
    pub dirty: Ranges,
    /// Próbowano już wysyłki, więc plik może być na serwerze, choćby częściowo.
    pub tried: bool,
    /// Zmiany właśnie wysyłane.
    pub sending: Ranges,
    /// Utworzono lub zmieniono rozmiar.
    pub changed: bool,
    pub gen: u64,
    /// Rośnie, gdy pobierane w tle dane przestają być aktualne.
    pub epoch: u64,
    pub uploading: bool,
    pub queued: bool,
    pub deleted: bool,
    pub unsaved: bool,
    /// Czas ustawiony jawnie przez program (np. Eksplorator przy kopiowaniu).
    pub user_mtime: Option<FileTime>,
    /// Czas ustawiono w trwającym otwarciu: późniejsze zapisy z bufora go nie zmieniają.
    pub sticky: bool,
    pub used: Instant,
    pub written: Instant,
    pub error: Option<String>,
    pub inflight: HashMap<u64, Wait>,
    pub seq_end: u64,
    pub seq: u32,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Saved {
    pub path: String,
    pub size: u64,
    pub mtime: u64,
    pub remote: Option<(u64, u64)>,
    pub rlen: u64,
    pub valid: Ranges,
    pub dirty: Ranges,
    pub changed: bool,
    pub user_mtime: Option<u64>,
}

impl St {
    /// Czy są zmiany, których serwer jeszcze nie ma.
    pub fn dirty(&self) -> bool {
        !self.deleted && (self.changed || self.uploading || !self.dirty.is_empty())
    }
    pub fn open_file(&mut self) -> Result<Arc<File>> {
        if let Some(f) = &self.file {
            return Ok(f.clone());
        }
        let f = local::open_sparse(&self.base.with_extension("dat"))?;
        f.set_len(self.size)?;
        let f = Arc::new(f);
        self.file = Some(f.clone());
        Ok(f)
    }
    pub fn save(&mut self) -> Result<()> {
        self.store(false)
    }
    fn store(&mut self, durable: bool) -> Result<()> {
        let mut dirty = self.dirty.clone();
        dirty.merge(&self.sending);
        let s = Saved {
            path: self.path.clone(),
            size: self.size,
            mtime: self.mtime,
            remote: self.remote,
            rlen: self.rlen,
            valid: self.valid.clone(),
            dirty,
            changed: self.changed || self.uploading,
            user_mtime: self.user_mtime,
        };
        let tmp = self.base.with_extension("tmp");
        let mut f = std::fs::File::create(&tmp)?;
        std::io::Write::write_all(&mut f, &serde_json::to_vec(&s)?)?;
        if durable {
            local::sync(&f)?;
        }
        drop(f);
        std::fs::rename(&tmp, self.base.with_extension("json"))?;
        self.unsaved = false;
        Ok(())
    }
    fn unlink(&mut self) {
        self.file = None;
        let _ = std::fs::remove_file(self.base.with_extension("json"));
        let _ = std::fs::remove_file(self.base.with_extension("dat"));
    }
    /// Wyrzuca pobrane dane (plik nie może mieć niewysłanych zmian).
    pub fn invalidate(&mut self, size: u64, mtime: FileTime) {
        self.epoch += 1;
        self.inflight.clear();
        self.valid.clear();
        self.unlink();
        // Nowa nazwa pliku: trwające odczyty mogą jeszcze trzymać stary.
        self.base.set_file_name(uuid::Uuid::new_v4().simple().to_string());
        self.size = size;
        self.rlen = size;
        self.mtime = mtime;
        self.remote = Some((size, mtime));
        self.unsaved = false;
    }
    pub fn discard(&mut self) {
        self.deleted = true;
        self.epoch += 1;
        self.dirty.clear();
        self.changed = false;
        self.unlink();
    }
    /// Przed pierwszą zmianą od razu zapisuje na dysku, że cache odbiega od serwera.
    fn touch(&mut self, was: bool) -> Result<()> {
        self.gen += 1;
        if !self.sticky {
            self.user_mtime = None;
        }
        self.mtime = self.user_mtime.unwrap_or_else(crate::backend::now);
        self.written = Instant::now();
        self.error = None;
        self.unsaved = true;
        if was {
            Ok(())
        } else {
            self.save()
        }
    }
}

impl Node {
    pub fn new(dir: &Path, path: String, size: u64, mtime: FileTime, remote: Option<(u64, FileTime)>) -> Arc<Self> {
        Self::with_base(dir.join(uuid::Uuid::new_v4().simple().to_string()), path, size, mtime, remote)
    }
    pub fn with_base(
        base: PathBuf, path: String, size: u64, mtime: FileTime, remote: Option<(u64, FileTime)>,
    ) -> Arc<Self> {
        static ID: AtomicU64 = AtomicU64::new(1);
        let now = Instant::now();
        Arc::new(Self {
            id: ID.fetch_add(1, Ordering::Relaxed),
            opens: AtomicU32::new(0),
            writers: AtomicU32::new(0),
            sent: AtomicU64::new(0),
            s: Mutex::new(St {
                path,
                size,
                mtime,
                rlen: remote.map_or(0, |r| r.0),
                remote,
                base,
                file: None,
                valid: Ranges::default(),
                dirty: Ranges::default(),
                tried: false,
                sending: Ranges::default(),
                changed: false,
                gen: 0,
                epoch: 0,
                uploading: false,
                queued: false,
                deleted: false,
                unsaved: false,
                user_mtime: None,
                sticky: false,
                used: now,
                written: now,
                error: None,
                inflight: HashMap::new(),
                seq_end: u64::MAX,
                seq: 0,
            }),
        })
    }
    pub fn path(&self) -> String {
        self.s.lock().path.clone()
    }
    pub fn size_mtime(&self) -> (u64, FileTime) {
        let s = self.s.lock();
        (s.size, s.mtime)
    }
    pub fn write(&self, off: u64, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut s = self.s.lock();
        if s.deleted {
            return Err(Error::NotFound(s.path.clone()));
        }
        let f = s.open_file()?;
        let was = s.dirty();
        let end = off + data.len() as u64;
        local::write_at(&f, data, off)?;
        s.valid.add(off, end);
        s.dirty.add(off, end);
        s.size = s.size.max(end);
        s.touch(was)
    }
    pub fn set_size(&self, n: u64) -> Result<()> {
        let mut s = self.s.lock();
        if n == s.size {
            return Ok(());
        }
        let f = s.open_file()?;
        let was = s.dirty();
        f.set_len(n)?;
        if n < s.size {
            s.epoch += 1;
            s.inflight.clear();
            s.valid.clip(n);
            s.dirty.clip(n);
            s.rlen = s.rlen.min(n);
        }
        s.size = n;
        s.changed = true;
        s.touch(was)?;
        // Po skróceniu pliku stary opis wskazywałby na nieistniejące dane.
        if s.unsaved {
            s.save()?;
        }
        Ok(())
    }
    /// Zapisuje stan zmienionego pliku, żeby przetrwał nagłe zakończenie programu.
    pub fn checkpoint(&self) -> Result<()> {
        let mut s = self.s.lock();
        if s.unsaved && s.dirty() {
            s.save()?;
        }
        Ok(())
    }
    /// Utrwala na dysku treść i stan pliku, żeby przetrwały też utratę zasilania.
    pub fn sync(&self) -> Result<()> {
        let f = {
            let s = self.s.lock();
            if !s.dirty() {
                return Ok(());
            }
            s.file.clone()
        };
        // Najpierw treść: opis nie może mówić o danych, których na dysku jeszcze nie ma.
        if let Some(f) = f {
            local::sync(&f)?;
        }
        let mut s = self.s.lock();
        if s.dirty() {
            s.store(true)?;
        }
        Ok(())
    }
    /// Nowy, pusty plik istniejący na razie tylko lokalnie.
    pub fn mark_created(&self) -> Result<()> {
        let mut s = self.s.lock();
        s.changed = true;
        s.touch(false)
    }
    pub fn set_mtime(&self, t: FileTime) {
        let mut s = self.s.lock();
        s.mtime = t;
        s.user_mtime = Some(t);
        s.sticky = true;
        s.unsaved = true;
    }
    /// Odczyt z cache; `Err(luka)` w środku, gdy czegoś brakuje.
    pub fn try_read(&self, off: u64, len: usize) -> Result<std::result::Result<Bytes, (u64, u64)>> {
        let (f, n) = {
            let mut s = self.s.lock();
            s.used = Instant::now();
            if off >= s.size {
                return Ok(Ok(Bytes::new()));
            }
            let end = s.size.min(off + len as u64);
            let rend = end.min(s.rlen);
            if off < rend {
                if let Some(g) = s.valid.gaps(off, rend).first() {
                    return Ok(Err(*g));
                }
            }
            (s.open_file()?, (end - off) as usize)
        };
        let mut b = vec![0; n];
        // Za końcem danych lokalnych są zera.
        local::read_at(&f, &mut b, off)?;
        Ok(Ok(b.into()))
    }
    /// Zapisuje pobrany fragment, nie ruszając danych zmienionych lokalnie.
    pub fn store(&self, epoch: u64, off: u64, data: &[u8]) -> Result<()> {
        let mut s = self.s.lock();
        if s.epoch != epoch || s.deleted {
            return Ok(());
        }
        let end = (off + data.len() as u64).min(s.rlen);
        let f = s.open_file()?;
        for (a, b) in s.valid.gaps(off, end) {
            local::write_at(&f, &data[(a - off) as usize..(b - off) as usize], a)?;
        }
        s.valid.add(off, end);
        s.unsaved = true;
        Ok(())
    }
}
