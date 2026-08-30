#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fuser::{
    BackgroundSession, FileAttr, FileType, Filesystem, MountOption, ReplyAttr, ReplyCreate,
    ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, ReplyStatfs, ReplyWrite, Request,
};
use libc::{EACCES, EINVAL};

use super::bridge::Bridge;
use crate::error::{AppError, Result};
use crate::vfs::types::{FileKind, OpenFlags, ROOT_INO, VfsAttr};

const TTL: Duration = Duration::from_secs(1);

#[cfg(target_os = "macos")]
const FUSE_T_PKG_URL: &str =
    "https://github.com/macos-fuse-t/fuse-t/releases/download/1.2.7/fuse-t-macos-installer-1.2.7.pkg";

pub fn available() -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new("/dev/fuse").exists()
    }
    #[cfg(target_os = "macos")]
    {
        fuse_provider_present()
    }
}

pub fn ensure() -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        if Path::new("/dev/fuse").exists() {
            return Ok(());
        }
        let _ = Command::new("modprobe").arg("fuse").status();
        if Path::new("/dev/fuse").exists() {
            return Ok(());
        }
        Err(AppError::DriverMissing(
            "Linux FUSE device is missing. Load the kernel module once: sudo modprobe fuse".into(),
        ))
    }
    #[cfg(target_os = "macos")]
    {
        if fuse_provider_present() {
            return Ok(());
        }
        install_fuse_t()?;
        if fuse_provider_present() {
            return Ok(());
        }
        Err(AppError::DriverMissing(
            "FUSE-T is not installed. Approve the installer prompt once, then remount.".into(),
        ))
    }
}

#[cfg(target_os = "macos")]
fn fuse_provider_present() -> bool {
    const PATHS: &[&str] = &[
        "/Library/Application Support/fuse-t",
        "/Library/Frameworks/fuse-t.framework",
        "/Library/Filesystems/macfuse.fs",
        "/usr/local/lib/libfuse.dylib",
        "/usr/local/lib/libfuse.2.dylib",
        "/usr/local/lib/libfuse-t.dylib",
        "/opt/homebrew/lib/libfuse.dylib",
        "/opt/homebrew/lib/libfuse-t.dylib",
    ];
    PATHS.iter().any(|p| Path::new(p).exists())
}

#[cfg(target_os = "macos")]
fn install_fuse_t() -> Result<()> {
    let dir = crate::security::crypto::data_dir()?.join("native");
    std::fs::create_dir_all(&dir)?;
    let pkg = dir.join("fuse-t.pkg");
    if !pkg.exists() || std::fs::metadata(&pkg).map(|m| m.len() < 1_000_000).unwrap_or(true) {
        let status = Command::new("curl")
            .args(["-fsSL", "-o", &pkg.to_string_lossy(), FUSE_T_PKG_URL])
            .status()
            .map_err(|e| AppError::Mount(e.to_string()))?;
        if !status.success() {
            return Err(AppError::Mount(
                "could not download the bundled FUSE-T installer".into(),
            ));
        }
    }
    let staged = std::path::PathBuf::from("/tmp/xdrives-fuse-t.pkg");
    std::fs::copy(&pkg, &staged).map_err(|e| AppError::Mount(e.to_string()))?;
    let status = Command::new("osascript")
        .args([
            "-e",
            "do shell script \"installer -pkg /tmp/xdrives-fuse-t.pkg -target /\" with administrator privileges",
        ])
        .status()
        .map_err(|e| AppError::Mount(e.to_string()))?;
    if !status.success() {
        return Err(AppError::Mount(
            "FUSE-T installer was cancelled or failed".into(),
        ));
    }
    Ok(())
}

pub struct FuseFs {
    bridge: Bridge,
}

impl FuseFs {
    fn map_err(err: AppError) -> i32 {
        err.fuse_errno()
    }

    fn to_attr(attr: &VfsAttr) -> FileAttr {
        FileAttr {
            ino: attr.ino.max(1),
            size: attr.size,
            blocks: attr.blocks,
            atime: dt(attr.atime),
            mtime: dt(attr.mtime),
            ctime: dt(attr.ctime),
            crtime: dt(attr.crtime),
            kind: match attr.kind {
                FileKind::Directory => FileType::Directory,
                FileKind::Symlink => FileType::Symlink,
                FileKind::File => FileType::RegularFile,
            },
            perm: attr.perm,
            nlink: attr.nlink,
            uid: attr.uid,
            gid: attr.gid,
            rdev: 0,
            blksize: 4096,
            flags: 0,
        }
    }

    fn path(&self, ino: u64) -> std::result::Result<String, i32> {
        self.bridge.backend.path_of(ino).map_err(|e| Self::map_err(e))
    }

    fn reply_attr_path(&self, path: &str, reply: ReplyEntry) {
        match self
            .bridge
            .block(self.bridge.backend.cached_getattr(path))
        {
            Ok(attr) => reply.entry(&TTL, &Self::to_attr(&attr), 0),
            Err(e) => reply.error(Self::map_err(e)),
        }
    }
}

fn dt(t: chrono::DateTime<chrono::Utc>) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(t.timestamp().max(0) as u64)
}

impl Filesystem for FuseFs {
    fn lookup(&mut self, _req: &Request, parent: u64, name: &OsStr, reply: ReplyEntry) {
        let parent_path = match self.path(parent) {
            Ok(p) => p,
            Err(e) => return reply.error(e),
        };
        let name = match name.to_str() {
            Some(n) => n,
            None => return reply.error(EINVAL),
        };
        if name == "." {
            return self.reply_attr_path(&parent_path, reply);
        }
        if name == ".." {
            return self.reply_attr_path(&crate::vfs::types::path_parent(&parent_path), reply);
        }
        let child = match crate::vfs::types::join_path(&parent_path, name) {
            Ok(p) => p,
            Err(_) => return reply.error(EINVAL),
        };
        self.reply_attr_path(&child, reply);
    }

    fn getattr(&mut self, _req: &Request, ino: u64, _fh: Option<u64>, reply: ReplyAttr) {
        if ino == ROOT_INO {
            if let Ok(attr) = self.bridge.block(self.bridge.backend.cached_getattr("/")) {
                return reply.attr(&TTL, &Self::to_attr(&attr));
            }
        }
        let path = match self.path(ino) {
            Ok(p) => p,
            Err(e) => return reply.error(e),
        };
        match self
            .bridge
            .block(self.bridge.backend.cached_getattr(&path))
        {
            Ok(attr) => reply.attr(&TTL, &Self::to_attr(&attr)),
            Err(e) => reply.error(Self::map_err(e)),
        }
    }

    fn readdir(
        &mut self,
        _req: &Request,
        ino: u64,
        _fh: u64,
        offset: i64,
        mut reply: ReplyDirectory,
    ) {
        let path = match self.path(ino) {
            Ok(p) => p,
            Err(e) => return reply.error(e),
        };
        let entries = match self.bridge.block(self.bridge.backend.cached_readdir(&path)) {
            Ok(e) => e,
            Err(err) => return reply.error(Self::map_err(err)),
        };
        let parent_ino = if path == "/" {
            ROOT_INO
        } else {
            self.bridge
                .backend
                .intern(&crate::vfs::types::path_parent(&path))
        };
        let mut full: Vec<(u64, FileType, String)> = vec![
            (ino, FileType::Directory, ".".into()),
            (parent_ino, FileType::Directory, "..".into()),
        ];
        for e in entries {
            let kind = match e.attr.kind {
                FileKind::Directory => FileType::Directory,
                FileKind::Symlink => FileType::Symlink,
                FileKind::File => FileType::RegularFile,
            };
            full.push((e.attr.ino.max(1), kind, e.name));
        }
        for (i, (ino, kind, name)) in full.into_iter().enumerate().skip(offset as usize) {
            if reply.add(ino, (i + 1) as i64, kind, name) {
                break;
            }
        }
        reply.ok();
    }

    fn read(
        &mut self,
        _req: &Request,
        ino: u64,
        _fh: u64,
        offset: i64,
        size: u32,
        _flags: i32,
        _lock: Option<u64>,
        reply: ReplyData,
    ) {
        let path = match self.path(ino) {
            Ok(p) => p,
            Err(e) => return reply.error(e),
        };
        match self
            .bridge
            .block(
                self.bridge
                    .backend
                    .cached_read(&path, offset.max(0) as u64, size),
            )
        {
            Ok(data) => reply.data(&data),
            Err(e) => reply.error(Self::map_err(e)),
        }
    }

    fn write(
        &mut self,
        _req: &Request,
        ino: u64,
        _fh: u64,
        offset: i64,
        data: &[u8],
        _write_flags: u32,
        _flags: i32,
        _lock: Option<u64>,
        reply: ReplyWrite,
    ) {
        if self.bridge.require_write().is_err() {
            return reply.error(EACCES);
        }
        let path = match self.path(ino) {
            Ok(p) => p,
            Err(e) => return reply.error(e),
        };
        match self
            .bridge
            .block(
                self.bridge
                    .backend
                    .cached_write(&path, offset.max(0) as u64, data),
            )
        {
            Ok(n) => reply.written(n),
            Err(e) => reply.error(Self::map_err(e)),
        }
    }

    fn mkdir(
        &mut self,
        _req: &Request,
        parent: u64,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
        reply: ReplyEntry,
    ) {
        if self.bridge.require_write().is_err() {
            return reply.error(EACCES);
        }
        let parent_path = match self.path(parent) {
            Ok(p) => p,
            Err(e) => return reply.error(e),
        };
        let name = match name.to_str() {
            Some(n) => n,
            None => return reply.error(EINVAL),
        };
        let child = match crate::vfs::types::join_path(&parent_path, name) {
            Ok(p) => p,
            Err(_) => return reply.error(EINVAL),
        };
        match self.bridge.block(self.bridge.backend.cached_mkdir(&child)) {
            Ok(attr) => reply.entry(&TTL, &Self::to_attr(&attr), 0),
            Err(e) => reply.error(Self::map_err(e)),
        }
    }

    fn create(
        &mut self,
        _req: &Request,
        parent: u64,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
        _flags: i32,
        reply: ReplyCreate,
    ) {
        if self.bridge.require_write().is_err() {
            return reply.error(EACCES);
        }
        let parent_path = match self.path(parent) {
            Ok(p) => p,
            Err(e) => return reply.error(e),
        };
        let name = match name.to_str() {
            Some(n) => n,
            None => return reply.error(EINVAL),
        };
        let child = match crate::vfs::types::join_path(&parent_path, name) {
            Ok(p) => p,
            Err(_) => return reply.error(EINVAL),
        };
        match self
            .bridge
            .block(
                self.bridge
                    .backend
                    .cached_create(&child, OpenFlags::read_write()),
            )
        {
            Ok(attr) => reply.created(&TTL, &Self::to_attr(&attr), 0, 1, 0),
            Err(e) => reply.error(Self::map_err(e)),
        }
    }

    fn unlink(&mut self, _req: &Request, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        if self.bridge.require_write().is_err() {
            return reply.error(EACCES);
        }
        let parent_path = match self.path(parent) {
            Ok(p) => p,
            Err(e) => return reply.error(e),
        };
        let name = match name.to_str() {
            Some(n) => n,
            None => return reply.error(EINVAL),
        };
        let child = match crate::vfs::types::join_path(&parent_path, name) {
            Ok(p) => p,
            Err(_) => return reply.error(EINVAL),
        };
        match self.bridge.block(self.bridge.backend.cached_unlink(&child)) {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(Self::map_err(e)),
        }
    }

    fn rmdir(&mut self, _req: &Request, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        if self.bridge.require_write().is_err() {
            return reply.error(EACCES);
        }
        let parent_path = match self.path(parent) {
            Ok(p) => p,
            Err(e) => return reply.error(e),
        };
        let name = match name.to_str() {
            Some(n) => n,
            None => return reply.error(EINVAL),
        };
        let child = match crate::vfs::types::join_path(&parent_path, name) {
            Ok(p) => p,
            Err(_) => return reply.error(EINVAL),
        };
        match self.bridge.block(self.bridge.backend.cached_rmdir(&child)) {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(Self::map_err(e)),
        }
    }

    fn rename(
        &mut self,
        _req: &Request,
        parent: u64,
        name: &OsStr,
        newparent: u64,
        newname: &OsStr,
        _flags: u32,
        reply: ReplyEmpty,
    ) {
        if self.bridge.require_write().is_err() {
            return reply.error(EACCES);
        }
        let from_parent = match self.path(parent) {
            Ok(p) => p,
            Err(e) => return reply.error(e),
        };
        let to_parent = match self.path(newparent) {
            Ok(p) => p,
            Err(e) => return reply.error(e),
        };
        let name = name.to_str().unwrap_or("");
        let newname = newname.to_str().unwrap_or("");
        let from = match crate::vfs::types::join_path(&from_parent, name) {
            Ok(p) => p,
            Err(_) => return reply.error(EINVAL),
        };
        let to = match crate::vfs::types::join_path(&to_parent, newname) {
            Ok(p) => p,
            Err(_) => return reply.error(EINVAL),
        };
        match self
            .bridge
            .block(self.bridge.backend.cached_rename(&from, &to))
        {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(Self::map_err(e)),
        }
    }

    fn setattr(
        &mut self,
        _req: &Request,
        ino: u64,
        _mode: Option<u32>,
        _uid: Option<u32>,
        _gid: Option<u32>,
        size: Option<u64>,
        _atime: Option<fuser::TimeOrNow>,
        _mtime: Option<fuser::TimeOrNow>,
        _ctime: Option<SystemTime>,
        _fh: Option<u64>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<u32>,
        reply: ReplyAttr,
    ) {
        let path = match self.path(ino) {
            Ok(p) => p,
            Err(e) => return reply.error(e),
        };
        if let Some(sz) = size {
            if self.bridge.require_write().is_err() {
                return reply.error(EACCES);
            }
            if let Err(e) = self
                .bridge
                .block(self.bridge.backend.cached_truncate(&path, sz))
            {
                return reply.error(Self::map_err(e));
            }
        }
        match self
            .bridge
            .block(self.bridge.backend.cached_getattr(&path))
        {
            Ok(attr) => reply.attr(&TTL, &Self::to_attr(&attr)),
            Err(e) => reply.error(Self::map_err(e)),
        }
    }

    fn open(&mut self, _req: &Request, ino: u64, _flags: i32, reply: ReplyOpen) {
        match self.path(ino) {
            Ok(_) => reply.opened(ino, 0),
            Err(e) => reply.error(e),
        }
    }

    fn opendir(&mut self, _req: &Request, ino: u64, _flags: i32, reply: ReplyOpen) {
        match self.path(ino) {
            Ok(_) => reply.opened(ino, 0),
            Err(e) => reply.error(e),
        }
    }

    fn statfs(&mut self, _req: &Request, _ino: u64, reply: ReplyStatfs) {
        match self.bridge.block(self.bridge.backend.cached_statfs()) {
            Ok(s) => reply.statfs(s.blocks, s.bfree, s.bavail, s.files, s.ffree, s.bsize, s.namelen, 0),
            Err(e) => reply.error(Self::map_err(e)),
        }
    }
}

pub struct FuseMount {
    _session: BackgroundSession,
}

pub fn mount(bridge: Bridge, mountpoint: &str) -> Result<FuseMount> {
    ensure()?;
    crate::platform::drivers::ensure_mount_dir(mountpoint)?;
    let fsname = if bridge.volume_label.trim().is_empty() {
        "xDrives".into()
    } else {
        bridge.volume_label.clone()
    };
    let kernel_only = [
        MountOption::FSName(fsname.clone()),
        MountOption::DefaultPermissions,
        MountOption::NoDev,
        MountOption::NoSuid,
    ];
    let with_auto = [
        MountOption::FSName(fsname),
        MountOption::AutoUnmount,
        MountOption::DefaultPermissions,
        MountOption::NoDev,
        MountOption::NoSuid,
    ];
    match try_mount(bridge.clone(), mountpoint, &kernel_only) {
        Ok(m) => Ok(m),
        Err(_) => try_mount(bridge, mountpoint, &with_auto),
    }
}

fn try_mount(bridge: Bridge, mountpoint: &str, options: &[MountOption]) -> Result<FuseMount> {
    let bg = fuser::spawn_mount2(FuseFs { bridge }, Path::new(mountpoint), options)
        .map_err(|e| AppError::Mount(e.to_string()))?;
    Ok(FuseMount { _session: bg })
}

impl FuseMount {
    pub fn unmount(self) {
        drop(self);
    }
}
