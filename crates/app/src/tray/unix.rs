//! Jedna kopia programu: blokada pliku i gniazdo, przez które druga kopia prosi pierwszą o pokazanie okna.
use super::{act, Action};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;
use xdrives_core::config;

static LISTENER: Mutex<Option<UnixListener>> = Mutex::new(None);

fn sock() -> PathBuf {
    config::data_dir().join("xdrives.sock")
}
fn tell(c: u8) -> bool {
    UnixStream::connect(sock()).and_then(|mut s| s.write_all(&[c])).is_ok()
}
/// Prosi działającą kopię o zamknięcie.
pub fn quit_other() {
    tell(b'q');
}
/// Zwraca false, gdy program już działa (i pokazuje jego okno, jeśli `show`).
pub fn single(show: bool) -> bool {
    let d = config::data_dir();
    let _ = std::fs::create_dir_all(&d);
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(d.join("xdrives.lock"));
    // Bez blokady lepiej działać niż nie uruchomić się wcale.
    let Ok(f) = f else { return true };
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        for _ in 0..20 {
            if tell(if show { b's' } else { b'-' }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        return false;
    }
    // Blokada trwa do końca programu.
    std::mem::forget(f);
    let _ = std::fs::remove_file(sock());
    if let Ok(l) = UnixListener::bind(sock()) {
        *LISTENER.lock().unwrap_or_else(|e| e.into_inner()) = Some(l);
    }
    true
}
pub(super) fn listen() {
    if let Some(l) = LISTENER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { continue };
                let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
                let mut b = [0];
                match s.read(&mut b) {
                    Ok(1) if b[0] == b's' => act(Action::Show),
                    Ok(1) if b[0] == b'q' => act(Action::Quit),
                    _ => {}
                }
            }
        });
    }
    // Wylogowanie lub wyłączanie systemu: odłączamy dyski jak przy zwykłym zakończeniu.
    std::thread::spawn(|| {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        rt.block_on(async {
            use tokio::signal::unix::{signal, SignalKind};
            let (Ok(mut t), Ok(mut i), Ok(mut h)) =
                (signal(SignalKind::terminate()), signal(SignalKind::interrupt()), signal(SignalKind::hangup()))
            else {
                return;
            };
            tokio::select! { _ = t.recv() => {}, _ = i.recv() => {}, _ = h.recv() => {} }
            act(Action::Quit);
        });
    });
}
