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
use xdrives_core::{config, Error, Result};

pub fn run(id: &str) {
    let con = Con::new();
    if let Err(e) = session(id, con) {
        con.write(format!("\r\nxDrives: {}\r\n", crate::i18n::err(&e.to_string())).as_bytes());
        con.write(crate::i18n::t("Naciśnij dowolny klawisz…\r\n", "Press any key…\r\n").as_bytes());
        con.read(&mut Default::default());
    }
    con.restore();
}
fn session(id: &str, con: Con) -> Result<()> {
    let st = config::load()?;
    crate::i18n::set(&st.settings.language);
    let c = st.connections.into_iter().find(|c| c.id.to_string() == id);
    let c = c.ok_or_else(|| Error::NotFound(id.into()))?;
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
