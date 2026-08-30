export type Protocol =
  | "sftp"
  | "webdav"
  | "ftp"
  | "ftps"
  | "smb"
  | "google_drive"
  | "onedrive"
  | "dropbox"
  | "s3";

export type DriveStatus = "connected" | "connecting" | "disconnected" | "error";

export interface ConnectionExtra {
  private_key_path?: string | null;
  use_agent?: boolean;
  known_hosts_strict?: boolean;
  webdav_https?: boolean;
  smb_share?: string | null;
  smb_domain?: string | null;
  bucket?: string | null;
  region?: string | null;
  endpoint?: string | null;
  path_style?: boolean;
  access_key_id?: string | null;
  oauth_client_id?: string | null;
  oauth_client_secret?: string | null;
  oauth_tenant?: string | null;
  cache_ttl_ms?: number | null;
  chunk_size?: number | null;
  cache_size_mb?: number | null;
}

export interface SecretBundle {
  password?: string | null;
  private_key?: string | null;
  passphrase?: string | null;
  access_token?: string | null;
  refresh_token?: string | null;
  token_expires_at?: string | null;
  secret_key?: string | null;
  session_token?: string | null;
}

export interface DriveSnapshot {
  id: string;
  name: string;
  protocol: Protocol;
  mount_point: string;
  status: DriveStatus;
  error?: string | null;
  used_bytes: number;
  total_bytes: number;
  bytes_in_per_sec: number;
  bytes_out_per_sec: number;
  autostart: boolean;
  readonly: boolean;
  endpoint: string;
}

export interface AppSettings {
  language: string;
  start_minimized: boolean;
  autostart_app: boolean;
  notify_on_error: boolean;
  notify_on_mount: boolean;
  default_cache_size_mb: number;
  default_chunk_size: number;
  keepalive_secs: number;
  reconnect_max_backoff_secs: number;
  theme: string;
}

export interface DriverStatusInfo {
  available: boolean;
  kind: string;
  version?: string | null;
  install_hint: string;
  install_url: string;
}

export interface TestConnectionResult {
  ok: boolean;
  message: string;
  latency_ms: number;
  listing: string[];
}

export interface ConnectionConfig {
  id: string;
  name: string;
  protocol: Protocol;
  host?: string | null;
  port?: number | null;
  username?: string | null;
  remote_path: string;
  mount_point: string;
  readonly: boolean;
  autostart: boolean;
  extra: ConnectionExtra;
}

export interface UpdateConnectionRequest {
  id: string;
  name?: string | null;
  host?: string | null;
  port?: number | null;
  username?: string | null;
  remote_path?: string | null;
  mount_point?: string | null;
  readonly?: boolean | null;
  autostart?: boolean | null;
  extra?: ConnectionExtra | null;
  secrets?: SecretBundle | null;
}

export interface NewConnectionRequest {
  name: string;
  protocol: Protocol;
  host?: string | null;
  port?: number | null;
  username?: string | null;
  remote_path?: string | null;
  mount_point?: string | null;
  readonly: boolean;
  autostart: boolean;
  extra?: ConnectionExtra | null;
  secrets?: SecretBundle | null;
}

export type View = "dashboard" | "add" | "settings";
