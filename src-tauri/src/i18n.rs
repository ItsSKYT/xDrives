use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    En,
    Pl,
}

impl Lang {
    pub fn from_code(code: &str) -> Self {
        let c = code.to_ascii_lowercase();
        if c.starts_with("pl") {
            Self::Pl
        } else {
            Self::En
        }
    }

    pub fn detect(setting: &str) -> Self {
        if setting == "auto" || setting.is_empty() {
            let sys = sys_locale::get_locale().unwrap_or_else(|| "en".into());
            Self::from_code(&sys)
        } else {
            Self::from_code(setting)
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Pl => "pl",
        }
    }
}

pub fn t(lang: Lang, key: &str) -> String {
    table(lang)
        .get(key)
        .copied()
        .unwrap_or(key)
        .to_string()
}

fn table(lang: Lang) -> HashMap<&'static str, &'static str> {
    match lang {
        Lang::En => en(),
        Lang::Pl => pl(),
    }
}

fn en() -> HashMap<&'static str, &'static str> {
    HashMap::from([
        ("app.name", "xDrives"),
        ("tray.show", "Open xDrives"),
        ("tray.mount_all", "Mount all"),
        ("tray.unmount_all", "Unmount all"),
        ("tray.settings", "Settings"),
        ("tray.quit", "Quit"),
        ("notify.mounted", "Drive mounted"),
        ("notify.unmounted", "Drive unmounted"),
        ("notify.error", "Drive error"),
        ("notify.connected", "Connected"),
        ("driver.missing.windows", "Windows Cloud Files API is not available. Use Windows 10 version 1709 or newer."),
        ("driver.missing.linux", "Linux FUSE is built in, but /dev/fuse is missing. Load the module: sudo modprobe fuse"),
        ("driver.missing.macos", "FUSE-T is not installed and the macOS NFS client is not available."),
    ])
}

fn pl() -> HashMap<&'static str, &'static str> {
    HashMap::from([
        ("app.name", "xDrives"),
        ("tray.show", "Otwórz xDrives"),
        ("tray.mount_all", "Zamontuj wszystkie"),
        ("tray.unmount_all", "Odmontuj wszystkie"),
        ("tray.settings", "Ustawienia"),
        ("tray.quit", "Zakończ"),
        ("notify.mounted", "Dysk zamontowany"),
        ("notify.unmounted", "Dysk odmontowany"),
        ("notify.error", "Błąd dysku"),
        ("notify.connected", "Połączono"),
        ("driver.missing.windows", "Windows Cloud Files API jest niedostępne. Wymagany jest Windows 10 w wersji 1709 lub nowszy."),
        ("driver.missing.linux", "FUSE jest wbudowany, ale brakuje /dev/fuse. Załaduj moduł: sudo modprobe fuse"),
        ("driver.missing.macos", "FUSE-T nie jest zainstalowany, a klient NFS systemu macOS jest niedostępny."),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_polish() {
        assert_eq!(Lang::from_code("pl-PL"), Lang::Pl);
        assert_eq!(Lang::from_code("en-US"), Lang::En);
        assert_eq!(t(Lang::Pl, "tray.quit"), "Zakończ");
        assert_eq!(t(Lang::En, "tray.quit"), "Quit");
    }
}
