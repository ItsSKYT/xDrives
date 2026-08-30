use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};

pub const ROOT_INO: u64 = 1;
pub const DEFAULT_CHUNK_SIZE: u64 = 1024 * 1024;
pub const DEFAULT_BLOCK_SIZE: u32 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    File,
    Directory,
    Symlink,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VfsAttr {
    pub ino: u64,
    pub kind: FileKind,
    pub size: u64,
    pub blocks: u64,
    pub atime: DateTime<Utc>,
    pub mtime: DateTime<Utc>,
    pub ctime: DateTime<Utc>,
    pub crtime: DateTime<Utc>,
    pub perm: u16,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
}

impl VfsAttr {
    pub fn file(size: u64) -> Self {
        let now = Utc::now();
        Self {
            ino: 0,
            kind: FileKind::File,
            size,
            blocks: size.div_ceil(512),
            atime: now,
            mtime: now,
            ctime: now,
            crtime: now,
            perm: 0o644,
            nlink: 1,
            uid: 0,
            gid: 0,
        }
    }

    pub fn dir() -> Self {
        let now = Utc::now();
        Self {
            ino: 0,
            kind: FileKind::Directory,
            size: 0,
            blocks: 0,
            atime: now,
            mtime: now,
            ctime: now,
            crtime: now,
            perm: 0o755,
            nlink: 2,
            uid: 0,
            gid: 0,
        }
    }

    pub fn is_dir(&self) -> bool {
        self.kind == FileKind::Directory
    }

    pub fn windows_attributes(&self) -> u32 {
        const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
        const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x20;
        const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
        let mut attr = 0u32;
        if self.is_dir() {
            attr |= FILE_ATTRIBUTE_DIRECTORY;
        } else {
            attr |= FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_NORMAL;
        }
        if self.perm & 0o222 == 0 {
            attr |= FILE_ATTRIBUTE_READONLY;
        }
        attr
    }

    pub fn unix_mode(&self) -> u32 {
        let kind = match self.kind {
            FileKind::Directory => 0o040000,
            FileKind::File => 0o100000,
            FileKind::Symlink => 0o120000,
        };
        kind | u32::from(self.perm)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirEntry {
    pub name: String,
    pub attr: VfsAttr,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatFs {
    pub blocks: u64,
    pub bfree: u64,
    pub bavail: u64,
    pub files: u64,
    pub ffree: u64,
    pub bsize: u32,
    pub namelen: u32,
}

impl Default for StatFs {
    fn default() -> Self {
        const TIB: u64 = 1024 * 1024 * 1024 * 1024;
        Self {
            blocks: TIB / u64::from(DEFAULT_BLOCK_SIZE),
            bfree: TIB / u64::from(DEFAULT_BLOCK_SIZE),
            bavail: TIB / u64::from(DEFAULT_BLOCK_SIZE),
            files: 1_000_000,
            ffree: 1_000_000,
            bsize: DEFAULT_BLOCK_SIZE,
            namelen: 255,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SetAttr {
    pub size: Option<u64>,
    pub mtime: Option<DateTime<Utc>>,
    pub atime: Option<DateTime<Utc>>,
    pub perm: Option<u16>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct OpenFlags {
    pub read: bool,
    pub write: bool,
    pub create: bool,
    pub truncate: bool,
    pub append: bool,
    pub exclusive: bool,
    pub directory: bool,
}

impl OpenFlags {
    pub fn read_only() -> Self {
        Self {
            read: true,
            ..Self::default()
        }
    }

    pub fn write_only() -> Self {
        Self {
            write: true,
            ..Self::default()
        }
    }

    pub fn read_write() -> Self {
        Self {
            read: true,
            write: true,
            ..Self::default()
        }
    }
}

pub fn join_remote(base: &str, rel: &str) -> String {
    let base = normalize_path(if base.trim().is_empty() { "/" } else { base });
    let rel = normalize_path(rel);
    if base == "/" {
        rel
    } else if rel == "/" {
        base
    } else {
        format!("{base}{rel}")
    }
}

pub fn normalize_path(path: &str) -> String {
    let replaced = path.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for part in replaced.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            parts.pop();
            continue;
        }
        parts.push(part);
    }
    if parts.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", parts.join("/"))
    }
}

pub fn path_name(path: &str) -> &str {
    let normalized = path.trim_end_matches('/');
    normalized.rsplit('/').next().unwrap_or("")
}

pub fn path_parent(path: &str) -> String {
    let n = normalize_path(path);
    if n == "/" {
        return "/".into();
    }
    match n.rsplit_once('/') {
        Some(("", _)) => "/".into(),
        Some((parent, _)) if parent.is_empty() => "/".into(),
        Some((parent, _)) => parent.to_string(),
        None => "/".into(),
    }
}

pub fn join_path(parent: &str, name: &str) -> Result<String> {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name == "." || name == ".."
    {
        return Err(AppError::Invalid(format!("illegal name: {name}")));
    }
    let p = normalize_path(parent);
    if p == "/" {
        Ok(format!("/{name}"))
    } else {
        Ok(format!("{p}/{name}"))
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn find_name_ignore_ascii_case<'a>(
    name: &str,
    names: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    names.into_iter().find(|n| n.eq_ignore_ascii_case(name))
}

pub fn split_first(path: &str) -> (String, String) {
    let n = normalize_path(path);
    if n == "/" {
        return ("/".into(), String::new());
    }
    let trimmed = n.trim_start_matches('/');
    match trimmed.split_once('/') {
        Some((head, rest)) => (head.to_string(), format!("/{rest}")),
        None => (trimmed.to_string(), "/".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_collapses_dots() {
        assert_eq!(normalize_path("/a/./b/../c"), "/a/c");
        assert_eq!(normalize_path("\\windows\\path"), "/windows/path");
        assert_eq!(normalize_path(""), "/");
        assert_eq!(normalize_path("/"), "/");
    }

    #[test]
    fn parent_and_name() {
        assert_eq!(path_parent("/a/b/c"), "/a/b");
        assert_eq!(path_parent("/a"), "/");
        assert_eq!(path_parent("/root/AniWorld.pl"), "/root");
        assert_eq!(path_parent("/"), "/");
        assert_eq!(path_name("/a/b/c.txt"), "c.txt");
        assert_eq!(path_name("/root/AniWorld.pl"), "AniWorld.pl");
    }

    #[test]
    fn join_rejects_separators() {
        assert!(join_path("/", "ok").is_ok());
        assert!(join_path("/", "a/b").is_err());
        assert!(join_path("/", "..").is_err());
    }

    #[test]
    fn macos_style_lookup_keeps_original_case() {
        let names = ["root", "AniWorld.pl", "readme.txt"];
        assert_eq!(
            find_name_ignore_ascii_case("aniworld.pl", names),
            Some("AniWorld.pl")
        );
        assert_eq!(find_name_ignore_ascii_case("missing", names), None);
    }
}
