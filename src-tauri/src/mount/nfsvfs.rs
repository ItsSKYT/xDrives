#![cfg(target_os = "macos")]

use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use nfsserve::nfs::{
    fattr3, fileid3, filename3, ftype3, nfstime3, nfsstat3, nfspath3, sattr3, set_mode3, set_size3,
    specdata3,
};
use nfsserve::tcp::{NFSTcp, NFSTcpListener};
use nfsserve::vfs::{DirEntry as NfsDirEntry, NFSFileSystem, ReadDirResult, VFSCapabilities};
use tokio::task::JoinHandle;

use super::bridge::Bridge;
use crate::error::{AppError, Result};
use crate::vfs::types::{join_path, path_parent, FileKind, OpenFlags, ROOT_INO, SetAttr, VfsAttr};
use crate::vfs::CachedBackend;

pub struct NfsMount {
    mountpoint: String,
    server: JoinHandle<()>,
}

struct NfsFs {
    backend: Arc<CachedBackend>,
    readonly: bool,
}

pub fn mount(bridge: Bridge, mountpoint: &str) -> Result<NfsMount> {
    crate::platform::drivers::ensure_mount_dir(mountpoint)?;
    let fs = NfsFs {
        backend: bridge.backend.clone(),
        readonly: bridge.readonly,
    };
    let rt = bridge.rt.clone();
    let listener = rt
        .block_on(NFSTcpListener::bind("127.0.0.1:0", fs))
        .map_err(|e| AppError::Mount(e.to_string()))?;
    let port = listener.get_listen_port();
    let server = rt.spawn(async move {
        let _ = listener.handle_forever().await;
    });
    rt.block_on(tokio::time::sleep(Duration::from_millis(50)));
    if let Err(err) = mount_nfs(port, mountpoint) {
        server.abort();
        return Err(err);
    }
    Ok(NfsMount {
        mountpoint: mountpoint.to_string(),
        server,
    })
}

impl NfsMount {
    pub fn unmount(self) {
        let _ = Command::new("umount").arg(&self.mountpoint).status();
        let _ = Command::new("diskutil")
            .args(["unmount", "force", &self.mountpoint])
            .status();
        self.server.abort();
    }
}

fn mount_nfs(port: u16, mountpoint: &str) -> Result<()> {
    let opts = format!(
        "nolocks,locallocks,vers=3,tcp,port={port},mountport={port},rsize=65536,wsize=65536,actimeo=1,soft,timeo=30,retrans=4,nomntudp"
    );
    let out = Command::new("mount_nfs")
        .args(["-o", &opts, "127.0.0.1:/", mountpoint])
        .output()
        .map_err(|e| AppError::Mount(e.to_string()))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let out2 = Command::new("mount")
        .args(["-t", "nfs", "-o", &opts, "127.0.0.1:/", mountpoint])
        .output()
        .map_err(|e| AppError::Mount(e.to_string()))?;
    if out2.status.success() {
        return Ok(());
    }
    let err2 = String::from_utf8_lossy(&out2.stderr);
    Err(AppError::Mount(format!(
        "NFS mount failed (port {port}): {err} {err2}"
    )))
}

impl NfsFs {
    fn map_err(err: AppError) -> nfsstat3 {
        match err {
            AppError::NotFound(_) => nfsstat3::NFS3ERR_NOENT,
            AppError::AlreadyExists(_) => nfsstat3::NFS3ERR_EXIST,
            AppError::PermissionDenied(_) | AppError::Auth(_) => nfsstat3::NFS3ERR_ACCES,
            AppError::NotADirectory(_) => nfsstat3::NFS3ERR_NOTDIR,
            AppError::IsADirectory(_) => nfsstat3::NFS3ERR_ISDIR,
            AppError::DirectoryNotEmpty(_) => nfsstat3::NFS3ERR_NOTEMPTY,
            AppError::Invalid(_) => nfsstat3::NFS3ERR_INVAL,
            AppError::Timeout => nfsstat3::NFS3ERR_JUKEBOX,
            AppError::Unsupported(_) => nfsstat3::NFS3ERR_NOTSUPP,
            AppError::NoSpace => nfsstat3::NFS3ERR_NOSPC,
            AppError::NameTooLong(_) => nfsstat3::NFS3ERR_NAMETOOLONG,
            AppError::Busy(_) => nfsstat3::NFS3ERR_JUKEBOX,
            _ => nfsstat3::NFS3ERR_IO,
        }
    }

    fn require_write(&self) -> std::result::Result<(), nfsstat3> {
        if self.readonly {
            Err(nfsstat3::NFS3ERR_ROFS)
        } else {
            Ok(())
        }
    }

    fn name_str(name: &filename3) -> std::result::Result<&str, nfsstat3> {
        std::str::from_utf8(name.as_ref()).map_err(|_| nfsstat3::NFS3ERR_INVAL)
    }

    fn path_of(&self, id: fileid3) -> std::result::Result<String, nfsstat3> {
        self.backend.path_of(id).map_err(Self::map_err)
    }

    async fn child_path(
        &self,
        dirid: fileid3,
        filename: &filename3,
    ) -> std::result::Result<String, nfsstat3> {
        let name = Self::name_str(filename)?;
        if name == "." {
            return self.path_of(dirid);
        }
        if name == ".." {
            let path = self.path_of(dirid)?;
            return Ok(path_parent(&path));
        }
        let parent = self.path_of(dirid)?;
        let exact = join_path(&parent, name).map_err(Self::map_err)?;
        if self.backend.cached_getattr(&exact).await.is_ok() {
            return Ok(exact);
        }
        if let Ok(entries) = self.backend.cached_readdir(&parent).await {
            if let Some(real) =
                crate::vfs::types::find_name_ignore_ascii_case(name, entries.iter().map(|e| e.name.as_str()))
            {
                return join_path(&parent, real).map_err(Self::map_err);
            }
        }
        Ok(exact)
    }

    fn to_fattr(attr: &VfsAttr) -> fattr3 {
        let ts = |t: chrono::DateTime<chrono::Utc>| nfstime3 {
            seconds: t.timestamp().max(0) as u32,
            nseconds: t.timestamp_subsec_nanos(),
        };
        fattr3 {
            ftype: match attr.kind {
                FileKind::Directory => ftype3::NF3DIR,
                FileKind::Symlink => ftype3::NF3LNK,
                FileKind::File => ftype3::NF3REG,
            },
            mode: u32::from(attr.perm),
            nlink: attr.nlink,
            uid: attr.uid,
            gid: attr.gid,
            size: attr.size,
            used: attr.blocks.saturating_mul(512),
            rdev: specdata3::default(),
            fsid: 1,
            fileid: attr.ino.max(1),
            atime: ts(attr.atime),
            mtime: ts(attr.mtime),
            ctime: ts(attr.ctime),
        }
    }
}

#[async_trait]
impl NFSFileSystem for NfsFs {
    fn capabilities(&self) -> VFSCapabilities {
        if self.readonly {
            VFSCapabilities::ReadOnly
        } else {
            VFSCapabilities::ReadWrite
        }
    }

    fn root_dir(&self) -> fileid3 {
        ROOT_INO
    }

    async fn lookup(
        &self,
        dirid: fileid3,
        filename: &filename3,
    ) -> std::result::Result<fileid3, nfsstat3> {
        let name = Self::name_str(filename)?;
        if name == "." {
            return Ok(dirid);
        }
        let path = self.child_path(dirid, filename).await?;
        let attr = self
            .backend
            .cached_getattr(&path)
            .await
            .map_err(Self::map_err)?;
        Ok(attr.ino.max(1))
    }

    async fn getattr(&self, id: fileid3) -> std::result::Result<fattr3, nfsstat3> {
        let path = self.path_of(id)?;
        let attr = self
            .backend
            .cached_getattr(&path)
            .await
            .map_err(Self::map_err)?;
        Ok(Self::to_fattr(&attr))
    }

    async fn setattr(
        &self,
        id: fileid3,
        setattr: sattr3,
    ) -> std::result::Result<fattr3, nfsstat3> {
        self.require_write()?;
        let path = self.path_of(id)?;
        if let set_size3::size(size) = setattr.size {
            self.backend
                .cached_truncate(&path, size)
                .await
                .map_err(Self::map_err)?;
        }
        let perm = match setattr.mode {
            set_mode3::mode(mode) => Some((mode & 0o777) as u16),
            set_mode3::Void => None,
        };
        if perm.is_some() {
            self.backend
                .cached_setattr(&path, SetAttr { perm, ..SetAttr::default() })
                .await
                .map_err(Self::map_err)?;
        }
        self.getattr(id).await
    }

    async fn read(
        &self,
        id: fileid3,
        offset: u64,
        count: u32,
    ) -> std::result::Result<(Vec<u8>, bool), nfsstat3> {
        let path = self.path_of(id)?;
        let data = self
            .backend
            .cached_read(&path, offset, count)
            .await
            .map_err(Self::map_err)?;
        let eof = (data.len() as u32) < count;
        Ok((data.to_vec(), eof))
    }

    async fn write(
        &self,
        id: fileid3,
        offset: u64,
        data: &[u8],
    ) -> std::result::Result<fattr3, nfsstat3> {
        self.require_write()?;
        let path = self.path_of(id)?;
        self.backend
            .cached_write(&path, offset, data)
            .await
            .map_err(Self::map_err)?;
        self.getattr(id).await
    }

    async fn create(
        &self,
        dirid: fileid3,
        filename: &filename3,
        _attr: sattr3,
    ) -> std::result::Result<(fileid3, fattr3), nfsstat3> {
        self.require_write()?;
        let path = self.child_path(dirid, filename).await?;
        let attr = self
            .backend
            .cached_create(&path, OpenFlags::read_write())
            .await
            .map_err(Self::map_err)?;
        Ok((attr.ino.max(1), Self::to_fattr(&attr)))
    }

    async fn create_exclusive(
        &self,
        dirid: fileid3,
        filename: &filename3,
    ) -> std::result::Result<fileid3, nfsstat3> {
        self.require_write()?;
        let path = self.child_path(dirid, filename).await?;
        if self.backend.cached_getattr(&path).await.is_ok() {
            return Err(nfsstat3::NFS3ERR_EXIST);
        }
        let attr = self
            .backend
            .cached_create(&path, OpenFlags::read_write())
            .await
            .map_err(Self::map_err)?;
        Ok(attr.ino.max(1))
    }

    async fn mkdir(
        &self,
        dirid: fileid3,
        dirname: &filename3,
    ) -> std::result::Result<(fileid3, fattr3), nfsstat3> {
        self.require_write()?;
        let path = self.child_path(dirid, dirname).await?;
        let attr = self
            .backend
            .cached_mkdir(&path)
            .await
            .map_err(Self::map_err)?;
        Ok((attr.ino.max(1), Self::to_fattr(&attr)))
    }

    async fn remove(
        &self,
        dirid: fileid3,
        filename: &filename3,
    ) -> std::result::Result<(), nfsstat3> {
        self.require_write()?;
        let path = self.child_path(dirid, filename).await?;
        let attr = self
            .backend
            .cached_getattr(&path)
            .await
            .map_err(Self::map_err)?;
        if attr.kind == FileKind::Directory {
            self.backend
                .cached_rmdir(&path)
                .await
                .map_err(Self::map_err)
        } else {
            self.backend
                .cached_unlink(&path)
                .await
                .map_err(Self::map_err)
        }
    }

    async fn rename(
        &self,
        from_dirid: fileid3,
        from_filename: &filename3,
        to_dirid: fileid3,
        to_filename: &filename3,
    ) -> std::result::Result<(), nfsstat3> {
        self.require_write()?;
        let from = self.child_path(from_dirid, from_filename).await?;
        let to = self.child_path(to_dirid, to_filename).await?;
        self.backend
            .cached_rename(&from, &to)
            .await
            .map_err(Self::map_err)
    }

    async fn readdir(
        &self,
        dirid: fileid3,
        start_after: fileid3,
        max_entries: usize,
    ) -> std::result::Result<ReadDirResult, nfsstat3> {
        let path = self.path_of(dirid)?;
        let parent = path_parent(&path);
        let parent_attr = self
            .backend
            .cached_getattr(&parent)
            .await
            .map_err(Self::map_err)?;
        let children = self
            .backend
            .cached_readdir(&path)
            .await
            .map_err(Self::map_err)?;

        let mut all: Vec<NfsDirEntry> = Vec::with_capacity(children.len() + 2);
        all.push(NfsDirEntry {
            fileid: dirid,
            name: filename3::from(&b"."[..]),
            attr: {
                let mut a = self.getattr(dirid).await?;
                a.fileid = dirid;
                a
            },
        });
        all.push(NfsDirEntry {
            fileid: parent_attr.ino.max(1),
            name: filename3::from(&b".."[..]),
            attr: Self::to_fattr(&parent_attr),
        });
        for e in children {
            all.push(NfsDirEntry {
                fileid: e.attr.ino.max(1),
                name: filename3::from(e.name.as_bytes()),
                attr: Self::to_fattr(&e.attr),
            });
        }

        let start = if start_after == 0 {
            0
        } else {
            all.iter()
                .position(|e| e.fileid == start_after)
                .map(|i| i + 1)
                .unwrap_or(0)
        };
        let rest = all.len().saturating_sub(start);
        let take = rest.min(max_entries.max(1));
        let end = start + take >= all.len();
        Ok(ReadDirResult {
            entries: all.into_iter().skip(start).take(take).collect(),
            end,
        })
    }

    async fn symlink(
        &self,
        _dirid: fileid3,
        _linkname: &filename3,
        _symlink: &nfspath3,
        _attr: &sattr3,
    ) -> std::result::Result<(fileid3, fattr3), nfsstat3> {
        Err(nfsstat3::NFS3ERR_NOTSUPP)
    }

    async fn readlink(&self, _id: fileid3) -> std::result::Result<nfspath3, nfsstat3> {
        Err(nfsstat3::NFS3ERR_NOTSUPP)
    }
}

#[cfg(test)]
mod tests {
    use super::NfsFs;
    use crate::error::AppError;
    use nfsserve::nfs::nfsstat3;

    #[test]
    fn maps_not_found() {
        assert!(matches!(
            NfsFs::map_err(AppError::NotFound("/x".into())),
            nfsstat3::NFS3ERR_NOENT
        ));
    }
}
