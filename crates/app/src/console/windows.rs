//! Konsola Windows.
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Console::*;

pub type Half = Vec<u16>;

/// Katalogi podane w treści polecenia cmd/PowerShell. Hook powłoki uruchamia program
/// zanim zdąży zmienić katalog, więc szukamy też w `%CMDCMDLINE%`.
pub(super) fn paths_from_cmdline(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lower = cmd.to_ascii_lowercase();
    for key in ["pushd ", "cd /d ", "cd /d", "set-location "] {
        if let Some(idx) = lower.find(key) {
            let rest = cmd[idx + key.len()..].trim_start();
            out.push(unquote(rest.trim_start_matches("-literalpath ").trim_start()));
        }
    }
    for (i, ch) in cmd.char_indices() {
        if ch.is_ascii_alphabetic() && cmd.as_bytes().get(i + 1) == Some(&b':') {
            let rest = &cmd[i..];
            let end = rest.find(|c: char| c == '"' || c == '\'' || c.is_ascii_whitespace()).unwrap_or(rest.len());
            let token = &rest[..end];
            if token.len() >= 2 {
                out.push(token.to_string());
            }
        }
    }
    out.retain(|p| !p.is_empty());
    out
}
fn unquote(s: &str) -> String {
    let s = s.trim();
    if let Some(stripped) = s.strip_prefix('"') {
        stripped.split('"').next().unwrap_or(stripped).to_string()
    } else if let Some(stripped) = s.strip_prefix('\'') {
        stripped.split('\'').next().unwrap_or(stripped).to_string()
    } else {
        s.split_whitespace().next().unwrap_or(s).to_string()
    }
}
#[derive(Clone, Copy)]
pub struct Con {
    input: usize,
    out: usize,
}
fn open(name: &str) -> usize {
    let w: Vec<u16> = name.encode_utf16().chain([0]).collect();
    unsafe {
        CreateFileW(
            w.as_ptr(), GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0,
            std::ptr::null_mut(),
        ) as usize
    }
}
impl Con {
    pub fn new() -> Self {
        unsafe {
            if GetConsoleWindow().is_null() {
                AllocConsole();
            }
            SetConsoleOutputCP(65001);
            let c = Con { input: open("CONIN$"), out: open("CONOUT$") };
            SetConsoleMode(c.input as _, ENABLE_VIRTUAL_TERMINAL_INPUT | ENABLE_WINDOW_INPUT | ENABLE_EXTENDED_FLAGS);
            SetConsoleMode(
                c.out as _,
                ENABLE_PROCESSED_OUTPUT | ENABLE_WRAP_AT_EOL_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING | DISABLE_NEWLINE_AUTO_RETURN,
            );
            c
        }
    }
    pub fn write(&self, mut b: &[u8]) {
        while !b.is_empty() {
            let mut n = 0;
            let ok = unsafe { WriteFile(self.out as _, b.as_ptr(), b.len() as u32, &mut n, std::ptr::null_mut()) };
            if ok == 0 || n == 0 {
                return;
            }
            b = &b[n as usize..];
        }
    }
    pub fn size(&self) -> (u32, u32) {
        unsafe {
            let mut i: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
            if GetConsoleScreenBufferInfo(self.out as _, &mut i) == 0 {
                return (120, 30);
            }
            let (w, h) = (i.srWindow.Right - i.srWindow.Left + 1, i.srWindow.Bottom - i.srWindow.Top + 1);
            (w.max(1) as u32, h.max(1) as u32)
        }
    }
    pub fn title(&self, s: &str) {
        let w: Vec<u16> = s.encode_utf16().chain([0]).collect();
        unsafe { SetConsoleTitleW(w.as_ptr()) };
    }
    pub fn restore(&self) {}
    /// Naciśnięte klawisze jako UTF-8.
    pub fn read(&self, half: &mut Vec<u16>) -> Option<Vec<u8>> {
        loop {
            let mut b = self.keys()?;
            // Znak spoza podstawowej płaszczyzny może przyjść w dwóch kawałkach.
            if !half.is_empty() {
                b.splice(0..0, half.drain(..));
            }
            if b.last().is_some_and(|c| (0xD800..0xDC00).contains(c)) {
                half.extend(b.pop());
            }
            if !b.is_empty() {
                return Some(String::from_utf16_lossy(&b).into_bytes());
            }
        }
    }
    /// Naciśnięte klawisze jako UTF-16.
    fn keys(&self) -> Option<Vec<u16>> {
        let mut b = [0u16; 1024];
        let mut n = 0;
        let ok = unsafe { ReadConsoleW(self.input as _, b.as_mut_ptr().cast(), b.len() as u32, &mut n, std::ptr::null()) };
        (ok != 0 && n > 0).then(|| b[..n as usize].to_vec())
    }
}
