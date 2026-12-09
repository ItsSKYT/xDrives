//! Przypinanie udziałów do liter dysków klientem sieciowym wbudowanym w Windows.
use crate::config::{Connection, Protocol};
use crate::vfs::Volume;
use crate::{smb, Error, Result};
use std::sync::Arc;
use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::NetworkManagement::WNet::*;
use windows_sys::Win32::Security::Credentials::{CredPackAuthenticationBufferW, CRED_PACK_ID_PROVIDER_CREDENTIALS};
use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetLogicalDrives};
use windows_sys::Win32::System::Registry::*;

/// Końcówka nazw naszych udziałów.
pub const SUFFIX: &str = "_xd";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn explain(code: u32, letter: char) -> Error {
    Error::Other(match code {
        5 | 86 | 1326 => "Windows odrzucił logowanie do dysku".into(),
        53 | 67 | 64 => "nie znaleziono serwera lub udziału".into(),
        85 | 1202 => format!("litera {letter}: jest już zajęta"),
        87 | 50 => "ten Windows nie obsługuje własnego portu SMB (potrzebny Windows 11 24H2 lub nowszy)".into(),
        1219 => "istnieje już połączenie z tym serwerem na innym koncie".into(),
        c => format!("Windows nie zamontował dysku (kod {c}): {}", std::io::Error::from_raw_os_error(c as i32)),
    })
}

/// Litery, których nikt nie używa.
pub fn free_letters() -> Vec<char> {
    let used = unsafe { GetLogicalDrives() };
    ('D'..='Z').filter(|c| used & (1 << (*c as u32 - 'A' as u32)) == 0).collect()
}

/// Montuje `unc` pod literą. `port` inny niż 445 wymaga Windows 11 24H2. Blokuje wątek.
///
/// Tuż po awarii programu Windows przez kilkanaście sekund pamięta martwe połączenie
/// i zwraca błędy sieci, dlatego dla własnego serwera ponawiamy.
/// `icon` to numer ikony w zasobach programu; bez niego dysk ma zwykłą ikonę Windows.
fn connect(letter: char, unc: &str, user: &str, pass: &str, port: Option<u16>, icon: Option<u16>) -> Result<()> {
    set_icon(letter, &icon_path(icon));
    let r = connect_retrying(letter, unc, user, pass, port);
    if r.is_err() {
        restore_icon(letter);
    }
    refresh(letter);
    r
}
fn connect_retrying(letter: char, unc: &str, user: &str, pass: &str, port: Option<u16>) -> Result<()> {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(40);
    loop {
        match try_connect(Some(letter), unc, user, pass, port) {
            0 => return Ok(()),
            // 1219: po awarii Windows jeszcze chwilę pamięta starą sesję.
            51 | 53 | 54 | 55 | 59 | 64 | 67 | 121 | 1203 | 1219 | 1231 if port.is_some() && std::time::Instant::now() < end => {
                std::thread::sleep(std::time::Duration::from_millis(1500));
            }
            e => return Err(explain(e, letter)),
        }
    }
}
fn try_connect(letter: Option<char>, unc: &str, user: &str, pass: &str, port: Option<u16>) -> u32 {
    let (mut l, mut r) = (letter.map(|l| wide(&format!("{l}:"))), wide(unc));
    let (u, p) = (wide(user), wide(pass));
    unsafe {
        let nr = NETRESOURCEW {
            dwScope: 0,
            dwType: RESOURCETYPE_DISK,
            dwDisplayType: 0,
            dwUsage: 0,
            lpLocalName: l.as_mut().map_or(std::ptr::null_mut(), |l| l.as_mut_ptr()),
            lpRemoteName: r.as_mut_ptr(),
            lpComment: std::ptr::null_mut(),
            lpProvider: std::ptr::null_mut(),
        };
        // Połączenie tymczasowe: Windows nie próbuje go odtwarzać po restarcie.
        let Some(port) = port else {
            let (pu, pp) = if user.is_empty() { (std::ptr::null(), std::ptr::null()) } else { (u.as_ptr(), p.as_ptr()) };
            return WNetAddConnection2W(&nr, pp, pu, CONNECT_TEMPORARY);
        };
        let mut n = 0u32;
        CredPackAuthenticationBufferW(CRED_PACK_ID_PROVIDER_CREDENTIALS, u.as_ptr(), p.as_ptr(), std::ptr::null_mut(), &mut n);
        let mut auth = vec![0u8; n as usize];
        if CredPackAuthenticationBufferW(CRED_PACK_ID_PROVIDER_CREDENTIALS, u.as_ptr(), p.as_ptr(), auth.as_mut_ptr(), &mut n) == 0 {
            return GetLastError();
        }
        // USE_OPTION_TRANSPORT_PARAMETERS + TRANSPORT_INFO z lmuse.h.
        let mut opt = vec![];
        opt.extend(0x5061_7254u32.to_le_bytes());
        opt.extend(24u16.to_le_bytes());
        opt.extend([0; 2]);
        opt.extend(1u32.to_le_bytes());
        opt.extend([0; 2]);
        opt.extend(port.to_le_bytes());
        opt.extend([0; 4]);
        opt.extend(1u32.to_le_bytes());
        WNetAddConnection4W(
            std::ptr::null_mut(), &nr, auth.as_ptr().cast(), n, CONNECT_TEMPORARY, opt.as_ptr(), opt.len() as u32,
        )
    }
}
/// Sprawdza dostęp do udziału bez zajmowania litery.
pub fn test(c: &Connection, pass: &str) -> Result<()> {
    let (unc, user) = (&unc_of(c), &smb_user(c));
    match try_connect(None, unc, user, pass, None) {
        0 => {}
        e => return Err(explain(e, '?')),
    }
    let r = std::fs::read_dir(unc).map(|_| ()).map_err(Error::from);
    let w = wide(unc);
    unsafe {
        WNetCancelConnection2W(w.as_ptr(), 0, 0);
    }
    r
}
/// (całkowite, wolne) bajty na dysku.
fn space(letter: char) -> Option<(u64, u64)> {
    let p = wide(&format!("{letter}:\\"));
    let (mut free, mut total) = (0, 0);
    let ok = unsafe { GetDiskFreeSpaceExW(p.as_ptr(), &mut free, &mut total, std::ptr::null_mut()) };
    (ok != 0).then_some((total, free))
}
fn disconnect(letter: char) {
    let l = wide(&format!("{letter}:"));
    unsafe {
        WNetCancelConnection2W(l.as_ptr(), CONNECT_UPDATE_PROFILE, 1);
    }
}
/// Adres sieciowy podpięty pod literę.
fn remote_of(letter: char) -> Option<String> {
    let l = wide(&format!("{letter}:"));
    let mut b = [0u16; 512];
    let mut n = b.len() as u32;
    let e = unsafe { WNetGetConnectionW(l.as_ptr(), b.as_mut_ptr(), &mut n) };
    (e == 0).then(|| String::from_utf16_lossy(&b).trim_end_matches('\0').to_string())
}
/// Czy litera należy do dysku podłączonego przez xDrives, a nie do zwykłego dysku,
/// któremu po restarcie przypadła ta sama litera.
pub fn ours(letter: char) -> bool {
    remote_of(letter).is_some_and(|r| r.starts_with("\\\\127.0.0.1") && r.ends_with(SUFFIX))
}
/// Katalog z plikami dla powłoki (menu „xDrives SSH”).
fn hook_dir() -> std::path::PathBuf {
    crate::config::data_dir().join("shell-hook")
}
/// Zapisuje mapę litery: menu powłoki pokazuje się tylko na naszych dyskach, a program
/// wie z niej, do którego połączenia należy ścieżka.
fn write_hook_map(letter: char, c: &Connection) {
    let dir = hook_dir().join("maps");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let m = serde_json::json!({
        "id": c.id,
        "name": c.name,
        "host": c.host(),
        "port": c.port,
        "username": c.user(),
        "remote_path": c.remote_path,
        "mount_point": format!("{letter}:"),
        "root": format!("{letter}:"),
    });
    let _ = std::fs::write(dir.join(format!("{letter}.json")), m.to_string());
}
fn remove_hook_map(letter: char) {
    let _ = std::fs::remove_file(hook_dir().join("maps").join(format!("{letter}.json")));
}
/// Dla `--ssh-here`: połączenie i katalog zdalny odpowiadający ścieżce na dysku.
pub fn mount_at(path: &str) -> Option<(Connection, String)> {
    let p = crate::config::local_path(path);
    let letter = p.chars().next().filter(char::is_ascii_alphabetic)?.to_ascii_uppercase();
    if p.chars().nth(1) != Some(':') || !ours(letter) {
        return None;
    }
    let text = std::fs::read_to_string(hook_dir().join("maps").join(format!("{letter}.json"))).ok()?;
    let m: serde_json::Value = serde_json::from_str(&text).ok()?;
    let id = m.get("id")?.as_str()?.parse::<uuid::Uuid>().ok()?;
    let c = crate::config::load().ok()?.connections.into_iter().find(|c| c.id == id)?;
    let remote = c.remote_for(letter, path)?;
    Some((c, remote))
}
/// Usuwa litery pozostałe po przerwanym działaniu programu.
pub fn clean_stale() {
    for c in 'D'..='Z' {
        if let Some(r) = remote_of(c).filter(|r| r.starts_with("\\\\127.0.0.1") && r.ends_with(SUFFIX)) {
            tracing::info!("usuwam pozostałość {c}: {r}");
            disconnect(c);
            set_label(&r, None);
            remove_hook_map(c);
        }
        restore_icon(c);
    }
}
/// Nazwa dysku pokazywana w Eksploratorze.
fn set_label(unc: &str, label: Option<&str>) {
    let key = format!(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\MountPoints2\\{}",
        unc.replace('\\', "#")
    );
    let k = wide(&key);
    unsafe {
        match label {
            Some(l) => {
                let (n, v) = (wide("_LabelFromReg"), wide(l));
                RegSetKeyValueW(
                    HKEY_CURRENT_USER, k.as_ptr(), n.as_ptr(), REG_SZ, v.as_ptr().cast(), (v.len() * 2) as u32,
                );
            }
            None => {
                RegDeleteTreeW(HKEY_CURRENT_USER, k.as_ptr());
            }
        }
    }
}

// Ikona litery w Eksploratorze. Inne programy (np. RaiDrive) zostawiają tu swoje ikony na stałe
// i Windows nakłada je na każdy dysk pod tą literą. Na czas montowania ustawiamy własną ikonę,
// a poprzednią zapamiętujemy obok i oddajemy po odłączeniu.
const SAVED: &str = "xDrivesPrevious";
/// Co sami wpisaliśmy: po tym widać, czy ktoś nie podmienił ikony w międzyczasie.
const OURS: &str = "xDrivesIcon";

fn icon_key(letter: char) -> Vec<u16> {
    wide(&format!("Software\\Classes\\Applications\\Explorer.exe\\Drives\\{letter}\\DefaultIcon"))
}
fn icon_path(icon: Option<u16>) -> String {
    if let (Some(i), Ok(exe)) = (icon, std::env::current_exe()) {
        return format!("\"{}\",-{i}", exe.display());
    }
    let win = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    format!("{win}\\System32\\imageres.dll,-33")
}
fn reg_get(key: &[u16], name: &str) -> Option<String> {
    let name = wide(name);
    let mut b = [0u16; 1024];
    let mut n = std::mem::size_of_val(&b) as u32;
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    let e = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), flags, std::ptr::null_mut(), b.as_mut_ptr().cast(), &mut n)
    };
    let end = b.iter().position(|c| *c == 0).unwrap_or(b.len());
    (e == 0).then(|| String::from_utf16_lossy(&b[..end]))
}
fn reg_set(key: &[u16], name: &str, val: &str) -> bool {
    let (n, v) = (wide(name), wide(val));
    unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), n.as_ptr(), REG_SZ, v.as_ptr().cast(), (v.len() * 2) as u32) == 0
    }
}
fn set_icon(letter: char, icon: &str) {
    restore_saved(letter);
    let k = icon_key(letter);
    let now = reg_get(&k, "").unwrap_or_default();
    // Bez zapamiętania poprzedniej ikony nie wolno jej nadpisać.
    if reg_set(&k, SAVED, &now) && reg_set(&k, OURS, icon) {
        reg_set(&k, "", icon);
    }
}
/// Oddaje literze ikonę sprzed montowania.
fn restore_icon(letter: char) {
    if restore_saved(letter) {
        refresh(letter);
    }
}
fn restore_saved(letter: char) -> bool {
    let k = icon_key(letter);
    let Some(prev) = reg_get(&k, SAVED) else { return false };
    let ours = reg_get(&k, OURS).unwrap_or_else(|| icon_path(None));
    let mine = reg_get(&k, "").is_some_and(|v| v == ours);
    unsafe {
        if mine && prev.is_empty() {
            RegDeleteTreeW(HKEY_CURRENT_USER, k.as_ptr());
        } else if !mine || reg_set(&k, "", &prev) {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, k.as_ptr(), wide(SAVED).as_ptr());
            RegDeleteKeyValueW(HKEY_CURRENT_USER, k.as_ptr(), wide(OURS).as_ptr());
        }
    }
    true
}
/// Każe Eksploratorowi odświeżyć ikonę i nazwę dysku.
fn refresh(letter: char) {
    use windows_sys::Win32::UI::Shell::*;
    let p = wide(&format!("{letter}:\\"));
    for e in [SHCNE_UPDATEITEM, SHCNE_ASSOCCHANGED] {
        let (f, x) = if e == SHCNE_UPDATEITEM { (SHCNF_PATHW, p.as_ptr().cast()) } else { (0, std::ptr::null()) };
        unsafe { SHChangeNotify(e as i32, f | SHCNF_FLUSHNOWAIT, x, std::ptr::null()) };
    }
}

fn unc_of(c: &Connection) -> String {
    let mut u = format!("\\\\{}\\{}", c.host(), c.extra.smb_share.as_deref().unwrap_or_default().trim().trim_matches(['\\', '/']));
    let r = c.root().replace('/', "\\");
    if !r.is_empty() {
        u += &format!("\\{r}");
    }
    u
}
fn smb_user(c: &Connection) -> String {
    match c.extra.smb_domain.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) if !c.user().is_empty() => format!("{d}\\{}", c.user()),
        _ => c.user().into(),
    }
}
/// Nazwa udziału jest częścią adresu dysku, więc musi być stała i prosta.
fn share_name(label: &str, c: &Connection) -> String {
    let n: String = label.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).take(24).collect();
    format!("{}-{}{SUFFIX}", n.trim_matches('-'), &c.id.simple().to_string()[..6])
}

#[derive(Default)]
pub struct Host {
    srv: tokio::sync::OnceCell<Arc<smb::Server>>,
}
pub struct Handle {
    letter: char,
    unc: String,
    share: String,
}
impl Host {
    /// Podłącza dysk. Bez `vol` jest to udział Windows, podłączany bezpośrednio.
    pub async fn attach(
        &self, letter: Option<char>, label: &str, c: &Connection, pass: &str, vol: Option<Arc<Volume>>,
    ) -> Result<Handle> {
        let letter = letter.ok_or_else(|| Error::Other("brak wolnych liter dysków".into()))?;
        let icon = Some(c.protocol.icon());
        let mut h = Handle { letter, unc: unc_of(c), share: String::new() };
        let (mut user, mut pass, mut port) = (smb_user(c), pass.to_string(), None);
        if let Some(vol) = vol {
            let srv = self.srv.get_or_try_init(smb::Server::start).await?;
            h.share = share_name(label, c);
            h.unc = format!("\\\\{}\\{}", srv.addr.ip(), h.share);
            srv.add(smb::Share::new(&h.share, label, vol));
            (user, pass, port) = (srv.user.clone(), srv.pass.clone(), Some(srv.addr.port()));
        }
        let (unc, label) = (h.unc.clone(), label.to_string());
        let r = tokio::task::spawn_blocking(move || {
            set_label(&unc, Some(&label));
            connect(letter, &unc, &user, &pass, port, icon)
        })
        .await
        .map_err(|e| Error::Other(e.to_string()))
        .and_then(|r| r);
        if let Err(e) = r {
            self.release(&h);
            return Err(e);
        }
        // Menu „xDrives SSH” ma się pokazywać tylko tam, gdzie naprawdę jest powłoka.
        if c.protocol == Protocol::Sftp {
            write_hook_map(letter, c);
        }
        Ok(h)
    }
    pub async fn detach(&self, h: &Handle) {
        let (letter, unc, alive) = (h.letter, h.unc.clone(), h.alive());
        let _ = tokio::task::spawn_blocking(move || {
            // Użytkownik mógł już odłączyć dysk w Eksploratorze i użyć litery do czegoś innego.
            if alive {
                disconnect(letter);
            }
            set_label(&unc, None);
            restore_icon(letter);
            remove_hook_map(letter);
        })
        .await;
    }
    /// Sprząta po dysku, gdy wszystko już wysłano.
    pub fn release(&self, h: &Handle) {
        if let Some(s) = self.srv.get() {
            s.remove(&h.share);
        }
    }
}
impl Handle {
    pub fn place(&self) -> String {
        format!("{}:", self.letter)
    }
    pub fn alive(&self) -> bool {
        remote_of(self.letter).is_some_and(|r| r.eq_ignore_ascii_case(&self.unc))
    }
    pub fn space(&self) -> Option<(u64, u64)> {
        space(self.letter)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn names() {
        let mut c = Connection::new(Protocol::Smb);
        c.host = Some("nas".into());
        c.extra.smb_share = Some("\\dane".into());
        c.remote_path = "/a/b/".into();
        assert_eq!(unc_of(&c), r"\\nas\dane\a\b");
        let n = share_name("Mój NAS", &c);
        assert!(n.starts_with("M-j-NAS-") && n.ends_with("_xd"));
    }
    use super::*;
    use crate::config::Protocol;
    /// Cudza ikona wraca po odłączeniu, a brak ikony zostaje brakiem.
    #[test]
    fn ikona_wraca() {
        let (l, k) = ('B', icon_key('B'));
        if reg_get(&k, "").is_some() {
            return;
        }
        set_icon(l, "nasza.exe,-2");
        assert_eq!(reg_get(&k, "").unwrap(), "nasza.exe,-2");
        restore_icon(l);
        assert_eq!(reg_get(&k, ""), None);
        reg_set(&k, "", "cudza.exe,3");
        set_icon(l, "nasza.exe,-2");
        set_icon(l, "nasza.exe,-2");
        assert_eq!(reg_get(&k, "").unwrap(), "nasza.exe,-2");
        restore_icon(l);
        assert_eq!(reg_get(&k, "").unwrap(), "cudza.exe,3");
        assert_eq!(reg_get(&k, SAVED), None);
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide("Software\\Classes\\Applications\\Explorer.exe\\Drives\\B").as_ptr()) };
    }
}
