//! Montowanie na Linuksie przez FUSE. Biblioteka libfuse nie jest potrzebna, wystarczy systemowy `fusermount3`.
use super::fuse::Fs;
use crate::config::Connection;
use crate::vfs::Volume;
use crate::{Error, Result};
use fuser::{BackgroundSession, MountOption};
use parking_lot::Mutex;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

const TYPE: &str = "fuse.xdrives";

/// Katalog, w którym pojawiają się dyski.
fn base() -> PathBuf {
    if let Some(p) = std::env::var_os("XDRIVES_DATA") {
        return PathBuf::from(p).join("mnt");
    }
    crate::config::home().join("xDrives")
}
/// Punkty montowania xDrives. Czytane z /proc, bo pytanie o sam katalog może zawisnąć.
fn mounts() -> Vec<PathBuf> {
    let s = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    s.lines()
        .filter_map(|l| {
            let mut f = l.split(' ').skip(1);
            let (p, t) = (f.next()?, f.next()?);
            (t == TYPE).then(|| PathBuf::from(unescape(p)))
        })
        .collect()
}
/// Znaki specjalne są w /proc zapisane ósemkowo, np. spacja to `\040`.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let (mut o, mut i) = (vec![], 0);
    while i < b.len() {
        let oct = (b[i] == b'\\').then(|| s.get(i + 1..i + 4)).flatten().and_then(|x| u8::from_str_radix(x, 8).ok());
        match oct {
            Some(c) => {
                o.push(c);
                i += 4;
            }
            None => {
                o.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&o).into_owned()
}
fn fusermount(args: &[&str], p: &Path) -> bool {
    ["fusermount3", "fusermount"].iter().any(|x| {
        Command::new(x).args(args).arg(p).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    })
}
/// Usuwa dyski pozostałe po przerwanym działaniu programu. Działających innej kopii nie rusza.
pub fn clean_stale() {
    for p in mounts() {
        if std::fs::metadata(&p).is_err_and(|e| e.raw_os_error() == Some(libc::ENOTCONN)) {
            tracing::info!("usuwam pozostałość {}", p.display());
            fusermount(&["-u", "-z"], &p);
            let _ = std::fs::remove_dir(&p);
        }
    }
}

fn no_smb() -> Error {
    Error::Other("udział SMB na Linuksie podłącz w menedżerze plików".into())
}
pub fn test(_: &Connection, _pass: &str) -> Result<()> {
    Err(no_smb())
}

#[derive(Default)]
pub struct Host(Mutex<Vec<PathBuf>>);
pub struct Handle {
    path: PathBuf,
    session: Mutex<Option<BackgroundSession>>,
}
impl Host {
    /// Wybiera wolny katalog i rezerwuje go dla tego dysku.
    fn reserve(&self, label: &str) -> Result<PathBuf> {
        let name: String = label.chars().map(|c| if c == '/' || c.is_control() { '-' } else { c }).collect();
        let name = name.trim().trim_start_matches('.');
        let name = if name.is_empty() { "dysk" } else { name };
        let mut g = self.0.lock();
        let busy = mounts();
        for i in 1..100 {
            let p = base().join(if i == 1 { name.to_string() } else { format!("{name} {i}") });
            if g.contains(&p) || busy.contains(&p) {
                continue;
            }
            std::fs::create_dir_all(&p)?;
            // W cudzym katalogu z plikami nic nie montujemy, bo by zniknęły z oczu.
            if std::fs::read_dir(&p)?.next().is_none() {
                g.push(p.clone());
                return Ok(p);
            }
        }
        Err(Error::Other(format!("katalog nie jest pusty: {}", base().join(name).display())))
    }
    pub async fn attach(
        &self, _letter: Option<char>, label: &str, _c: &Connection, _pass: &str, vol: Option<Arc<Volume>>,
    ) -> Result<Handle> {
        let vol = vol.ok_or_else(no_smb)?;
        let path = self.reserve(label)?;
        let md = std::fs::metadata(base())?;
        let mut opt = vec![
            MountOption::FSName("xDrives".into()),
            MountOption::Subtype("xdrives".into()),
            MountOption::NoSuid,
            MountOption::NoDev,
            MountOption::NoAtime,
            MountOption::DefaultPermissions,
        ];
        opt.push(if vol.opt.readonly { MountOption::RO } else { MountOption::RW });
        let fs = Fs::new(vol, tokio::runtime::Handle::current(), md.uid(), md.gid());
        let p = path.clone();
        let r = tokio::task::spawn_blocking(move || fuser::spawn_mount2(fs, &p, &opt)).await;
        match r.map_err(|e| Error::Other(e.to_string())).and_then(|r| {
            r.map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => Error::Other("brak programu fusermount3 (zainstaluj pakiet fuse3)".into()),
                _ => Error::Other(format!("system nie zamontował dysku: {e}")),
            })
        }) {
            Ok(s) => Ok(Handle { path, session: Mutex::new(Some(s)) }),
            Err(e) => {
                self.free(&path);
                Err(e)
            }
        }
    }
    fn free(&self, p: &Path) {
        self.0.lock().retain(|x| x != p);
        // Usuwa tylko pusty katalog.
        let _ = std::fs::remove_dir(p);
    }
    pub async fn detach(&self, h: &Handle) {
        let (path, s) = (h.path.clone(), h.session.lock().take());
        let _ = tokio::task::spawn_blocking(move || {
            for i in 0..10 {
                if !mounts().contains(&path) || fusermount(&["-u"], &path) {
                    break;
                }
                if i == 9 {
                    // Ktoś trzyma otwarty plik: dysk znika od razu, a system domknie go później.
                    fusermount(&["-u", "-z"], &path);
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            // Zakończenie sesji czeka na jej wątek, więc nie może blokować zamykania programu.
            std::thread::spawn(move || drop(s));
        })
        .await;
        self.free(&h.path);
    }
    /// Sprząta po dysku, gdy wszystko już wysłano.
    pub fn release(&self, _h: &Handle) {}
}
impl Handle {
    pub fn place(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
    pub fn alive(&self) -> bool {
        mounts().contains(&self.path)
    }
    pub fn space(&self) -> Option<(u64, u64)> {
        None
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn octal() {
        assert_eq!(super::unescape(r"/home/u/Serwer\040domowy\134x"), r"/home/u/Serwer domowy\x");
        assert_eq!(super::unescape("/home/zażółć"), "/home/zażółć");
    }
}
