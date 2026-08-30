use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use tauri::{AppHandle, Emitter};
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::error::{AppError, Result};
use crate::i18n::Lang;
use crate::models::{
    AppSettings, ConnectionConfig, DriveSnapshot, DriveStatus, NewConnectionRequest,
    StoredConfig, UpdateConnectionRequest,
};
use crate::mount::{self, MountGuard};
use crate::platform::notify;
use crate::protocols;
use crate::security::{self, ConfigStore};
use crate::vfs::{CachedBackend, VfsBackend};

struct LiveDrive {
    backend: Arc<CachedBackend>,
    mount: Option<MountGuard>,
    status: DriveStatus,
    error: Option<String>,
}

pub struct AppState {
    config: ConfigStore,
    lives: RwLock<HashMap<Uuid, LiveDrive>>,
    app: Mutex<Option<AppHandle>>,
}

impl AppState {
    pub fn new() -> Result<Self> {
        Ok(Self {
            config: ConfigStore::load()?,
            lives: RwLock::new(HashMap::new()),
            app: Mutex::new(None),
        })
    }

    pub fn attach(&self, app: AppHandle) {
        *self.app.lock() = Some(app);
    }

    pub fn settings_blocking(&self) -> AppSettings {
        self.config.get().settings
    }

    pub fn snapshots_blocking(&self) -> Vec<DriveSnapshot> {
        let cfg = self.config.get();
        cfg.connections
            .iter()
            .map(|c| DriveSnapshot {
                id: c.id,
                name: c.name.clone(),
                protocol: c.protocol,
                mount_point: c.mount_point.clone(),
                status: DriveStatus::Disconnected,
                error: None,
                used_bytes: 0,
                total_bytes: 0,
                bytes_in_per_sec: 0,
                bytes_out_per_sec: 0,
                autostart: c.autostart,
                readonly: c.readonly,
                endpoint: c.endpoint_label(),
            })
            .collect()
    }

    pub fn stored(&self) -> StoredConfig {
        self.config.get()
    }

    pub async fn list_drives(&self) -> Vec<DriveSnapshot> {
        let cfg = self.config.get();
        let lives = self.lives.read().await;
        let mut out = Vec::new();
        for conn in &cfg.connections {
            if let Some(live) = lives.get(&conn.id) {
                let mut snap = live.backend.snapshot(live.status);
                snap.error = live.error.clone().or(snap.error);
                if let Ok(stat) = live.backend.cached_statfs().await {
                    snap.total_bytes = stat.blocks.saturating_mul(u64::from(stat.bsize));
                    snap.used_bytes = snap
                        .total_bytes
                        .saturating_sub(stat.bfree.saturating_mul(u64::from(stat.bsize)));
                }
                out.push(snap);
            } else {
                out.push(DriveSnapshot {
                    id: conn.id,
                    name: conn.name.clone(),
                    protocol: conn.protocol,
                    mount_point: conn.mount_point.clone(),
                    status: DriveStatus::Disconnected,
                    error: None,
                    used_bytes: 0,
                    total_bytes: 0,
                    bytes_in_per_sec: 0,
                    bytes_out_per_sec: 0,
                    autostart: conn.autostart,
                    readonly: conn.readonly,
                    endpoint: conn.endpoint_label(),
                });
            }
        }
        out
    }

    pub async fn snapshot(&self, id: Uuid) -> Option<DriveSnapshot> {
        self.list_drives().await.into_iter().find(|d| d.id == id)
    }

    pub async fn add_connection(
        &self,
        req: NewConnectionRequest,
    ) -> Result<ConnectionConfig> {
        let mut conn = ConnectionConfig::new(req.name, req.protocol);
        conn.host = req.host;
        conn.port = req.port.or(req.protocol.default_port());
        conn.username = req.username;
        conn.remote_path = req.remote_path.unwrap_or_else(|| "/".into());
        conn.readonly = req.readonly;
        conn.autostart = req.autostart;
        if let Some(extra) = req.extra {
            conn.extra = extra;
        }
        let used: Vec<String> = self
            .config
            .get()
            .connections
            .iter()
            .map(|c| c.mount_point.clone())
            .collect();
        conn.mount_point = crate::platform::drivers::allocate_mount_point(
            &conn.name,
            req.mount_point.as_deref().filter(|s| !s.is_empty()),
            &used,
        );
        if let Some(secrets) = req.secrets {
            security::store_secrets(conn.id, &secrets)?;
        }
        self.config.upsert_connection(conn.clone())?;
        self.emit_drives().await;
        Ok(conn)
    }

    pub async fn update_connection(
        &self,
        req: UpdateConnectionRequest,
    ) -> Result<ConnectionConfig> {
        let mut conn = self
            .config
            .connection(req.id)
            .ok_or_else(|| AppError::NotFound(req.id.to_string()))?;
        if let Some(v) = req.name {
            conn.name = v;
        }
        if let Some(v) = req.host {
            conn.host = Some(v);
        }
        if let Some(v) = req.port {
            conn.port = Some(v);
        }
        if let Some(v) = req.username {
            conn.username = Some(v);
        }
        if let Some(v) = req.remote_path {
            conn.remote_path = v;
        }
        if let Some(v) = req.mount_point {
            conn.mount_point = v;
        }
        if let Some(v) = req.readonly {
            conn.readonly = v;
        }
        if let Some(v) = req.autostart {
            conn.autostart = v;
        }
        if let Some(v) = req.extra {
            conn.extra = v;
        }
        conn.updated_at = chrono::Utc::now();
        if let Some(incoming) = req.secrets {
            let mut secrets = security::load_secrets(conn.id).unwrap_or_default();
            if incoming.password.as_ref().is_some_and(|s| !s.is_empty()) {
                secrets.password = incoming.password;
            }
            if incoming.passphrase.as_ref().is_some_and(|s| !s.is_empty()) {
                secrets.passphrase = incoming.passphrase;
            }
            if incoming.secret_key.as_ref().is_some_and(|s| !s.is_empty()) {
                secrets.secret_key = incoming.secret_key;
            }
            if incoming.private_key.as_ref().is_some_and(|s| !s.is_empty()) {
                secrets.private_key = incoming.private_key;
            }
            security::store_secrets(conn.id, &secrets)?;
        }
        let was_mounted = self.lives.read().await.contains_key(&conn.id);
        if was_mounted {
            let _ = self.unmount(conn.id).await;
        }
        self.config.upsert_connection(conn.clone())?;
        if was_mounted {
            let _ = self.mount(conn.id).await;
        }
        self.emit_drives().await;
        Ok(conn)
    }

    pub async fn delete_connection(&self, id: Uuid) -> Result<()> {
        let _ = self.unmount(id).await;
        self.config.remove_connection(id)?;
        security::delete_secrets(id)?;
        self.emit_drives().await;
        Ok(())
    }

    pub async fn mount(&self, id: Uuid) -> Result<DriveSnapshot> {
        let conn = self
            .config
            .connection(id)
            .ok_or_else(|| AppError::NotFound(id.to_string()))?;
        {
            let mut lives = self.lives.write().await;
            if let Some(live) = lives.get_mut(&id) {
                live.status = DriveStatus::Connecting;
                live.error = None;
            }
        }
        self.emit_drives().await;
        let secrets = security::load_secrets(id)?;
        let settings = self.config.get().settings;
        let backend = protocols::build_cached(
            &conn,
            secrets,
            settings.keepalive_secs,
            settings.reconnect_max_backoff_secs,
            settings.default_cache_size_mb,
        )?;
        if let Err(err) = VfsBackend::connect(backend.keepalive().as_ref()).await {
            let msg = err.to_string();
            self.fail(id, &msg).await;
            return Err(err);
        }
        match mount::mount_drive(backend.clone()) {
            Ok(guard) => {
                let mut lives = self.lives.write().await;
                lives.insert(
                    id,
                    LiveDrive {
                        backend,
                        mount: Some(guard),
                        status: DriveStatus::Connected,
                        error: None,
                    },
                );
                drop(lives);
                self.notify_mount(&conn);
                self.emit_drives().await;
                Ok(self.snapshot(id).await.unwrap())
            }
            Err(err) => {
                backend.stop().await;
                self.fail(id, &err.to_string()).await;
                Err(err)
            }
        }
    }

    pub async fn unmount(&self, id: Uuid) -> Result<()> {
        let live = self.lives.write().await.remove(&id);
        if let Some(live) = live {
            if let Some(m) = live.mount {
                m.unmount();
            }
            live.backend.stop().await;
        }
        self.emit_drives().await;
        Ok(())
    }

    pub async fn unmount_all(&self) {
        let ids: Vec<Uuid> = self.lives.read().await.keys().copied().collect();
        for id in ids {
            let _ = self.unmount(id).await;
        }
    }

    pub async fn mount_all_autostart(&self) -> Result<()> {
        let ids: Vec<Uuid> = self
            .config
            .get()
            .connections
            .into_iter()
            .filter(|c| c.autostart)
            .map(|c| c.id)
            .collect();
        for id in ids {
            if let Err(err) = self.mount(id).await {
                tracing::warn!("autostart mount {id} failed: {err}");
            }
        }
        Ok(())
    }

    pub fn save_settings(&self, settings: AppSettings) -> Result<AppSettings> {
        self.config.update(|cfg| {
            cfg.settings = settings.clone();
            Ok(settings.clone())
        })
    }

    async fn fail(&self, id: Uuid, msg: &str) {
        let mut lives = self.lives.write().await;
        if let Some(live) = lives.get_mut(&id) {
            live.status = DriveStatus::Error;
            live.error = Some(msg.to_string());
        }
        drop(lives);
        let app = self.app.lock().clone();
        if let Some(app) = app {
            let lang = Lang::detect(&self.settings_blocking().language);
            if self.settings_blocking().notify_on_error {
                notify::notify_error(&app, lang, msg);
            }
        }
        self.emit_drives().await;
    }

    fn notify_mount(&self, conn: &ConnectionConfig) {
        let app = self.app.lock().clone();
        if let Some(app) = app {
            let settings = self.settings_blocking();
            if settings.notify_on_mount {
                notify::notify(
                    &app,
                    Lang::detect(&settings.language),
                    "notify.mounted",
                    &format!("{} → {}", conn.name, conn.mount_point),
                );
            }
        }
    }

    async fn emit_drives(&self) {
        let app = self.app.lock().clone();
        if let Some(app) = app {
            let snaps = self.list_drives().await;
            let _ = app.emit("drives://changed", snaps);
        }
    }
}
