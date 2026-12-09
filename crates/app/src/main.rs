//! xDrives: dyski zdalne jako zwykłe dyski.
#![cfg_attr(windows, windows_subsystem = "windows")]
mod console;
mod i18n;
mod sys;
mod tray;
mod ui;

use futures::channel::mpsc;
use futures::StreamExt;
use gpui::{App, QuitMode};
use i18n::t;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use xdrives_core::config;
use xdrives_core::manager::{Manager, Note, Status};

static MANAGER: OnceLock<Arc<Manager>> = OnceLock::new();

fn log_to_file() {
    let d = config::data_dir();
    let _ = std::fs::create_dir_all(&d);
    let f = d.join("xdrives.log");
    if std::fs::metadata(&f).is_ok_and(|m| m.len() > 4 << 20) {
        let _ = std::fs::rename(&f, d.join("xdrives.old.log"));
    }
    if let Ok(o) = std::fs::OpenOptions::new().create(true).append(true).open(f) {
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_target(false)
            .with_writer(std::sync::Mutex::new(o))
            .init();
    }
    let old = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        tracing::error!("panika: {p}");
        old(p);
    }));
}
fn note(n: Note) {
    let Some(m) = MANAGER.get() else { return };
    let s = m.settings();
    match n {
        Note::Mounted { name, place } if s.notify_on_mount => {
            tray::notify(&name, &format!("{} {place}", t("Dysk jest gotowy:", "The drive is ready:")), false)
        }
        Note::Failed { name, error } if s.notify_on_error => tray::notify(&name, &i18n::err(&error), true),
        Note::Transfer { name, file, error } if s.notify_on_error => {
            let m = t("Nie wysłano pliku", "File not uploaded");
            tray::notify(&name, &format!("{m} {file}: {}", i18n::err(&error)), true)
        }
        Note::Conflict { name, file } if s.notify_on_error => {
            let m = t("Plik zmienił się też na serwerze. Twoja wersja:", "The file also changed on the server. Your version:");
            tray::notify(&name, &format!("{m} {file}"), true)
        }
        _ => {}
    }
}
#[cfg(target_os = "macos")]
gpui::actions!(xdrives, [QuitApp, HideApp]);
/// Menu na górnym pasku macOS. Bez niego nie działałyby Cmd+Q i Cmd+V.
#[cfg(target_os = "macos")]
fn menu_bar(tx: mpsc::UnboundedSender<tray::Action>, cx: &mut App) {
    use gpui::{KeyBinding, Menu, MenuItem, OsAction};
    use gpui_component::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};
    cx.on_action(move |_: &QuitApp, _| drop(tx.unbounded_send(tray::Action::Quit)));
    cx.on_action(|_: &HideApp, cx| cx.hide());
    cx.bind_keys([KeyBinding::new("cmd-q", QuitApp, None), KeyBinding::new("cmd-h", HideApp, None)]);
    cx.set_menus([
        Menu::new("xDrives").items([
            MenuItem::action(t("Ukryj xDrives", "Hide xDrives"), HideApp),
            MenuItem::separator(),
            MenuItem::action(t("Zakończ xDrives", "Quit xDrives"), QuitApp),
        ]),
        Menu::new(t("Edycja", "Edit")).items([
            MenuItem::os_action(t("Cofnij", "Undo"), Undo, OsAction::Undo),
            MenuItem::os_action(t("Ponów", "Redo"), Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action(t("Wytnij", "Cut"), Cut, OsAction::Cut),
            MenuItem::os_action(t("Kopiuj", "Copy"), Copy, OsAction::Copy),
            MenuItem::os_action(t("Wklej", "Paste"), Paste, OsAction::Paste),
            MenuItem::os_action(t("Zaznacz wszystko", "Select All"), SelectAll, OsAction::SelectAll),
        ]),
    ]);
}
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let has = |x: &str| a.iter().any(|y| y == x);
    if let Some(i) = a.iter().position(|x| x == "--ssh-here") {
        let p = a.get(i + 1).filter(|p| !p.starts_with('-')).map(String::as_str);
        log_to_file();
        std::process::exit(console::here(p));
    }
    if let [f, id, ..] = &a[..] {
        if f == "--ssh" {
            log_to_file();
            return console::run(id);
        }
    }
    if has("--quit") {
        return tray::quit_other();
    }
    if !tray::single(!has("--hidden")) {
        return;
    }
    log_to_file();
    tracing::info!("xDrives {}", env!("CARGO_PKG_VERSION"));
    let m = match Manager::new(note) {
        Ok(m) => m,
        Err(e) => return tracing::error!("start: {e}"),
    };
    let _ = MANAGER.set(m.clone());
    let s = m.settings();
    i18n::set(&s.language);
    if s.autostart_app {
        // Plik mógł zostać przeniesiony w inne miejsce.
        sys::autorun(true);
    }
    sys::install();
    let (tx, mut rx) = mpsc::unbounded();
    #[cfg(target_os = "macos")]
    let tx2 = tx.clone();
    let (menu, end) = (m.clone(), m.clone());
    tray::start(tray::Hooks {
        menu: Box::new(move || {
            let mut v = vec![tray::Item::Text(t("Otwórz xDrives", "Open xDrives").into(), false, tray::Action::Show), tray::Item::Line];
            for d in menu.views() {
                let on = d.wanted();
                let l = d.place.filter(|_| cfg!(windows)).map(|l| format!("{l}  ")).unwrap_or_default();
                v.push(tray::Item::Text(format!("{l}{}", ui::title(&d.conn)), on, tray::Action::Toggle(d.conn.id, !on)));
            }
            if v.len() > 2 {
                v.push(tray::Item::Line);
            }
            v.push(tray::Item::Text(t("Zakończ", "Quit").into(), false, tray::Action::Quit));
            v
        }),
        action: Box::new(move |a| drop(tx.unbounded_send(a))),
        end: Box::new(move || end.shutdown(Duration::from_secs(4))),
    });
    m.start_auto();
    let hidden = has("--hidden") || s.start_minimized;
    let app = gpui_platform::application().with_assets(ui::Assets).with_quit_mode(QuitMode::Explicit);
    let dock = m.clone();
    // Kliknięcie ikony w Docku (macOS).
    app.on_reopen(move |cx| ui::show(&dock, cx));
    app.run(move |cx: &mut App| {
        gpui_component::init(cx);
        tray::attach();
        #[cfg(target_os = "macos")]
        menu_bar(tx2, cx);
        ui::theme::init(&m, cx);
        if !hidden {
            ui::show(&m, cx);
        }
        let m2 = m.clone();
        cx.spawn(async move |cx| {
            while let Some(a) = rx.next().await {
                match a {
                    tray::Action::Show => cx.update(|cx| ui::show(&m, cx)),
                    tray::Action::Toggle(id, on) => m.toggle(id, on),
                    tray::Action::Quit => {
                        let (tx, rx) = futures::channel::oneshot::channel();
                        let x = m.clone();
                        std::thread::spawn(move || {
                            x.shutdown(Duration::from_secs(15));
                            let _ = tx.send(());
                        });
                        let _ = rx.await;
                        tray::remove();
                        cx.update(|cx| cx.quit());
                        return;
                    }
                }
            }
        })
        .detach();
        cx.spawn(async move |cx| loop {
            let n = m2.views().iter().filter(|v| v.status == Status::On).count();
            tray::tip(format!("xDrives – {}", ui::connected(n)));
            cx.background_executor().timer(Duration::from_secs(2)).await;
        })
        .detach();
    });
}
