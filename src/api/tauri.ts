import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { enable, isEnabled, disable } from "@tauri-apps/plugin-autostart";
import type {
  AppSettings,
  ConnectionConfig,
  DriveSnapshot,
  DriverStatusInfo,
  NewConnectionRequest,
  Protocol,
  SecretBundle,
  TestConnectionResult,
  ConnectionExtra,
  UpdateConnectionRequest,
} from "../types";

export async function listDrives(): Promise<DriveSnapshot[]> {
  return invoke("list_drives");
}

export async function getSettings(): Promise<AppSettings> {
  return invoke("get_settings");
}

export async function saveSettings(settings: AppSettings): Promise<AppSettings> {
  return invoke("save_settings", { settings });
}

export async function getConnection(id: string): Promise<ConnectionConfig> {
  return invoke("get_connection", { id });
}

export async function updateConnection(request: UpdateConnectionRequest) {
  return invoke("update_connection", { request });
}

export async function openSsh(id: string) {
  return invoke("open_ssh", { id });
}

export async function addConnection(request: NewConnectionRequest) {
  return invoke("add_connection", { request });
}

export async function deleteConnection(id: string) {
  return invoke("delete_connection", { id });
}

export async function mountDrive(id: string): Promise<DriveSnapshot> {
  return invoke("mount_drive", { id });
}

export async function unmountDrive(id: string) {
  return invoke("unmount_drive", { id });
}

export async function testConnection(request: NewConnectionRequest): Promise<TestConnectionResult> {
  return invoke("test_connection", { request });
}

export async function oauthConnectNew(protocol: Protocol, extra: ConnectionExtra): Promise<SecretBundle> {
  return invoke("oauth_connect_new", { protocol, extra });
}

export async function driverStatus(): Promise<DriverStatusInfo> {
  return invoke("driver_status");
}

export async function defaultMount(name: string): Promise<string> {
  return invoke("default_mount", { name });
}

export async function openMount(path: string) {
  return invoke("open_mount", { path });
}

export async function detectedLanguage(): Promise<string> {
  return invoke("detected_language");
}

export async function onDrivesChanged(cb: (drives: DriveSnapshot[]) => void): Promise<UnlistenFn> {
  return listen<DriveSnapshot[]>("drives://changed", (e) => cb(e.payload));
}

export async function setAppAutostart(on: boolean) {
  if (on) await enable();
  else await disable();
  return isEnabled();
}
