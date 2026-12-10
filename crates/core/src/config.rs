//! Zapisane połączenia i hasła. Format zgodny z poprzednią wersją programu.
use crate::{Error, Result};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use hkdf::Hkdf;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    Sftp,
    Webdav,
    Ftp,
    Ftps,
    Smb,
    GoogleDrive,
    OneDrive,
    Dropbox,
    S3,
}
impl Protocol {
    /// Numer ikony dysku w zasobach programu (patrz `crates/app/build.rs`).
    pub fn icon(self) -> u16 {
        match self {
            Self::Sftp => 2,
            Self::Webdav => 3,
            Self::Ftp => 4,
            Self::Ftps => 5,
            Self::Smb => 6,
            Self::S3 => 7,
            Self::GoogleDrive => 8,
            Self::OneDrive => 9,
            Self::Dropbox => 10,
        }
    }
    pub const ALL: [Protocol; 9] = [
        Self::Sftp, Self::Webdav, Self::Ftp, Self::Ftps, Self::Smb, Self::S3, Self::GoogleDrive, Self::OneDrive,
        Self::Dropbox,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Sftp => "SFTP",
            Self::Webdav => "WebDAV",
            Self::Ftp => "FTP",
            Self::Ftps => "FTPS",
            Self::Smb => "SMB",
            Self::GoogleDrive => "Google Drive",
            Self::OneDrive => "OneDrive",
            Self::Dropbox => "Dropbox",
            Self::S3 => "S3",
        }
    }
    pub fn oauth(self) -> bool {
        matches!(self, Self::GoogleDrive | Self::OneDrive | Self::Dropbox)
    }
    pub fn port(self) -> Option<u16> {
        match self {
            Self::Sftp => Some(22),
            Self::Webdav => Some(443),
            Self::Ftp | Self::Ftps => Some(21),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Extra {
    pub private_key_path: Option<String>,
    pub use_agent: bool,
    pub known_hosts_strict: bool,
    pub webdav_https: bool,
    pub smb_share: Option<String>,
    pub smb_domain: Option<String>,
    pub bucket: Option<String>,
    pub region: Option<String>,
    pub endpoint: Option<String>,
    pub path_style: bool,
    pub access_key_id: Option<String>,
    pub oauth_client_id: Option<String>,
    pub oauth_client_secret: Option<String>,
    pub oauth_tenant: Option<String>,
    pub cache_ttl_ms: Option<u64>,
    pub chunk_size: Option<u64>,
    pub cache_size_mb: Option<u64>,
    /// Nowe w 2.0: akceptuj certyfikat, któremu system nie ufa.
    pub insecure_tls: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Connection {
    pub id: Uuid,
    pub name: String,
    pub protocol: Protocol,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub remote_path: String,
    #[serde(default)]
    pub mount_point: String,
    #[serde(default)]
    pub readonly: bool,
    #[serde(default)]
    pub autostart: bool,
    #[serde(default)]
    pub extra: Extra,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}
impl Connection {
    pub fn new(protocol: Protocol) -> Self {
        let now = crate::time::rfc3339(crate::backend::now());
        Self {
            id: Uuid::new_v4(),
            name: String::new(),
            protocol,
            host: None,
            port: protocol.port(),
            username: None,
            remote_path: String::new(),
            mount_point: String::new(),
            readonly: false,
            autostart: true,
            extra: Extra { webdav_https: true, path_style: false, ..Default::default() },
            created_at: now.clone(),
            updated_at: now,
        }
    }
    pub fn letter(&self) -> Option<char> {
        let mut c = self.mount_point.chars();
        let l = c.next().filter(char::is_ascii_alphabetic)?.to_ascii_uppercase();
        (c.next().is_none_or(|x| x == ':')).then_some(l)
    }
    pub fn host(&self) -> &str {
        self.host.as_deref().unwrap_or_default().trim()
    }
    pub fn user(&self) -> &str {
        self.username.as_deref().unwrap_or_default()
    }
    /// Katalog zdalny bez ukośników na brzegach.
    pub fn root(&self) -> &str {
        self.remote_path.trim().trim_matches('/')
    }
    /// Ścieżka lokalna (np. `S:\katalog\plik`) na katalog zdalny odpowiadający literze `letter`.
    /// `None`, gdy ścieżka nie leży na tej literze. Windows akceptuje `/` i `\\?\`.
    pub fn remote_for(&self, letter: char, local: &str) -> Option<String> {
        let p = local_path(local);
        let mut ch = p.chars();
        if !ch.next()?.eq_ignore_ascii_case(&letter) || ch.next()? != ':' {
            return None;
        }
        let mut parts: Vec<&str> = Vec::new();
        for part in p[2..].split('\\') {
            match part {
                "" | "." => {}
                ".." => drop(parts.pop()),
                part => parts.push(part),
            }
        }
        let root = self.root();
        let mut out = String::from("/");
        out.push_str(root);
        if !parts.is_empty() {
            if !root.is_empty() {
                out.push('/');
            }
            // Na serwerze nazwy mogą mieć znaki, których Windows nie dopuszcza.
            out.push_str(&crate::vfs::names::to_remote(&parts.join("/")));
        }
        Some(out)
    }
    /// To samo, ale dla litery zapisanej w konfiguracji dysku.
    pub fn local_to_remote(&self, local: &str) -> Option<String> {
        self.remote_for(self.letter()?, local)
    }
    /// Krótki opis pod nazwą dysku.
    pub fn endpoint(&self) -> String {
        match self.protocol {
            Protocol::S3 => self.extra.bucket.clone().unwrap_or_default(),
            p if p.oauth() => String::new(),
            Protocol::Smb => format!("\\\\{}\\{}", self.host(), self.extra.smb_share.as_deref().unwrap_or_default()),
            _ if self.user().is_empty() => self.host().into(),
            _ => format!("{}@{}", self.user(), self.host()),
        }
    }
}

/// Hasła i tokeny; trzymane w Menedżerze poświadczeń Windows.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Secrets {
    pub password: Option<String>,
    pub private_key: Option<String>,
    pub passphrase: Option<String>,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub token_expires_at: Option<String>,
    pub secret_key: Option<String>,
    pub session_token: Option<String>,
}
impl std::fmt::Debug for Secrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secrets(…)")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// "auto", "pl", "en"
    pub language: String,
    pub start_minimized: bool,
    pub autostart_app: bool,
    pub notify_on_error: bool,
    pub notify_on_mount: bool,
    /// Sprawdzaj raz dziennie, czy jest nowa wersja.
    pub check_updates: bool,
    /// Wersja, której użytkownik nie chce już widzieć.
    pub skip_version: String,
    pub default_cache_size_mb: u64,
    /// "auto", "light", "dark"
    pub theme: String,
    /// Pola poprzedniej wersji, których już nie używamy, ale zachowujemy.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            language: "auto".into(),
            start_minimized: false,
            autostart_app: false,
            notify_on_error: true,
            notify_on_mount: false,
            check_updates: true,
            skip_version: String::new(),
            default_cache_size_mb: 4096,
            theme: "auto".into(),
            other: Default::default(),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Stored {
    pub version: u32,
    pub settings: Settings,
    pub connections: Vec<Connection>,
}
impl Default for Stored {
    fn default() -> Self {
        Self { version: 2, settings: Settings::default(), connections: vec![] }
    }
}

/// Katalog domowy użytkownika.
#[cfg(unix)]
pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}
#[cfg(target_os = "linux")]
fn xdg(var: &str, or: &str) -> PathBuf {
    // Specyfikacja każe pomijać ścieżki względne.
    std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(or))
}

/// Ujednolica ścieżkę Windows: bez cudzysłowów i `\\?\`, ze zwykłymi ukośnikami i bez
/// końcowych `\`, żeby dało się ją porównać z literą dysku.
pub(crate) fn local_path(s: &str) -> String {
    let s = s.trim().trim_matches('"').trim();
    let s = s.strip_prefix(r"\\?\").or_else(|| s.strip_prefix("//?/")).unwrap_or(s);
    s.replace('/', "\\").trim_end_matches('\\').to_string()
}

/// Katalog danych programu. Zmienna XDRIVES_DATA przenosi go np. na czas testów.
pub fn data_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("XDRIVES_DATA") {
        return p.into();
    }
    #[cfg(windows)]
    {
        let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        base.join("xDrives").join("xDrives").join("data")
    }
    #[cfg(target_os = "macos")]
    {
        home().join("Library/Application Support/dev.xDrives.xDrives")
    }
    #[cfg(target_os = "linux")]
    {
        xdg("XDG_DATA_HOME", ".local/share").join("xdrives")
    }
}
/// Cache leży w LocalAppData: nie powinien wędrować w profilu mobilnym.
pub fn cache_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("XDRIVES_DATA") {
        return PathBuf::from(p).join("cache");
    }
    #[cfg(windows)]
    {
        let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        base.join("xDrives").join("cache2")
    }
    #[cfg(target_os = "macos")]
    {
        home().join("Library/Caches/dev.xDrives.xDrives/cache2")
    }
    #[cfg(target_os = "linux")]
    {
        xdg("XDG_CACHE_HOME", ".cache").join("xdrives/cache2")
    }
}
fn file() -> PathBuf {
    data_dir().join("config.json.enc")
}
const MAGIC: &[u8; 8] = b"xDrives1";

#[cfg(target_os = "linux")]
fn machine_id() -> Option<String> {
    let s = std::fs::read_to_string("/etc/machine-id").or_else(|_| std::fs::read_to_string("/var/lib/dbus/machine-id")).ok()?;
    Some(s.trim().into()).filter(|s: &String| !s.is_empty())
}
#[cfg(target_os = "macos")]
fn machine_id() -> Option<String> {
    let mut id = [0u8; 16];
    let wait = libc::timespec { tv_sec: 2, tv_nsec: 0 };
    let ok = unsafe { libc::gethostuuid(id.as_mut_ptr(), &wait) } == 0;
    ok.then(|| Uuid::from_bytes(id).to_string())
}
fn hostname() -> Vec<String> {
    let mut v = vec![];
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::SystemInformation::*;
        for k in [ComputerNamePhysicalDnsHostname, ComputerNameDnsHostname, ComputerNamePhysicalNetBIOS] {
            let mut b = [0u16; 256];
            let mut n = 256u32;
            if GetComputerNameExW(k, b.as_mut_ptr(), &mut n) != 0 {
                v.push(String::from_utf16_lossy(&b[..n as usize]));
            }
        }
    }
    #[cfg(unix)]
    {
        // Nazwa komputera potrafi się zmienić z siecią, więc szyfrujemy stałym identyfikatorem,
        // a nazwy służą tylko do wczytania pliku z poprzedniej wersji.
        v.extend(machine_id());
        let mut b = [0u8; 256];
        if unsafe { libc::gethostname(b.as_mut_ptr().cast(), b.len() - 1) } == 0 {
            let n = String::from_utf8_lossy(&b).trim_end_matches('\0').to_string();
            v.push(n.trim_end_matches(".local").into());
            v.push(n);
        }
    }
    v.extend(std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")));
    v.dedup();
    v
}
fn keys() -> Vec<[u8; 32]> {
    let user = std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_default();
    let mut v: Vec<[u8; 32]> = vec![];
    for h in hostname() {
        let hk = Hkdf::<Sha256>::new(Some(b"xdrives-config-v1"), format!("xdrives|{h}|{user}").as_bytes());
        let mut k = [0; 32];
        if hk.expand(b"config-key", &mut k).is_ok() && !v.contains(&k) {
            v.push(k);
        }
    }
    v
}
pub fn load() -> Result<Stored> {
    load_from(&file())
}
/// Nowy plik, którego nie przeczytają inni użytkownicy komputera.
fn private(p: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(p)
}
fn seal(j: &[u8]) -> Result<Vec<u8>> {
    let k = *keys().first().ok_or_else(|| Error::Other("brak nazwy komputera".into()))?;
    let mut b = MAGIC.to_vec();
    let mut rnd = [0u8; 28];
    rand::thread_rng().fill_bytes(&mut rnd);
    b.extend(rnd);
    let c = Aes256Gcm::new(&k.into());
    b.extend(c.encrypt(Nonce::from_slice(&rnd[16..]), j).map_err(|_| Error::Other("szyfrowanie".into()))?);
    Ok(b)
}
fn unseal(b: &[u8]) -> Option<Vec<u8>> {
    if b.len() < 36 || &b[..8] != MAGIC {
        return None;
    }
    keys().into_iter().find_map(|k| Aes256Gcm::new(&k.into()).decrypt(Nonce::from_slice(&b[24..36]), &b[36..]).ok())
}
fn load_from(p: &Path) -> Result<Stored> {
    let b = match std::fs::read(p) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Stored::default()),
        Err(e) => return Err(e.into()),
    };
    if b.iter().find(|c| !c.is_ascii_whitespace()) == Some(&b'{') {
        return Ok(serde_json::from_slice(&b)?);
    }
    if b.len() < 36 || &b[..8] != MAGIC {
        return Err(Error::Other("nieznany format pliku konfiguracji".into()));
    }
    if let Some(j) = unseal(&b) {
        return Ok(serde_json::from_slice(&j)?);
    }
    Err(Error::Other("nie można odszyfrować konfiguracji (utworzona na innym komputerze lub koncie)".into()))
}
pub fn save(s: &Stored) -> Result<()> {
    let j = serde_json::to_vec(s)?;
    let b = seal(&j)?;
    let f = file();
    std::fs::create_dir_all(data_dir())?;
    let tmp = f.with_extension("tmp");
    {
        use std::io::Write;
        let mut o = private(&tmp)?;
        o.write_all(&b)?;
        o.sync_all()?;
    }
    std::fs::rename(&tmp, &f)?;
    Ok(())
}

fn entry(id: Uuid) -> Result<keyring::Entry> {
    // Testowy katalog danych nie może dotykać prawdziwych haseł.
    let svc = if std::env::var_os("XDRIVES_DATA").is_some() { "dev.xdrives.test" } else { "dev.xdrives.app" };
    keyring::Entry::new(svc, &id.to_string()).map_err(|e| Error::Other(e.to_string()))
}
pub fn secrets(id: Uuid) -> Result<Secrets> {
    let split = |s: String| -> Result<Secrets> { Ok(serde_json::from_str(&s)?) };
    #[cfg(target_os = "linux")]
    if let Ok(b) = std::fs::read(kept(id)) {
        let j = unseal(&b).ok_or_else(|| Error::Other("uszkodzone dane logowania".into()))?;
        return split(String::from_utf8_lossy(&j).into_owned());
    }
    let e = entry(id)?;
    match e.get_password() {
        Ok(s) => split(s),
        Err(keyring::Error::NoEntry) => Ok(Secrets::default()),
        // Za długie na jeden wpis (klucz prywatny): zapisane w pliku szyfrowanym kluczem z wpisu.
        Err(keyring::Error::BadEncoding(_)) => {
            let k = e.get_secret().map_err(|e| Error::Other(e.to_string()))?;
            split(String::from_utf8(open_big(id, &k)?).map_err(|e| Error::Other(e.to_string()))?)
        }
        Err(e) => Err(Error::Other(e.to_string())),
    }
}
fn big(id: Uuid) -> PathBuf {
    data_dir().join(format!("{id}.key"))
}
fn open_big(id: Uuid, k: &[u8]) -> Result<Vec<u8>> {
    let b = std::fs::read(big(id))?;
    let bad = || Error::Other("uszkodzone dane logowania".into());
    if k.len() != 34 || b.len() < 12 {
        return Err(bad());
    }
    let c = Aes256Gcm::new_from_slice(&k[2..]).map_err(|_| bad())?;
    c.decrypt(Nonce::from_slice(&b[..12]), &b[12..]).map_err(|_| bad())
}
pub fn set_secrets(id: Uuid, s: &Secrets) -> Result<()> {
    let j = serde_json::to_string(s)?;
    let e = entry(id)?;
    #[cfg(target_os = "linux")]
    {
        // Nie każdy Linux ma pęk kluczy; wtedy hasła leżą w zaszyfrowanym pliku.
        match e.set_password(&j) {
            Ok(()) => drop(std::fs::remove_file(kept(id))),
            Err(x) => {
                tracing::warn!("pęk kluczy niedostępny ({x}), zapisuję w pliku");
                use std::io::Write;
                std::fs::create_dir_all(data_dir())?;
                private(&kept(id))?.write_all(&seal(j.as_bytes())?)?;
            }
        }
        return Ok(());
    }
    #[cfg(not(target_os = "linux"))]
    set_native(id, e, j)
}
#[cfg(target_os = "linux")]
fn kept(id: Uuid) -> PathBuf {
    data_dir().join(format!("{id}.secret"))
}
#[cfg(not(target_os = "linux"))]
fn set_native(id: Uuid, e: keyring::Entry, j: String) -> Result<()> {
    // Wpis w Menedżerze poświadczeń mieści 2560 bajtów w UTF-16.
    if !cfg!(windows) || j.encode_utf16().count() * 2 <= 2560 {
        let _ = std::fs::remove_file(big(id));
        return e.set_password(&j).map_err(|e| Error::Other(e.to_string()));
    }
    // 0xD800 na początku to niepoprawny UTF-16: po tym rozpoznajemy klucz przy odczycie.
    let mut k = vec![0x00, 0xD8];
    let mut r = [0u8; 44];
    rand::thread_rng().fill_bytes(&mut r);
    k.extend(&r[..32]);
    k[2] = b'a';
    k[3] = 0;
    let c = Aes256Gcm::new_from_slice(&k[2..]).map_err(|_| Error::Unsupported)?;
    let mut out = r[32..].to_vec();
    out.extend(c.encrypt(Nonce::from_slice(&r[32..]), j.as_bytes()).map_err(|_| Error::Unsupported)?);
    std::fs::create_dir_all(data_dir())?;
    std::fs::write(big(id), out)?;
    e.set_secret(&k).map_err(|e| Error::Other(e.to_string()))
}
pub fn delete_secrets(id: Uuid) {
    let _ = std::fs::remove_file(big(id));
    #[cfg(target_os = "linux")]
    let _ = std::fs::remove_file(kept(id));
    if let Ok(e) = entry(id) {
        let _ = e.delete_credential();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        let d = std::env::temp_dir().join(format!("xd_cfg_{}", std::process::id()));
        std::env::set_var("XDRIVES_DATA", &d);
        let mut s = Stored::default();
        let mut c = Connection::new(Protocol::Sftp);
        c.name = "Zażółć".into();
        s.settings.other.insert("keepalive_secs".into(), 30.into());
        s.connections.push(c.clone());
        save(&s).unwrap();
        let t = load().unwrap();
        assert_eq!(t.connections, s.connections);
        assert_eq!(t.settings, s.settings);
        for n in [10, 6000] {
            let x = Secrets { private_key: Some("k".repeat(n)), ..Default::default() };
            set_secrets(c.id, &x).unwrap();
            assert!(secrets(c.id).unwrap() == x);
        }
        delete_secrets(c.id);
        // Linux bez pęku kluczy nie potrafi stwierdzić, że wpisu już nie ma.
        assert!(secrets(c.id).map_or(cfg!(target_os = "linux"), |x| x == Secrets::default()));
        std::fs::remove_dir_all(d).unwrap();
    }
    /// Ścieżka na dysku zamienia się na katalog na serwerze, również z `\\?\`, `/` i `..`.
    #[test]
    fn lokalna_na_zdalna() {
        let mut c = Connection::new(Protocol::Sftp);
        c.mount_point = "S:".into();
        c.remote_path = "/home/seb/".into();
        assert_eq!(c.local_to_remote(r"S:\").as_deref(), Some("/home/seb"));
        assert_eq!(c.local_to_remote("s:").as_deref(), Some("/home/seb"));
        assert_eq!(c.local_to_remote(r"S:\var\www").as_deref(), Some("/home/seb/var/www"));
        assert_eq!(c.local_to_remote("S:/var/www/").as_deref(), Some("/home/seb/var/www"));
        assert_eq!(c.local_to_remote(r"\\?\S:\a\..\b").as_deref(), Some("/home/seb/b"));
        assert_eq!(c.local_to_remote(r#""S:\a b""#).as_deref(), Some("/home/seb/a b"));
        assert_eq!(c.local_to_remote(r"T:\var"), None);
        // Bez katalogu domowego, jak przy dysku całego serwera.
        c.remote_path = String::new();
        assert_eq!(c.local_to_remote(r"S:\").as_deref(), Some("/"));
        assert_eq!(c.local_to_remote(r"S:\a").as_deref(), Some("/a"));
        // Litera nadana przy podłączaniu, gdy w konfiguracji jej nie ma.
        c.mount_point = String::new();
        assert_eq!(c.remote_for('Q', r"Q:\a").as_deref(), Some("/a"));
    }
}
