//! Montowanie na macOS: własny serwer SMB, a klientem jest ten wbudowany w system (NetFS).
use crate::config::Connection;
use crate::vfs::Volume;
use crate::{smb, Error, Result};
use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::{CFMutableDictionary, CFMutableDictionaryRef};
use core_foundation::string::{CFString, CFStringRef};
use core_foundation::url::{CFURLCreateWithString, CFURLRef, CFURL};
use parking_lot::Mutex;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use std::ffi::{CStr, CString};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

#[link(name = "NetFS", kind = "framework")]
extern "C" {
    fn NetFSMountURLSync(
        url: CFURLRef, path: CFURLRef, user: CFStringRef, pass: CFStringRef, open: CFMutableDictionaryRef,
        mount: CFMutableDictionaryRef, points: *mut CFArrayRef,
    ) -> i32;
}
const USER: &str = "xdrives";

/// (skąd, dokąd) dla zamontowanych dysków SMB. Nie pyta samych dysków, bo martwy mógłby zawiesić.
fn mounts() -> Vec<(String, String)> {
    let text = |p: &[libc::c_char]| unsafe { CStr::from_ptr(p.as_ptr()) }.to_string_lossy().into_owned();
    unsafe {
        let n = libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT);
        if n <= 0 {
            return vec![];
        }
        let mut v: Vec<libc::statfs> = vec![std::mem::zeroed(); n as usize + 8];
        let size = (v.len() * std::mem::size_of::<libc::statfs>()) as i32;
        let n = libc::getfsstat(v.as_mut_ptr(), size, libc::MNT_NOWAIT).max(0);
        v.truncate(n as usize);
        v.iter()
            .filter(|s| text(&s.f_fstypename) == "smbfs")
            .map(|s| (text(&s.f_mntfromname), text(&s.f_mntonname)))
            .collect()
    }
}
fn unmount(path: &str) {
    let Ok(p) = CString::new(path) else { return };
    let gone = || !mounts().iter().any(|m| m.1 == path);
    for i in 0..10 {
        // Za ostatnim razem siłą: ktoś trzyma otwarty plik.
        unsafe { libc::unmount(p.as_ptr(), if i < 8 { 0 } else { libc::MNT_FORCE }) };
        if gone() {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let _ = std::process::Command::new("/usr/sbin/diskutil").args(["unmount", "force", path]).output();
}
/// Usuwa dyski pozostałe po przerwanym działaniu programu. Działających innej kopii nie rusza.
pub fn clean_stale() {
    for (from, to) in mounts() {
        let Some(port) = from
            .strip_prefix(&format!("//{USER}@127.0.0.1:"))
            .and_then(|r| r.split('/').next())
            .and_then(|p| p.parse::<u16>().ok())
        else {
            continue;
        };
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        if TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_err() {
            tracing::info!("usuwam pozostałość {to}");
            unmount(&to);
        }
    }
}
fn net_mount(url: &str, user: &str, pass: &str) -> Result<String> {
    let opt = |v: &[(&str, CFType)]| {
        let mut d: CFMutableDictionary<CFString, CFType> = CFMutableDictionary::new();
        for (k, x) in v {
            d.set(CFString::new(k), x.clone());
        }
        d
    };
    let yes = || CFBoolean::true_value().as_CFType();
    let open = opt(&[
        ("UIOption", CFString::new("NoUI").as_CFType()),
        ("AllowLoopback", yes()),
        ("ForceNewSession", yes()),
    ]);
    // Dysk „miękki” zgłasza błąd, zamiast zawieszać programy, gdy xDrives zniknie.
    let mount = opt(&[("SoftMount", yes())]);
    let s = CFString::new(url);
    let (u, p) = (CFString::new(user), CFString::new(pass));
    unsafe {
        let r = CFURLCreateWithString(std::ptr::null(), s.as_concrete_TypeRef(), std::ptr::null());
        if r.is_null() {
            return Err(Error::Other(format!("błędny adres: {url}")));
        }
        let cf = CFURL::wrap_under_create_rule(r);
        let mut points: CFArrayRef = std::ptr::null();
        let e = NetFSMountURLSync(
            cf.as_concrete_TypeRef(),
            std::ptr::null(),
            if user.is_empty() { std::ptr::null() } else { u.as_concrete_TypeRef() },
            if user.is_empty() { std::ptr::null() } else { p.as_concrete_TypeRef() },
            open.as_concrete_TypeRef(),
            mount.as_concrete_TypeRef(),
            &mut points,
        );
        let list = (!points.is_null()).then(|| CFArray::<CFString>::wrap_under_create_rule(points));
        if e != 0 {
            return Err(match e {
                libc::EAUTH | libc::EACCES | libc::EPERM => Error::Auth("błędna nazwa użytkownika lub hasło".into()),
                libc::ENOENT => Error::Other("nie znaleziono serwera lub udziału".into()),
                libc::ETIMEDOUT | libc::EHOSTUNREACH | libc::EHOSTDOWN | libc::ECONNREFUSED | libc::ENETUNREACH => {
                    Error::Net("serwer nie odpowiada".into())
                }
                // Kody ujemne pochodzą z NetAuth, a nie z jądra.
                e if e < 0 => Error::Other(format!("system nie zamontował dysku (kod {e})")),
                e => Error::Other(format!("system nie zamontował dysku: {}", std::io::Error::from_raw_os_error(e))),
            });
        }
        list.and_then(|l| l.get(0).map(|x| x.to_string()))
            .ok_or_else(|| Error::Other("system nie podał miejsca dysku".into()))
    }
}
fn enc(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}
fn smb_url(c: &Connection) -> String {
    let share = c.extra.smb_share.as_deref().unwrap_or_default().trim().trim_matches(['\\', '/']);
    let path: String = c.root().split('/').filter(|x| !x.is_empty()).map(|x| format!("/{}", enc(x))).collect();
    format!("smb://{}/{}{path}", c.host(), enc(share))
}
fn smb_user(c: &Connection) -> String {
    match c.extra.smb_domain.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) if !c.user().is_empty() => format!("{d};{}", c.user()),
        _ => c.user().into(),
    }
}
/// Sprawdza dostęp do udziału SMB.
pub fn test(c: &Connection, pass: &str) -> Result<()> {
    let before = mounts();
    let p = net_mount(&smb_url(c), &smb_user(c), pass)?;
    // Udział mógł być już wcześniej podłączony w Finderze: wtedy zostaje.
    if !before.iter().any(|m| m.1 == p) {
        unmount(&p);
    }
    Ok(())
}

#[derive(Default)]
pub struct Host {
    srv: tokio::sync::OnceCell<Arc<smb::Server>>,
    /// Nazwy udziałów w użyciu.
    names: Mutex<Vec<String>>,
}
pub struct Handle {
    path: String,
    share: String,
}
impl Host {
    /// Nazwa udziału staje się nazwą dysku w Finderze.
    fn reserve(&self, label: &str) -> String {
        let n: String =
            label.chars().map(|c| if "/\\:*?\"<>|%".contains(c) || c.is_control() { '-' } else { c }).take(60).collect();
        let n = n.trim().trim_start_matches('.');
        let n = if n.is_empty() { "xDrives" } else { n };
        let mut g = self.names.lock();
        let mut i = 1;
        loop {
            let x = if i == 1 { n.to_string() } else { format!("{n} {i}") };
            if !g.iter().any(|y| y.to_lowercase() == x.to_lowercase()) {
                g.push(x.clone());
                return x;
            }
            i += 1;
        }
    }
    pub async fn attach(
        &self, _letter: Option<char>, label: &str, c: &Connection, pass: &str, vol: Option<Arc<Volume>>,
    ) -> Result<Handle> {
        let join = |e: tokio::task::JoinError| Error::Other(e.to_string());
        let Some(vol) = vol else {
            let (u, n, p) = (smb_url(c), smb_user(c), pass.to_string());
            let path = tokio::task::spawn_blocking(move || net_mount(&u, &n, &p)).await.map_err(join)??;
            return Ok(Handle { path, share: String::new() });
        };
        let srv = self.srv.get_or_try_init(smb::Server::start).await?;
        let share = self.reserve(label);
        srv.add(smb::Share::new(&share, label, vol));
        let url = format!("smb://{}/{}", srv.addr, enc(&share));
        let (n, p) = (srv.user.clone(), srv.pass.clone());
        let r = tokio::task::spawn_blocking(move || net_mount(&url, &n, &p)).await.map_err(join).and_then(|r| r);
        let mut h = Handle { path: String::new(), share };
        match r {
            Ok(p) => {
                h.path = p;
                Ok(h)
            }
            Err(e) => {
                self.release(&h);
                Err(e)
            }
        }
    }
    pub async fn detach(&self, h: &Handle) {
        let p = h.path.clone();
        let _ = tokio::task::spawn_blocking(move || unmount(&p)).await;
    }
    /// Sprząta po dysku, gdy wszystko już wysłano.
    pub fn release(&self, h: &Handle) {
        if let Some(s) = self.srv.get().filter(|_| !h.share.is_empty()) {
            s.remove(&h.share);
            self.names.lock().retain(|x| *x != h.share);
        }
    }
}
impl Handle {
    pub fn place(&self) -> String {
        self.path.clone()
    }
    pub fn alive(&self) -> bool {
        mounts().iter().any(|m| m.1 == self.path)
    }
    /// (całkowite, wolne) bajty na dysku.
    pub fn space(&self) -> Option<(u64, u64)> {
        let p = CString::new(self.path.as_str()).ok()?;
        unsafe {
            let mut s: libc::statfs = std::mem::zeroed();
            (libc::statfs(p.as_ptr(), &mut s) == 0)
                .then(|| (s.f_blocks * s.f_bsize as u64, s.f_bavail * s.f_bsize as u64))
        }
    }
}
