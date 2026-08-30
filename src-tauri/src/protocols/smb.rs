use std::str::FromStr;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use smb::{
    Client, ClientConfig, CreateOptions, Directory, File, FileAccessMask, FileAttributes,
    FileCreateArgs, FileDirectoryInformation, FileDispositionInformation, FileEndOfFileInformation,
    FileRenameInformation, GetLen, ReadAt, Resource, UncPath, WriteAt,
};
use tokio::sync::Mutex;

use crate::error::{AppError, Result};
use crate::models::{ConnectionConfig, SecretBundle};
use crate::vfs::backend::VfsBackend;
use crate::vfs::types::{normalize_path, DirEntry, OpenFlags, SetAttr, StatFs, VfsAttr};

pub struct SmbBackend {
    cfg: ConnectionConfig,
    secrets: SecretBundle,
    client: Mutex<Option<Arc<Client>>>,
}

impl SmbBackend {
    pub fn new(cfg: ConnectionConfig, secrets: SecretBundle) -> Self {
        Self {
            cfg,
            secrets,
            client: Mutex::new(None),
        }
    }

    fn share(&self) -> Result<String> {
        self.cfg
            .extra
            .smb_share
            .clone()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::Invalid("SMB share is required".into()))
    }

    fn unc_root(&self) -> Result<UncPath> {
        let host = self
            .cfg
            .host
            .clone()
            .ok_or_else(|| AppError::Invalid("SMB host required".into()))?;
        let share = self.share()?;
        UncPath::from_str(&format!(r"\\{host}\{share}"))
            .map_err(|e| AppError::Invalid(e.to_string()))
    }

    fn unc_for(&self, path: &str) -> Result<UncPath> {
        let mut unc = self.unc_root()?;
        let rel = normalize_path(path);
        let base = normalize_path(&self.cfg.remote_path);
        let joined = if base == "/" {
            rel
        } else if rel == "/" {
            base
        } else {
            format!("{base}{rel}")
        };
        let trimmed = joined.trim_start_matches('/').replace('/', "\\");
        if !trimmed.is_empty() {
            unc = unc.with_path(&trimmed);
        }
        Ok(unc)
    }

    async fn client(&self) -> Result<Arc<Client>> {
        let mut g = self.client.lock().await;
        if let Some(c) = g.clone() {
            return Ok(c);
        }
        let client = Arc::new(Client::new(ClientConfig::default()));
        let user = self.cfg.username.clone().unwrap_or_default();
        let pass = self.secrets.password.clone().unwrap_or_default();
        let user = if let Some(domain) = &self.cfg.extra.smb_domain {
            format!("{domain}\\{user}")
        } else {
            user
        };
        client
            .share_connect(&self.unc_root()?, &user, pass)
            .await
            .map_err(|e| AppError::Connection(e.to_string()))?;
        *g = Some(client.clone());
        Ok(client)
    }

    async fn open(
        &self,
        path: &str,
        access: FileAccessMask,
    ) -> Result<Resource> {
        let client = self.client().await?;
        let unc = self.unc_for(path)?;
        let args = FileCreateArgs::make_open_existing(access);
        client
            .create_file(&unc, &args)
            .await
            .map_err(|e| AppError::NotFound(e.to_string()))
    }

    async fn close_resource(res: Resource) {
        match res {
            Resource::File(f) => {
                let _ = f.close().await;
            }
            Resource::Directory(d) => {
                let _ = d.close().await;
            }
            Resource::Pipe(p) => {
                let _ = p.close().await;
            }
        }
    }

    async fn into_file(path: &str, resource: Resource) -> Result<File> {
        match resource {
            Resource::File(f) => Ok(f),
            other => {
                Self::close_resource(other).await;
                Err(AppError::IsADirectory(path.into()))
            }
        }
    }
}

async fn resource_attr(res: &Resource) -> VfsAttr {
    match res {
        Resource::File(f) => {
            let size = f.get_len().await.unwrap_or(0);
            VfsAttr::file(size)
        }
        Resource::Directory(_) => VfsAttr::dir(),
        Resource::Pipe(_) => VfsAttr::file(0),
    }
}

#[async_trait]
impl VfsBackend for SmbBackend {
    fn name(&self) -> &str {
        "smb"
    }

    async fn connect(&self) -> Result<()> {
        let _ = self.client().await?;
        Ok(())
    }

    async fn disconnect(&self) -> Result<()> {
        if let Some(c) = self.client.lock().await.take() {
            let _ = c.close().await;
        }
        Ok(())
    }

    async fn is_connected(&self) -> bool {
        self.client.lock().await.is_some()
    }

    async fn keepalive(&self) -> Result<()> {
        self.getattr("/").await.map(|_| ())
    }

    async fn getattr(&self, path: &str) -> Result<VfsAttr> {
        if normalize_path(path) == "/" {
            return Ok(VfsAttr::dir());
        }
        let resource = self
            .open(path, FileAccessMask::new().with_generic_read(true))
            .await?;
        let attr = resource_attr(&resource).await;
        Self::close_resource(resource).await;
        Ok(attr)
    }

    async fn setattr(&self, path: &str, attr: SetAttr) -> Result<VfsAttr> {
        if let Some(size) = attr.size {
            self.truncate(path, size).await?;
        }
        self.getattr(path).await
    }

    async fn readdir(&self, path: &str) -> Result<Vec<DirEntry>> {
        let resource = self
            .open(
                path,
                FileAccessMask::new()
                    .with_generic_read(true)
                    .with_file_read_attributes(true),
            )
            .await?;
        let dir = match resource {
            Resource::Directory(d) => d,
            other => {
                Self::close_resource(other).await;
                return Err(AppError::NotADirectory(path.into()));
            }
        };
        let dir = Arc::new(dir);
        let mut stream = Directory::query::<FileDirectoryInformation>(&dir, "*")
            .await
            .map_err(|e| AppError::Message(e.to_string()))?;
        let mut out = Vec::new();
        while let Some(item) = stream.next().await {
            let info = item.map_err(|e| AppError::Message(e.to_string()))?;
            let name = info.file_name.to_string();
            if name == "." || name == ".." {
                continue;
            }
            let attr = if info.file_attributes.directory() {
                VfsAttr::dir()
            } else {
                VfsAttr::file(info.end_of_file)
            };
            out.push(DirEntry { name, attr });
        }
        let _ = dir.close().await;
        Ok(out)
    }

    async fn mkdir(&self, path: &str) -> Result<VfsAttr> {
        let client = self.client().await?;
        let unc = self.unc_for(path)?;
        let args = FileCreateArgs::make_create_new(
            FileAttributes::new().with_directory(true),
            CreateOptions::new().with_directory_file(true),
        );
        let resource = client
            .create_file(&unc, &args)
            .await
            .map_err(|e| AppError::Message(e.to_string()))?;
        Self::close_resource(resource).await;
        Ok(VfsAttr::dir())
    }

    async fn create(&self, path: &str, _flags: OpenFlags) -> Result<VfsAttr> {
        let client = self.client().await?;
        let unc = self.unc_for(path)?;
        let args = FileCreateArgs::make_overwrite(
            FileAttributes::new(),
            CreateOptions::new().with_non_directory_file(true),
        );
        let resource = client
            .create_file(&unc, &args)
            .await
            .map_err(|e| AppError::Message(e.to_string()))?;
        Self::close_resource(resource).await;
        Ok(VfsAttr::file(0))
    }

    async fn unlink(&self, path: &str) -> Result<()> {
        self.delete_resource(path).await
    }

    async fn rmdir(&self, path: &str) -> Result<()> {
        self.delete_resource(path).await
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        let dest = self.unc_for(to)?;
        let new_name = dest.path().unwrap_or_default().to_string();
        let resource = self
            .open(
                from,
                FileAccessMask::new()
                    .with_generic_read(true)
                    .with_generic_write(true)
                    .with_delete(true),
            )
            .await?;
        if matches!(&resource, Resource::Pipe(_)) {
            Self::close_resource(resource).await;
            return Err(AppError::Invalid("cannot rename a pipe".into()));
        }
        let result = match &resource {
            Resource::File(f) => {
                f.set_info(FileRenameInformation {
                    replace_if_exists: true.into(),
                    root_directory: 0,
                    file_name: new_name.as_str().into(),
                })
                .await
            }
            Resource::Directory(d) => {
                d.set_info(FileRenameInformation {
                    replace_if_exists: true.into(),
                    root_directory: 0,
                    file_name: new_name.as_str().into(),
                })
                .await
            }
            Resource::Pipe(_) => unreachable!(),
        };
        result.map_err(|e| AppError::Message(e.to_string()))?;
        Self::close_resource(resource).await;
        Ok(())
    }

    async fn read(&self, path: &str, offset: u64, size: u32) -> Result<Bytes> {
        let resource = self
            .open(path, FileAccessMask::new().with_generic_read(true))
            .await?;
        let file = Self::into_file(path, resource).await?;
        let mut buf = vec![0u8; size as usize];
        let n = file
            .read_at(&mut buf, offset)
            .await
            .map_err(|e| AppError::Message(e.to_string()))?;
        buf.truncate(n);
        let _ = file.close().await;
        Ok(Bytes::from(buf))
    }

    async fn write(&self, path: &str, offset: u64, data: &[u8]) -> Result<u32> {
        let resource = match self
            .open(
                path,
                FileAccessMask::new()
                    .with_generic_write(true)
                    .with_generic_read(true),
            )
            .await
        {
            Ok(r) => r,
            Err(_) => {
                self.create(path, OpenFlags::read_write()).await?;
                self.open(
                    path,
                    FileAccessMask::new()
                        .with_generic_write(true)
                        .with_generic_read(true),
                )
                .await?
            }
        };
        let file = Self::into_file(path, resource).await?;
        file.write_at(data, offset)
            .await
            .map_err(|e| AppError::Message(e.to_string()))?;
        let _ = file.close().await;
        Ok(data.len() as u32)
    }

    async fn truncate(&self, path: &str, size: u64) -> Result<()> {
        let resource = self
            .open(path, FileAccessMask::new().with_generic_write(true))
            .await?;
        let file = Self::into_file(path, resource).await?;
        file.set_info(FileEndOfFileInformation {
            end_of_file: size,
        })
        .await
        .map_err(|e| AppError::Message(e.to_string()))?;
        let _ = file.close().await;
        Ok(())
    }

    async fn statfs(&self) -> Result<StatFs> {
        Ok(StatFs::default())
    }
}

impl SmbBackend {
    async fn delete_resource(&self, path: &str) -> Result<()> {
        let resource = self
            .open(
                path,
                FileAccessMask::new()
                    .with_delete(true)
                    .with_generic_read(true),
            )
            .await?;
        if matches!(&resource, Resource::Pipe(_)) {
            Self::close_resource(resource).await;
            return Err(AppError::Invalid("cannot delete a pipe".into()));
        }
        let result = match &resource {
            Resource::File(f) => {
                f.set_info(FileDispositionInformation {
                    delete_pending: true.into(),
                })
                .await
            }
            Resource::Directory(d) => {
                d.set_info(FileDispositionInformation {
                    delete_pending: true.into(),
                })
                .await
            }
            Resource::Pipe(_) => unreachable!(),
        };
        result.map_err(|e| AppError::Message(e.to_string()))?;
        Self::close_resource(resource).await;
        Ok(())
    }
}
