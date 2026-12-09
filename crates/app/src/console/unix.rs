//! Terminal w macOS i Linuksie.
use std::io::{Read, Write};

/// Kursor w zwykłym trybie nie dzieli znaków, więc nie ma czego pamiętać.
pub type Half = ();

#[derive(Clone, Copy)]
pub struct Con(Option<libc::termios>);
impl Con {
    /// Przełącza terminal w tryb surowy: każdy klawisz od razu trafia na serwer.
    pub fn new() -> Self {
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) != 0 {
                return Con(None);
            }
            let mut raw = t;
            libc::cfmakeraw(&mut raw);
            libc::tcsetattr(0, libc::TCSANOW, &raw);
            Con(Some(t))
        }
    }
    pub fn restore(&self) {
        if let Some(t) = &self.0 {
            unsafe { libc::tcsetattr(0, libc::TCSANOW, t) };
        }
    }
    pub fn title(&self, s: &str) {
        self.write(format!("\x1b]0;{s}\x07").as_bytes());
    }
    pub fn write(&self, b: &[u8]) {
        let mut o = std::io::stdout().lock();
        let _ = o.write_all(b).and_then(|()| o.flush());
    }
    pub fn size(&self) -> (u32, u32) {
        unsafe {
            let mut w: libc::winsize = std::mem::zeroed();
            if libc::ioctl(1, libc::TIOCGWINSZ, &mut w) != 0 || w.ws_col == 0 || w.ws_row == 0 {
                return (80, 24);
            }
            (w.ws_col as u32, w.ws_row as u32)
        }
    }
    pub fn read(&self, _: &mut Half) -> Option<Vec<u8>> {
        let mut b = [0; 4096];
        let n = std::io::stdin().read(&mut b).ok()?;
        (n > 0).then(|| b[..n].to_vec())
    }
}
