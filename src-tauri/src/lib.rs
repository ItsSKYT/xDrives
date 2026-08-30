use tauri::Manager;
use tauri_plugin_autostart::MacosLauncher;

use crate::app_state::AppState;
use crate::platform::tray;

mod app_state;
mod commands;
mod error;
mod i18n;
mod models;
mod mount;
mod oauth;
mod platform;
mod protocols;
mod security;
mod vfs;

pub fn try_cli() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut path = None;
    let mut ssh_here = false;
    let mut ssh_id = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--ssh-here" {
            ssh_here = true;
            if i + 1 < args.len() {
                path = Some(args[i + 1..].join(" "));
            }
            break;
        }
        if args[i] == "--ssh-id" {
            if let Some(id) = args.get(i + 1) {
                ssh_id = Some(id.clone());
            }
            break;
        }
        i += 1;
    }
    if let Some(id) = ssh_id {
        Some(platform::remote_shell::run_ssh_id(&id))
    } else if ssh_here {
        Some(platform::remote_shell::run_ssh_here(path.as_deref()))
    } else {
        None
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let state = AppState::new().expect("failed to load configuration");

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            tray::show_main(app);
        }))
        .plugin(
            tauri_plugin_log::Builder::new()
                .level(log::LevelFilter::Info)
                .build(),
        )
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec!["--autostart"]),
        ))
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            commands::list_drives,
            commands::get_settings,
            commands::save_settings,
            commands::add_connection,
            commands::update_connection,
            commands::get_connection,
            commands::delete_connection,
            commands::mount_drive,
            commands::unmount_drive,
            commands::mount_all,
            commands::unmount_all,
            commands::test_connection,
            commands::oauth_connect,
            commands::oauth_connect_new,
            commands::driver_status,
            commands::default_mount,
            commands::open_mount,
            commands::open_ssh,
            commands::detected_language,
            commands::suggest_free_letter,
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            let state = app.state::<AppState>();
            state.attach(handle.clone());
            let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/icon.png"))?;
            if let Some(win) = handle.get_webview_window("main") {
                let _ = win.set_icon(icon);
            }
            crate::platform::remote_shell::install_hooks();
            tray::build_tray(&handle)?;
            let background =
                tray::launched_in_background() || state.settings_blocking().start_minimized;
            if background {
                tray::hide_to_background(&handle);
            } else {
                tray::show_main(&handle);
            }
            let h = handle.clone();
            tauri::async_runtime::spawn(async move {
                #[cfg(windows)]
                crate::mount::winvfs::cleanup_stale_mounts();
                let state = h.state::<AppState>();
                let _ = state.mount_all_autostart().await;
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                tray::hide_to_background(window.app_handle());
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building xDrives")
        .run(|app, event| match event {
            tauri::RunEvent::ExitRequested { api, .. } => {
                if !tray::is_quitting() {
                    api.prevent_exit();
                    tray::hide_to_background(app);
                }
            }
            tauri::RunEvent::Exit => {
                let state = app.state::<AppState>();
                tauri::async_runtime::block_on(state.unmount_all());
            }
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen { .. } => {
                tray::show_main(app);
            }
            _ => {}
        });
}
