use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    Sftp,
    Webdav,
    Ftp,
    Ftps,
    Smb,
    GoogleDrive,
    OneDrive,
    Dropbox,
    S3,
}

impl Protocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sftp => "sftp",
            Self::Webdav => "webdav",
            Self::Ftp => "ftp",
            Self::Ftps => "ftps",
            Self::Smb => "smb",
            Self::GoogleDrive => "google_drive",
            Self::OneDrive => "onedrive",
            Self::Dropbox => "dropbox",
            Self::S3 => "s3",
        }
    }

    pub fn is_cloud(self) -> bool {
        matches!(
            self,
            Self::GoogleDrive | Self::OneDrive | Self::Dropbox | Self::S3
        )
    }

    pub fn default_port(self) -> Option<u16> {
        match self {
            Self::Sftp => Some(22),
            Self::Webdav => Some(443),
            Self::Ftp => Some(21),
            Self::Ftps => Some(21),
            Self::Smb => Some(445),
            Self::S3 => Some(443),
            _ => None,
        }
    }

    pub fn category(self) -> ProtocolCategory {
        if self.is_cloud() {
            ProtocolCategory::Cloud
        } else {
            ProtocolCategory::Server
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolCategory {
    Server,
    Cloud,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriveStatus {
    Connected,
    Connecting,
    Disconnected,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionConfig {
    pub id: Uuid,
    pub name: String,
    pub protocol: Protocol,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub username: Option<String>,
    pub remote_path: String,
    pub mount_point: String,
    pub readonly: bool,
    pub autostart: bool,
    pub extra: ConnectionExtra,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl ConnectionConfig {
    pub fn new(name: String, protocol: Protocol) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4(),
            name,
            protocol,
            host: None,
            port: protocol.default_port(),
            username: None,
            remote_path: "/".to_string(),
            mount_point: String::new(),
            readonly: false,
            autostart: false,
            extra: ConnectionExtra::default(),
            created_at: now,
            updated_at: now,
        }
    }

    pub fn endpoint_label(&self) -> String {
        match self.protocol {
            Protocol::GoogleDrive => "Google Drive".into(),
            Protocol::OneDrive => "OneDrive".into(),
            Protocol::Dropbox => "Dropbox".into(),
            Protocol::S3 => self
                .extra
                .bucket
                .clone()
                .unwrap_or_else(|| "S3".into()),
            _ => {
                let host = self.host.clone().unwrap_or_default();
                let port = self.port.unwrap_or(0);
                if port == 0 {
                    host
                } else {
                    format!("{host}:{port}")
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnectionExtra {
    pub private_key_path: Option<String>,
    pub use_agent: bool,
    pub known_hosts_strict: bool,
    pub webdav_https: bool,
    pub smb_share: Option<String>,
    pub smb_domain: Option<String>,
    pub bucket: Option<String>,
    pub region: Option<String>,
    pub endpoint: Option<String>,
    pub path_style: bool,
    pub access_key_id: Option<String>,
    pub oauth_client_id: Option<String>,
    pub oauth_client_secret: Option<String>,
    pub oauth_tenant: Option<String>,
    pub cache_ttl_ms: Option<u64>,
    pub chunk_size: Option<u64>,
    pub cache_size_mb: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretBundle {
    pub password: Option<String>,
    pub private_key: Option<String>,
    pub passphrase: Option<String>,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub token_expires_at: Option<DateTime<Utc>>,
    pub secret_key: Option<String>,
    pub session_token: Option<String>,
}

impl SecretBundle {
    pub fn is_empty(&self) -> bool {
        self.password.is_none()
            && self.private_key.is_none()
            && self.access_token.is_none()
            && self.refresh_token.is_none()
            && self.secret_key.is_none()
    }
}


#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriveSnapshot {
    pub id: Uuid,
    pub name: String,
    pub protocol: Protocol,
    pub mount_point: String,
    pub status: DriveStatus,
    pub error: Option<String>,
    pub used_bytes: u64,
    pub total_bytes: u64,
    pub bytes_in_per_sec: u64,
    pub bytes_out_per_sec: u64,
    pub autostart: bool,
    pub readonly: bool,
    pub endpoint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub language: String,
    pub start_minimized: bool,
    pub autostart_app: bool,
    pub notify_on_error: bool,
    pub notify_on_mount: bool,
    pub default_cache_size_mb: u64,
    pub default_chunk_size: u64,
    pub keepalive_secs: u64,
    pub reconnect_max_backoff_secs: u64,
    pub theme: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            language: "auto".into(),
            start_minimized: false,
            autostart_app: false,
            notify_on_error: true,
            notify_on_mount: true,
            default_cache_size_mb: 512,
            default_chunk_size: 1024 * 1024,
            keepalive_secs: 30,
            reconnect_max_backoff_secs: 60,
            theme: "dark".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredConfig {
    pub version: u32,
    pub settings: AppSettings,
    pub connections: Vec<ConnectionConfig>,
}

impl Default for StoredConfig {
    fn default() -> Self {
        Self {
            version: 1,
            settings: AppSettings::default(),
            connections: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriverStatus {
    pub available: bool,
    pub kind: String,
    pub version: Option<String>,
    pub install_hint: String,
    pub install_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestConnectionResult {
    pub ok: bool,
    pub message: String,
    pub latency_ms: u128,
    pub listing: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewConnectionRequest {
    pub name: String,
    pub protocol: Protocol,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub username: Option<String>,
    pub remote_path: Option<String>,
    pub mount_point: Option<String>,
    pub readonly: bool,
    pub autostart: bool,
    pub extra: Option<ConnectionExtra>,
    pub secrets: Option<SecretBundle>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateConnectionRequest {
    pub id: Uuid,
    pub name: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub username: Option<String>,
    pub remote_path: Option<String>,
    pub mount_point: Option<String>,
    pub readonly: Option<bool>,
    pub autostart: Option<bool>,
    pub extra: Option<ConnectionExtra>,
    pub secrets: Option<SecretBundle>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_defaults() {
        assert_eq!(Protocol::Sftp.default_port(), Some(22));
        assert!(Protocol::GoogleDrive.is_cloud());
        assert!(!Protocol::Sftp.is_cloud());
        assert_eq!(Protocol::S3.as_str(), "s3");
    }

    #[test]
    fn each_connection_gets_own_id() {
        let a = ConnectionConfig::new("SFTP".into(), Protocol::Sftp);
        let b = ConnectionConfig::new("SFTP".into(), Protocol::Sftp);
        assert_ne!(a.id, b.id);
        assert_eq!(a.protocol, b.protocol);
    }
}
