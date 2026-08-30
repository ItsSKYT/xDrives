use std::sync::atomic::{AtomicBool, Ordering};

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};

use crate::app_state::AppState;
use crate::i18n::{t, Lang};
use crate::models::DriveStatus;

static QUITTING: AtomicBool = AtomicBool::new(false);

pub fn launched_in_background() -> bool {
    std::env::args().any(|a| matches!(a.as_str(), "--autostart" | "--hidden"))
}

pub fn is_quitting() -> bool {
    QUITTING.load(Ordering::SeqCst)
}

pub fn hide_to_background(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.hide();
        let _ = win.set_skip_taskbar(true);
    }
    #[cfg(target_os = "macos")]
    {
        let _ = app.set_activation_policy(tauri::ActivationPolicy::Accessory);
    }
}

pub fn show_main(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    {
        let _ = app.set_activation_policy(tauri::ActivationPolicy::Regular);
    }
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.set_skip_taskbar(false);
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

pub fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let lang = current_lang(app);
    let show = MenuItem::with_id(app, "show", t(lang, "tray.show"), true, None::<&str>)?;
    let mount_all =
        MenuItem::with_id(app, "mount_all", t(lang, "tray.mount_all"), true, None::<&str>)?;
    let unmount_all = MenuItem::with_id(
        app,
        "unmount_all",
        t(lang, "tray.unmount_all"),
        true,
        None::<&str>,
    )?;
    let settings =
        MenuItem::with_id(app, "settings", t(lang, "tray.settings"), true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", t(lang, "tray.quit"), true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;

    let drives_menu = build_drives_submenu(app, lang)?;
    let menu = Menu::with_items(
        app,
        &[
            &show,
            &sep,
            &drives_menu,
            &mount_all,
            &unmount_all,
            &sep,
            &settings,
            &quit,
        ],
    )?;

    let icon = tauri::image::Image::from_bytes(include_bytes!("../../icons/icon.png"))
        .map_err(|e| tauri::Error::InvalidIcon(std::io::Error::other(e.to_string())))?;

    TrayIconBuilder::with_id("main")
        .icon(icon)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .tooltip("xDrives")
        .on_menu_event(|app, event| {
            let id = event.id.as_ref().to_string();
            let handle = app.clone();
            tauri::async_runtime::spawn(async move {
                handle_menu(&handle, &id).await;
            });
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let app = tray.app_handle();
                show_main(app);
            }
        })
        .build(app)?;
    Ok(())
}

fn build_drives_submenu(app: &AppHandle, lang: Lang) -> tauri::Result<Submenu<Wry>> {
    let state = app.state::<AppState>();
    let snaps = state.snapshots_blocking();
    let mut items: Vec<MenuItem<Wry>> = Vec::new();
    if snaps.is_empty() {
        items.push(MenuItem::with_id(
            app,
            "no_drives",
            "—",
            false,
            None::<&str>,
        )?);
    } else {
        for d in snaps {
            let mark = match d.status {
                DriveStatus::Connected => "●",
                DriveStatus::Connecting => "◌",
                DriveStatus::Error => "!",
                DriveStatus::Disconnected => "○",
            };
            let label = format!("{mark} {} ({})", d.name, d.mount_point);
            items.push(MenuItem::with_id(
                app,
                format!("drive:{}", d.id),
                label,
                true,
                None::<&str>,
            )?);
        }
    }
    let refs: Vec<&dyn tauri::menu::IsMenuItem<Wry>> = items
        .iter()
        .map(|i| i as &dyn tauri::menu::IsMenuItem<Wry>)
        .collect();
    Submenu::with_items(app, t(lang, "app.name"), true, &refs)
}

fn current_lang(app: &AppHandle) -> Lang {
    if let Some(state) = app.try_state::<AppState>() {
        Lang::detect(&state.settings_blocking().language)
    } else {
        Lang::En
    }
}

async fn handle_menu(app: &AppHandle, id: &str) {
    match id {
        "show" | "settings" => show_main(app),
        "quit" => {
            QUITTING.store(true, Ordering::SeqCst);
            let state = app.state::<AppState>();
            state.unmount_all().await;
            app.exit(0);
        }
        "mount_all" => {
            let state = app.state::<AppState>();
            let _ = state.mount_all_autostart().await;
        }
        "unmount_all" => {
            let state = app.state::<AppState>();
            state.unmount_all().await;
        }
        other if other.starts_with("drive:") => {
            if let Some(id) = other.strip_prefix("drive:") {
                if let Ok(uuid) = uuid::Uuid::parse_str(id) {
                    let state = app.state::<AppState>();
                    if let Some(snap) = state.snapshot(uuid).await {
                        let _ = crate::platform::drivers::open_in_file_manager(&snap.mount_point);
                    }
                }
            }
        }
        _ => {}
    }
}

pub fn refresh_tray(app: &AppHandle) {
    let _ = app;
}
