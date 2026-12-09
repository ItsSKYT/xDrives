//! Konsola SSH: `xdrives --ssh <id>`.
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix::{Con, Half};
#[cfg(windows)]
use windows::{Con, Half};

use std::sync::Arc;
use xdrives_core::backend::ssh::{self, Input};
use xdrives_core::config::{self, Connection, Protocol};
use xdrives_core::{mount, Error, Result};

pub fn run(id: &str) {
    let con = Con::new();
    if let Err(e) = start(id, con) {
        fail(&con, &e);
    }
    con.restore();
}
/// Konsola SSH w katalogu dysku: `xdrives --ssh-here [ścieżka]`. Kod wyjścia 2 znaczy
/// „to nie jest nasz dysk” — hook powłoki przerywa wtedy po cichu.
pub fn here(arg: Option<&str>) -> i32 {
    let con = Con::new();
    if let Ok(st) = config::load() {
        crate::i18n::set(&st.settings.language);
    }
    crate::sys::write_exe_path();
    let mut paths: Vec<String> = Vec::new();
    if let Some(p) = arg.map(str::trim).filter(|p| !p.is_empty()) {
        paths.push(p.to_string());
    }
    if let Ok(cwd) = std::env::current_dir() {
        paths.push(cwd.to_string_lossy().into_owned());
    }
    // Hook cmd.exe ma katalog tylko w treści polecenia (np. `cd /d S:\dane`).
    #[cfg(windows)]
    if let Ok(cmd) = std::env::var("CMDCMDLINE") {
        paths.extend(windows::paths_from_cmdline(&cmd));
    }
    let found = paths.iter().find_map(|p| mount::mount_at(p).map(|t| (p.clone(), t)));
    let Some((path, (c, remote))) = found else {
        con.write(crate::i18n::t("To nie jest dysk xDrives.\r\n", "This is not an xDrives drive.\r\n").as_bytes());
        return 2;
    };
    if c.protocol != Protocol::Sftp {
        con.write(crate::i18n::t("Ten dysk nie ma powłoki SSH.\r\n", "This drive has no SSH shell.\r\n").as_bytes());
        return 2;
    }
    tracing::info!("konsola SSH: {path} → {remote}");
    match session(c, Some(remote), con) {
        Ok(()) => 0,
        Err(e) => {
            fail(&con, &e);
            con.restore();
            1
        }
    }
}
fn fail(con: &Con, e: &Error) {
    con.write(format!("\r\nxDrives: {}\r\n", crate::i18n::err(&e.to_string())).as_bytes());
    con.write(crate::i18n::t("Naciśnij dowolny klawisz…\r\n", "Press any key…\r\n").as_bytes());
    con.read(&mut Default::default());
}
fn start(id: &str, con: Con) -> Result<()> {
    let st = config::load()?;
    crate::i18n::set(&st.settings.language);
    let c = st.connections.into_iter().find(|c| c.id.to_string() == id);
    let c = c.ok_or_else(|| Error::NotFound(id.into()))?;
    session(c, None, con)
}
fn session(mut c: Connection, dir: Option<String>, con: Con) -> Result<()> {
    if let Some(d) = dir {
        c.remote_path = d;
    }
    let s = config::secrets(c.id)?;
    con.title(&format!("{} – xDrives", c.endpoint()));
    con.write(format!("{}…\r\n", c.endpoint()).as_bytes());
    let hosts = Arc::new(ssh::HostKeys::load(config::data_dir().join("hosts.json")));
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    let t = tx.clone();
    std::thread::spawn(move || {
        let mut half = Half::default();
        while let Some(b) = con.read(&mut half) {
            if t.blocking_send(Input::Data(b)).is_err() {
                break;
            }
        }
    });
    let mut size = con.size();
    let first = size;
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_millis(300));
        let s = con.size();
        if s != size {
            size = s;
            if tx.blocking_send(Input::Size(s.0, s.1)).is_err() {
                break;
            }
        }
    });
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let r = rt.block_on(ssh::shell(&c, &s, &hosts, first, rx, |b| con.write(b)));
    con.restore();
    r?;
    std::process::exit(0)
}
