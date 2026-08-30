use std::path::Path;
use std::process::Command;

use crate::models::DriverStatus;

#[cfg(windows)]
pub fn check() -> DriverStatus {
    let cloud = cloud_filter::root::is_supported().unwrap_or(false);
    let winfsp = crate::mount::winfsp::available();
    let available = cloud || winfsp;
    let (kind, version, hint) = if winfsp {
        (
            "WinFsp",
            "bundled",
            "WinFsp is built into xDrives, so File Explorer shows the remote disk size. WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos · https://github.com/winfsp/winfsp",
        )
    } else if cloud {
        (
            "WinVfs",
            "Cloud Files API",
            "Using Cloud Files. Explorer shows this PC's disk size unless WinFsp is installed (https://winfsp.dev).",
        )
    } else {
        (
            "WinVfs",
            "unavailable",
            "Windows Cloud Files API is not available. Use Windows 10 version 1709 or newer, or install WinFsp.",
        )
    };
    DriverStatus {
        available,
        kind: kind.into(),
        version: Some(version.into()),
        install_hint: hint.into(),
        install_url: if winfsp {
            String::new()
        } else {
            "https://winfsp.dev".into()
        },
    }
}

#[cfg(target_os = "linux")]
pub fn check() -> DriverStatus {
    let device = Path::new("/dev/fuse").exists();
    DriverStatus {
        available: true,
        kind: "FUSE".into(),
        version: Some("bundled".into()),
        install_hint: if device {
            "FUSE is built into xDrives (userspace) and the Linux kernel. The file manager shows the remote disk size.".into()
        } else {
            "FUSE userspace is built into xDrives. Load the kernel module once: sudo modprobe fuse".into()
        },
        install_url: String::new(),
    }
}

#[cfg(target_os = "macos")]
pub fn check() -> DriverStatus {
    let fuse = crate::mount::fuse::available();
    let nfs = Path::new("/sbin/mount_nfs").exists() || which("mount_nfs");
    let available = fuse || nfs;
    let (kind, version, hint, url) = if fuse {
        (
            "FUSE-T",
            "bundled",
            "FUSE is built into xDrives, so Finder shows the remote disk size. FUSE-T, https://www.fuse-t.org · libfuse is LGPL.",
            "",
        )
    } else if nfs {
        (
            "FUSE-T",
            "bundled",
            "FUSE-T will be installed on first mount (administrator prompt) so Finder shows the remote disk size. Until then xDrives can use built-in NFSv3. FUSE-T is free for non-commercial use · https://www.fuse-t.org",
            "https://www.fuse-t.org",
        )
    } else {
        (
            "FUSE-T",
            "unavailable",
            "Neither FUSE-T nor the macOS NFS client (mount_nfs) is available.",
            "https://www.fuse-t.org",
        )
    };
    DriverStatus {
        available,
        kind: kind.into(),
        version: Some(version.into()),
        install_hint: hint.into(),
        install_url: url.into(),
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn check() -> DriverStatus {
    DriverStatus {
        available: false,
        kind: "unknown".into(),
        version: None,
        install_hint: "This platform is not supported.".into(),
        install_url: String::new(),
    }
}

#[cfg(target_os = "macos")]
fn which(bin: &str) -> bool {
    Command::new("which")
        .arg(bin)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn default_mount_point(name: &str, used: &[String]) -> String {
    allocate_mount_point(name, None, used)
}

pub fn allocate_mount_point(name: &str, requested: Option<&str>, used: &[String]) -> String {
    if let Some(req) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        if !mount_taken(req, used) {
            return req.to_string();
        }
    }

    #[cfg(windows)]
    {
        let _ = name;
        let used_letters: Vec<char> = used
            .iter()
            .filter_map(|s| mount_letter(s))
            .collect();
        for letter in ('D'..='Z').rev() {
            if used_letters.contains(&letter) {
                continue;
            }
            if !Path::new(&format!("{letter}:\\")).exists() {
                return format!("{letter}:");
            }
        }
        "Z:".into()
    }
    #[cfg(not(windows))]
    {
        next_unix_mount_dir(&dirs_home().join("xDrives"), name, used, cfg!(target_os = "macos"))
    }
}

#[cfg_attr(windows, allow(dead_code))]
fn next_unix_mount_dir(base: &Path, name: &str, used: &[String], casefold: bool) -> String {
    let stem = {
        let s = sanitize(name);
        if s.is_empty() {
            "drive".into()
        } else {
            s
        }
    };
    for i in 1..10_000u32 {
        let candidate = if i == 1 {
            base.join(&stem)
        } else {
            base.join(format!("{stem}_{i}"))
        };
        let s = candidate.to_string_lossy().into_owned();
        if !unix_mount_used(&s, used, casefold) && !candidate.exists() {
            return s;
        }
    }
    base.join(&stem).to_string_lossy().into_owned()
}

#[cfg_attr(windows, allow(dead_code))]
fn unix_mount_used(candidate: &str, used: &[String], casefold: bool) -> bool {
    used.iter().any(|u| {
        if casefold {
            u.eq_ignore_ascii_case(candidate)
        } else {
            u == candidate
        }
    })
}

fn mount_taken(candidate: &str, used: &[String]) -> bool {
    #[cfg(windows)]
    {
        match mount_letter(candidate) {
            Some(letter) => {
                used.iter().any(|u| mount_letter(u) == Some(letter))
                    || Path::new(&format!("{letter}:\\")).exists()
            }
            None => used.iter().any(|u| u.eq_ignore_ascii_case(candidate)),
        }
    }
    #[cfg(not(windows))]
    {
        unix_mount_used(candidate, used, cfg!(target_os = "macos")) || Path::new(candidate).exists()
    }
}

#[cfg(windows)]
fn mount_letter(point: &str) -> Option<char> {
    let ch = point.chars().next()?;
    if ch.is_ascii_alphabetic() {
        Some(ch.to_ascii_uppercase())
    } else {
        None
    }
}

#[cfg(not(windows))]
fn dirs_home() -> std::path::PathBuf {
    std::env::var("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("/tmp"))
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub fn open_in_file_manager(path: &str) -> crate::error::Result<()> {
    #[cfg(windows)]
    {
        let target = if path.ends_with(':') {
            format!("{path}\\")
        } else {
            path.to_string()
        };
        Command::new("explorer")
            .arg(target)
            .spawn()
            .map(|_| ())
            .map_err(|e| crate::error::AppError::msg(e.to_string()))
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| crate::error::AppError::msg(e.to_string()))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| crate::error::AppError::msg(e.to_string()))
    }
}

pub fn ensure_mount_dir(path: &str) -> crate::error::Result<()> {
    #[cfg(windows)]
    {
        let _ = path;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::fs::create_dir_all(path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_connection_gets_different_mount() {
        let first = allocate_mount_point("SFTP", None, &[]);
        let second = allocate_mount_point("SFTP", Some(&first), &[first.clone()]);
        assert_ne!(first, second);
        assert_ne!(second, first);
    }

    #[test]
    fn unix_second_sftp_keeps_case_and_unique_path() {
        let base = Path::new("/home/user/xDrives");
        let first = next_unix_mount_dir(base, "SFTP", &[], false);
        assert!(first.ends_with("SFTP"));
        let second = next_unix_mount_dir(base, "SFTP", &[first.clone()], false);
        assert!(second.ends_with("SFTP_2"));
        let mac = next_unix_mount_dir(base, "sftp", &[first.clone()], true);
        assert!(mac.ends_with("sftp_2"), "macos casefold collision: {mac}");
        let linux_case = next_unix_mount_dir(base, "sftp", &[first], false);
        assert!(
            linux_case.ends_with("sftp"),
            "linux keeps distinct case: {linux_case}"
        );
    }
}
