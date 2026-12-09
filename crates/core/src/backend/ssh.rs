//! Połączenie SSH: klucz serwera, logowanie. Używane przez SFTP i konsolę.
use crate::config::{Connection, Secrets};
use crate::{Error, Result};
use parking_lot::Mutex;
use russh::client::{self, AuthResult, Handle, KeyboardInteractiveAuthResponse};
use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::keys::{decode_secret_key, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::MethodKind;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Zapamiętane klucze serwerów.
pub struct HostKeys {
    file: PathBuf,
    map: Mutex<BTreeMap<String, String>>,
    /// Klucze, które serwer przedstawił, ale użytkownik jeszcze ich nie zaakceptował.
    offered: Mutex<BTreeMap<String, String>>,
}
impl HostKeys {
    pub fn load(file: PathBuf) -> Self {
        let map = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self { file, map: Mutex::new(map), offered: Mutex::default() }
    }
    fn save(&self) {
        if let Ok(j) = serde_json::to_vec_pretty(&*self.map.lock()) {
            if let Some(d) = self.file.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(&self.file, j);
        }
    }
    /// Użytkownik ufa kluczowi, który serwer ostatnio przedstawił.
    pub fn trust(&self, host: &str) {
        let k = self.offered.lock().remove(host);
        if let Some(k) = k {
            self.map.lock().insert(host.into(), k);
            self.save();
        }
    }
    fn check(&self, host: &str, key: &str, strict: bool) -> Result<()> {
        let known = self.map.lock().get(host).cloned();
        let msg = match known {
            Some(k) if k == key => return Ok(()),
            None if !strict => {
                self.map.lock().insert(host.into(), key.into());
                self.save();
                return Ok(());
            }
            None => format!("nieznany klucz serwera: {key}"),
            Some(k) => format!("klucz serwera zmienił się z {k} na {key}"),
        };
        self.offered.lock().insert(host.into(), key.into());
        Err(Error::HostKey(msg))
    }
}
pub fn host_id(c: &Connection) -> String {
    format!("{}:{}", c.host().to_lowercase(), c.port.unwrap_or(22))
}

pub struct Client {
    hosts: Arc<HostKeys>,
    id: String,
    strict: bool,
    refused: Arc<Mutex<Option<Error>>>,
}
impl client::Handler for Client {
    type Error = russh::Error;
    async fn check_server_key(&mut self, k: &PublicKeyOrCertificate) -> std::result::Result<bool, russh::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = k else { return Ok(false) };
        let s = format!("{} {}", key.algorithm(), key.fingerprint(HashAlg::Sha256));
        match self.hosts.check(&self.id, &s, self.strict) {
            Ok(()) => Ok(true),
            Err(e) => {
                *self.refused.lock() = Some(e);
                Ok(false)
            }
        }
    }
}
pub fn err(e: russh::Error) -> Error {
    match e {
        russh::Error::Keys(e) => Error::Auth(e.to_string()),
        e => Error::Net(e.to_string()),
    }
}

pub async fn connect(c: &Connection, s: &Secrets, hosts: &Arc<HostKeys>) -> Result<Handle<Client>> {
    let id = host_id(c);
    let mut pref = russh::Preferred::DEFAULT;
    let known = hosts.map.lock().get(&id).cloned();
    if let Some(k) = known {
        // Serwer ma kilka kluczy: prosimy o ten, który już znamy.
        let alg = k.split(' ').next().unwrap_or_default().to_string();
        let rsa = alg.contains("rsa");
        let mut v = pref.key.to_vec();
        v.sort_by_key(|a| !(a.as_str() == alg || (rsa && a.clone().is_rsa())));
        pref.key = v.into();
    }
    let cfg = client::Config {
        window_size: 16 << 20,
        maximum_packet_size: 65535,
        channel_buffer_size: 1024,
        keepalive_interval: Some(Duration::from_secs(15)),
        keepalive_max: 3,
        nodelay: true,
        preferred: pref,
        ..Default::default()
    };
    let refused = Arc::new(Mutex::new(None));
    let h = Client { hosts: hosts.clone(), id, strict: c.extra.known_hosts_strict, refused: refused.clone() };
    let addr = (c.host().to_string(), c.port.unwrap_or(22));
    let r = tokio::time::timeout(Duration::from_secs(20), client::connect(Arc::new(cfg), addr, h)).await;
    let mut h = match r {
        Err(_) => return Err(Error::Net("serwer nie odpowiada".into())),
        Ok(Ok(h)) => h,
        Ok(Err(e)) => return Err(refused.lock().take().unwrap_or_else(|| err(e))),
    };
    match tokio::time::timeout(Duration::from_secs(40), login(&mut h, c, s)).await {
        Ok(r) => r.map(|()| h),
        Err(_) => Err(Error::Net("serwer nie odpowiada przy logowaniu".into())),
    }
}

async fn login(h: &mut Handle<Client>, c: &Connection, s: &Secrets) -> Result<()> {
    let user = c.user().to_string();
    let mut allowed = match h.authenticate_none(&user).await.map_err(err)? {
        AuthResult::Success => return Ok(()),
        AuthResult::Failure { remaining_methods, .. } => remaining_methods,
    };
    let mut why = String::new();
    let mut keys = vec![];
    let some = |x: &Option<String>| x.clone().filter(|x| !x.trim().is_empty());
    let pass = some(&s.passphrase);
    if let Some(k) = some(&s.private_key) {
        keys.push(decode_secret_key(&k, pass.as_deref()).map_err(|e| Error::Auth(format!("klucz prywatny: {e}")))?);
    }
    if let Some(p) = some(&c.extra.private_key_path) {
        let t = std::fs::read_to_string(&p).map_err(|e| Error::Auth(format!("{p}: {e}")))?;
        keys.push(decode_secret_key(&t, pass.as_deref()).map_err(|e| Error::Auth(format!("{p}: {e}")))?);
    }
    let password = some(&s.password);
    if keys.is_empty() && password.is_none() {
        // Nic nie podano: spróbuj domyślnych kluczy użytkownika, jak zwykły klient ssh.
        if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
            for n in ["id_ed25519", "id_ecdsa", "id_rsa"] {
                let p = PathBuf::from(&home).join(".ssh").join(n);
                keys.extend(std::fs::read_to_string(p).ok().and_then(|t| decode_secret_key(&t, pass.as_deref()).ok()));
            }
        }
    }
    let rsa = h.best_supported_rsa_hash().await.map_err(err)?.flatten();
    if allowed.contains(&MethodKind::PublicKey) {
        for k in keys {
            let k = PrivateKeyWithHashAlg::new(Arc::new(k), rsa);
            match h.authenticate_publickey(&user, k).await.map_err(err)? {
                AuthResult::Success => return Ok(()),
                AuthResult::Failure { remaining_methods, .. } => allowed = remaining_methods,
            }
            why = "serwer odrzucił klucz".into();
        }
        if c.extra.use_agent || password.is_none() {
            match agent(h, &user, rsa).await {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(e) if c.extra.use_agent => why = e,
                Err(_) => {}
            }
        }
    }
    if let Some(p) = password {
        if allowed.contains(&MethodKind::Password) {
            match h.authenticate_password(&user, &p).await.map_err(err)? {
                AuthResult::Success => return Ok(()),
                AuthResult::Failure { remaining_methods, .. } => allowed = remaining_methods,
            }
            why = "błędna nazwa użytkownika lub hasło".into();
        }
        if allowed.contains(&MethodKind::KeyboardInteractive) {
            let mut r = h.authenticate_keyboard_interactive_start(&user, None).await.map_err(err)?;
            for _ in 0..4 {
                match r {
                    KeyboardInteractiveAuthResponse::Success => return Ok(()),
                    KeyboardInteractiveAuthResponse::Failure { .. } => break,
                    KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                        let a = prompts.iter().map(|q| if q.echo { user.clone() } else { p.clone() }).collect();
                        r = h.authenticate_keyboard_interactive_respond(a).await.map_err(err)?;
                    }
                }
            }
            why = "błędna nazwa użytkownika lub hasło".into();
        }
    }
    if h.is_closed() && why.is_empty() {
        return Err(Error::Net("serwer zamknął połączenie".into()));
    }
    Err(Error::Auth(if why.is_empty() { "podaj hasło albo klucz".into() } else { why }))
}

#[cfg(windows)]
async fn agent(h: &mut Handle<Client>, user: &str, rsa: Option<HashAlg>) -> std::result::Result<bool, String> {
    let mut last = "agent SSH nie działa".to_string();
    if let Ok(a) = AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await {
        match agent_try(h, user, rsa, a.dynamic()).await {
            Ok(true) => return Ok(true),
            Ok(false) => last = "serwer odrzucił klucze z agenta".into(),
            Err(e) => last = e,
        }
    }
    if let Ok(a) = AgentClient::connect_pageant().await {
        match agent_try(h, user, rsa, a.dynamic()).await {
            Ok(true) => return Ok(true),
            Ok(false) => last = "serwer odrzucił klucze z agenta".into(),
            Err(e) => last = e,
        }
    }
    Err(last)
}
#[cfg(unix)]
async fn agent(h: &mut Handle<Client>, user: &str, rsa: Option<HashAlg>) -> std::result::Result<bool, String> {
    let a = AgentClient::connect_env().await.map_err(|e| e.to_string())?;
    agent_try(h, user, rsa, a.dynamic()).await
}
async fn agent_try(
    h: &mut Handle<Client>, user: &str, rsa: Option<HashAlg>, mut a: AgentClient<Box<dyn AgentStream + Send + Unpin>>,
) -> std::result::Result<bool, String> {
    let ids = a.request_identities().await.map_err(|e| e.to_string())?;
    // Serwery zwykle zrywają połączenie po kilku nieudanych kluczach.
    for id in ids.into_iter().take(5) {
        let russh::keys::agent::AgentIdentity::PublicKey { key, .. } = id else { continue };
        let alg = if key.algorithm().is_rsa() { rsa } else { None };
        match h.authenticate_publickey_with(user, key, alg, &mut a).await {
            Ok(AuthResult::Success) => return Ok(true),
            Ok(_) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(false)
}

pub enum Input {
    Data(Vec<u8>),
    Size(u32, u32),
}
/// Interaktywna powłoka w katalogu dysku.
pub async fn shell(
    c: &Connection, s: &Secrets, hosts: &Arc<HostKeys>, size: (u32, u32), mut input: tokio::sync::mpsc::Receiver<Input>,
    out: impl Fn(&[u8]),
) -> Result<()> {
    use russh::{ChannelMsg, Pty};
    let h = connect(c, s, hosts).await?;
    let mut ch = h.channel_open_session().await.map_err(err)?;
    let modes = [(Pty::IUTF8, 1), (Pty::TTY_OP_ISPEED, 38400), (Pty::TTY_OP_OSPEED, 38400)];
    ch.request_pty(false, "xterm-256color", size.0, size.1, 0, 0, &modes).await.map_err(err)?;
    let dir = c.remote_path.trim();
    if dir.trim_matches('/').is_empty() {
        ch.request_shell(false).await.map_err(err)?;
    } else {
        let q = dir.replace('\'', "'\\''");
        ch.exec(false, format!("cd '{q}' 2>/dev/null; exec \"${{SHELL:-/bin/sh}}\" -l")).await.map_err(err)?;
    }
    loop {
        tokio::select! {
            m = ch.wait() => match m {
                Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => out(&data),
                Some(ChannelMsg::Close) | None => return Ok(()),
                _ => {}
            },
            i = input.recv() => match i {
                Some(Input::Data(b)) => ch.data_bytes(b).await.map_err(err)?,
                Some(Input::Size(w, h)) => ch.window_change(w, h, 0, 0).await.map_err(err)?,
                None => return Ok(()),
            },
        }
    }
}
