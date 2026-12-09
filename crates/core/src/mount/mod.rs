//! Pokazywanie dysków w systemie. Każdy system ma tu własny moduł z tym samym zestawem funkcji:
//! `Host` (podłącza i odłącza), `Handle` (jeden podłączony dysk) oraz `clean_stale`.
#[cfg(target_os = "linux")]
mod fuse;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::*;
#[cfg(target_os = "macos")]
pub use macos::*;
#[cfg(windows)]
pub use windows::*;

/// Ścieżka na dysku → połączenie i katalog zdalny (menu „xDrives SSH”, `--ssh-here`).
/// Poza Windows dyski nie mają liter, więc nic nie zwraca.
pub fn mount_at(path: &str) -> Option<(crate::config::Connection, String)> {
    #[cfg(windows)]
    {
        windows::mount_at(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}
