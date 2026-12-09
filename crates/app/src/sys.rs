//! Drobne różnice między systemami: autostart, otwieranie folderów, język, terminal.
use std::path::Path;
use std::process::Command;
use uuid::Uuid;

/// Program zewnętrzny bez czekania na jego koniec (ale bez zostawiania po nim „zombie”).
fn run(c: &mut Command) -> bool {
    match c.spawn() {
        Ok(mut p) => {
            std::thread::spawn(move || drop(p.wait()));
            true
        }
        Err(e) => {
            tracing::warn!("{:?}: {e}", c.get_program());
            false
        }
    }
}
fn testing() -> bool {
    std::env::var_os("XDRIVES_DATA").is_some()
}

#[cfg(windows)]
mod imp {
    use super::*;
    /// Uruchamianie razem z systemem.
    pub fn autorun(on: bool) {
        use windows_sys::Win32::System::Registry::*;
        if testing() {
            return;
        }
        let w = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (k, n) = (w("Software\\Microsoft\\Windows\\CurrentVersion\\Run"), w("xDrives"));
        unsafe {
            if on {
                let Ok(p) = std::env::current_exe() else { return };
                let v = w(&format!("\"{}\" --hidden", p.display()));
                RegSetKeyValueW(HKEY_CURRENT_USER, k.as_ptr(), n.as_ptr(), REG_SZ, v.as_ptr().cast(), (v.len() * 2) as u32);
            } else {
                RegDeleteKeyValueW(HKEY_CURRENT_USER, k.as_ptr(), n.as_ptr());
            }
        }
    }
    /// Zapisuje ścieżkę programu dla menu „xDrives SSH”. Biblioteka powłoki bierze ją
    /// stamtąd, więc menu zawsze uruchamia zainstalowaną (lub obecnie uruchomioną) wersję.
    pub fn write_exe_path() {
        if testing() {
            return;
        }
        let dir = xdrives_core::config::data_dir().join("shell-hook");
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        if let Ok(p) = std::env::current_exe() {
            let _ = std::fs::write(dir.join("exe.path"), p.to_string_lossy().as_bytes());
        }
    }
    /// Wpisuje program do menu systemu.
    pub fn install() {
        write_exe_path();
    }
    /// Otwiera dysk w menedżerze plików.
    pub fn open(place: &str) {
        run(Command::new("explorer.exe").arg(format!("{place}\\")));
    }
    pub fn show_text(p: &Path) {
        run(Command::new("notepad.exe").arg(p));
    }
    /// Konsola SSH w osobnym oknie.
    pub fn ssh(id: Uuid) {
        if let Ok(p) = std::env::current_exe() {
            run(Command::new(p).args(["--ssh", &id.to_string()]));
        }
    }
    pub fn polish() -> bool {
        unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() & 0x3ff == 0x15 }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use xdrives_core::config;

    fn xml(s: &str) -> String {
        s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    }
    pub fn autorun(on: bool) {
        if testing() {
            return;
        }
        let dir = config::home().join("Library/LaunchAgents");
        let f = dir.join("dev.xdrives.app.plist");
        if !on {
            let _ = std::fs::remove_file(f);
            return;
        }
        let Ok(p) = std::env::current_exe() else { return };
        let s = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
             <key>Label</key><string>dev.xdrives.app</string>\
             <key>ProgramArguments</key><array><string>{}</string><string>--hidden</string></array>\
             <key>RunAtLoad</key><true/></dict></plist>\n",
            xml(&p.to_string_lossy())
        );
        let _ = std::fs::create_dir_all(&dir);
        if let Err(e) = std::fs::write(f, s) {
            tracing::warn!("autostart: {e}");
        }
    }
    pub fn install() {}
    pub fn write_exe_path() {}
    pub fn open(place: &str) {
        run(Command::new("/usr/bin/open").arg(place));
    }
    pub fn show_text(p: &Path) {
        run(Command::new("/usr/bin/open").arg("-t").arg(p));
    }
    pub fn ssh(id: Uuid) {
        let Ok(p) = std::env::current_exe() else { return };
        // Terminal uruchamia dwukrotnie kliknięte pliki .command.
        let f = config::data_dir().join("ssh.command");
        let q = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
        let data = std::env::var("XDRIVES_DATA").map(|d| format!("XDRIVES_DATA={} ", q(&d))).unwrap_or_default();
        let s = format!("#!/bin/sh\nclear\n{data}exec {} --ssh {id}\n", q(&p.to_string_lossy()));
        use std::os::unix::fs::PermissionsExt;
        let r = std::fs::write(&f, s).and_then(|()| std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o700)));
        match r {
            Ok(()) => drop(run(Command::new("/usr/bin/open").arg(f))),
            Err(e) => tracing::warn!("konsola: {e}"),
        }
    }
    pub fn polish() -> bool {
        let o = Command::new("/usr/bin/defaults").args(["read", "-g", "AppleLanguages"]).output();
        let s = o.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        s.split(|c: char| !c.is_ascii_alphanumeric()).find(|x| !x.is_empty()) == Some("pl")
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use std::path::PathBuf;
    use xdrives_core::config;

    fn xdg(var: &str, or: &str) -> PathBuf {
        std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| config::home().join(or))
    }
    /// Plik .desktop: tak Linux zapisuje skróty i autostart.
    fn desktop(args: &str) -> Option<String> {
        // AppImage uruchamia program z katalogu, który znika po zamknięciu.
        let p = std::env::var_os("APPIMAGE").map(PathBuf::from).or_else(|| std::env::current_exe().ok())?;
        let p = p.to_str()?.replace('\\', "\\\\\\\\").replace('"', "\\\\\"").replace('`', "\\\\`").replace('$', "\\\\$").replace('%', "%%");
        Some(format!(
            "[Desktop Entry]\nType=Application\nName=xDrives\nComment=Dyski zdalne\nComment[en]=Remote drives\n\
             Exec=\"{p}\"{args}\nIcon=xdrives\nTerminal=false\nCategories=Network;FileTransfer;\nStartupWMClass=xdrives\n"
        ))
    }
    fn put(f: &Path, b: &[u8]) {
        if std::fs::read(f).is_ok_and(|x| x == b) {
            return;
        }
        let r = f.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(f, b));
        if let Err(e) = r {
            tracing::warn!("{}: {e}", f.display());
        }
    }
    pub fn autorun(on: bool) {
        if testing() {
            return;
        }
        let f = xdg("XDG_CONFIG_HOME", ".config").join("autostart/xdrives.desktop");
        if !on {
            let _ = std::fs::remove_file(f);
        } else if let Some(s) = desktop(" --hidden") {
            put(&f, s.as_bytes());
        }
    }
    pub fn install() {
        if testing() {
            return;
        }
        let d = xdg("XDG_DATA_HOME", ".local/share");
        put(&d.join("icons/hicolor/256x256/apps/xdrives.png"), include_bytes!("../assets/icon256.png"));
        if let Some(s) = desktop("") {
            put(&d.join("applications/xdrives.desktop"), s.as_bytes());
        }
    }
    pub fn write_exe_path() {}
    pub fn open(place: &str) {
        run(Command::new("xdg-open").arg(place));
    }
    pub fn show_text(p: &Path) {
        run(Command::new("xdg-open").arg(p));
    }
    pub fn ssh(id: Uuid) {
        let Ok(p) = std::env::current_exe() else { return };
        let all: [(&str, &[&str]); 12] = [
            ("xdg-terminal-exec", &[]),
            ("x-terminal-emulator", &["-e"]),
            ("ptyxis", &["--"]),
            ("kgx", &["--"]),
            ("gnome-terminal", &["--"]),
            ("konsole", &["-e"]),
            ("xfce4-terminal", &["-x"]),
            ("kitty", &[]),
            ("alacritty", &["-e"]),
            ("foot", &[]),
            ("wezterm", &["start", "--"]),
            ("xterm", &["-e"]),
        ];
        let dirs = std::env::var_os("PATH").unwrap_or_default();
        for (t, a) in all {
            if std::env::split_paths(&dirs).any(|d| d.join(t).is_file())
                && run(Command::new(t).args(a).arg(&p).args(["--ssh", &id.to_string()]))
            {
                return;
            }
        }
        tracing::warn!("nie znaleziono programu terminala");
    }
    pub fn polish() -> bool {
        // Kolejność jak w gettext; puste zmienne się nie liczą.
        let v = ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()));
        v.is_some_and(|v| v.starts_with("pl"))
    }
}
pub use imp::*;
