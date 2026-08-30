use crate::app_state::AppState;
use crate::error::Result;
use crate::models::{
    AppSettings, ConnectionConfig, DriveSnapshot, DriverStatus, NewConnectionRequest,
    TestConnectionResult, UpdateConnectionRequest,
};
use crate::platform::drivers;
use crate::protocols;
use crate::security;
use tauri::State;
use uuid::Uuid;

#[tauri::command]
pub async fn list_drives(state: State<'_, AppState>) -> Result<Vec<DriveSnapshot>> {
    Ok(state.list_drives().await)
}

#[tauri::command]
pub async fn get_settings(state: State<'_, AppState>) -> Result<AppSettings> {
    Ok(state.settings_blocking())
}

#[tauri::command]
pub async fn save_settings(
    state: State<'_, AppState>,
    settings: AppSettings,
) -> Result<AppSettings> {
    state.save_settings(settings)
}

#[tauri::command]
pub async fn get_connection(state: State<'_, AppState>, id: Uuid) -> Result<ConnectionConfig> {
    state
        .stored()
        .connections
        .into_iter()
        .find(|c| c.id == id)
        .ok_or_else(|| crate::error::AppError::NotFound(id.to_string()))
}

#[tauri::command]
pub async fn open_ssh(state: State<'_, AppState>, id: Uuid) -> Result<()> {
    let conn = state
        .stored()
        .connections
        .into_iter()
        .find(|c| c.id == id)
        .ok_or_else(|| crate::error::AppError::NotFound(id.to_string()))?;
    if conn.protocol != crate::models::Protocol::Sftp {
        return Err(crate::error::AppError::Message(
            "SSH is available only for SFTP connections.".into(),
        ));
    }
    crate::platform::remote_shell::spawn_ssh_id(conn.id)
}

#[tauri::command]
pub async fn add_connection(
    state: State<'_, AppState>,
    request: NewConnectionRequest,
) -> Result<ConnectionConfig> {
    state.add_connection(request).await
}

#[tauri::command]
pub async fn update_connection(
    state: State<'_, AppState>,
    request: UpdateConnectionRequest,
) -> Result<ConnectionConfig> {
    state.update_connection(request).await
}

#[tauri::command]
pub async fn delete_connection(state: State<'_, AppState>, id: Uuid) -> Result<()> {
    state.delete_connection(id).await
}

#[tauri::command]
pub async fn mount_drive(state: State<'_, AppState>, id: Uuid) -> Result<DriveSnapshot> {
    state.mount(id).await
}

#[tauri::command]
pub async fn unmount_drive(state: State<'_, AppState>, id: Uuid) -> Result<()> {
    state.unmount(id).await
}

#[tauri::command]
pub async fn mount_all(state: State<'_, AppState>) -> Result<()> {
    state.mount_all_autostart().await
}

#[tauri::command]
pub async fn unmount_all(state: State<'_, AppState>) -> Result<()> {
    state.unmount_all().await;
    Ok(())
}

#[tauri::command]
pub async fn test_connection(
    request: NewConnectionRequest,
) -> Result<TestConnectionResult> {
    let mut conn = ConnectionConfig::new(request.name, request.protocol);
    conn.host = request.host;
    conn.port = request.port.or(request.protocol.default_port());
    conn.username = request.username;
    conn.remote_path = request.remote_path.unwrap_or_else(|| "/".into());
    if let Some(extra) = request.extra {
        conn.extra = extra;
    }
    let secrets = request.secrets.unwrap_or_default();
    match protocols::test_connection(&conn, secrets).await {
        Ok(r) => Ok(r),
        Err(e) => Ok(protocols::map_test_err(e)),
    }
}

#[tauri::command]
pub async fn oauth_connect(
    state: State<'_, AppState>,
    id: Uuid,
) -> Result<ConnectionConfig> {
    let conn = state
        .stored()
        .connections
        .into_iter()
        .find(|c| c.id == id)
        .ok_or_else(|| crate::error::AppError::NotFound(id.to_string()))?;
    let bundle = crate::oauth::authorize_with_redirect(conn.protocol, &conn.extra).await?;
    security::store_secrets(id, &bundle)?;
    Ok(conn)
}

#[tauri::command]
pub async fn oauth_connect_new(
    protocol: crate::models::Protocol,
    extra: crate::models::ConnectionExtra,
) -> Result<crate::models::SecretBundle> {
    crate::oauth::authorize_with_redirect(protocol, &extra).await
}

#[tauri::command]
pub async fn driver_status() -> Result<DriverStatus> {
    Ok(drivers::check())
}

#[tauri::command]
pub async fn default_mount(name: String, state: State<'_, AppState>) -> Result<String> {
    let used: Vec<String> = state
        .stored()
        .connections
        .into_iter()
        .map(|c| c.mount_point)
        .collect();
    Ok(drivers::default_mount_point(&name, &used))
}

#[tauri::command]
pub async fn open_mount(path: String) -> Result<()> {
    drivers::open_in_file_manager(&path)
}

#[tauri::command]
pub async fn detected_language(state: State<'_, AppState>) -> Result<String> {
    Ok(crate::i18n::Lang::detect(&state.settings_blocking().language).code().into())
}

#[tauri::command]
pub async fn suggest_free_letter(state: State<'_, AppState>) -> Result<String> {
    let used: Vec<String> = state
        .stored()
        .connections
        .into_iter()
        .map(|c| c.mount_point)
        .collect();
    Ok(drivers::default_mount_point("drive", &used))
}
