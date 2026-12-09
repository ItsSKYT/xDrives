use gpui::{App, Hsla};
use gpui_component::{ActiveTheme, Theme, ThemeMode, ThemeSet};
use std::rc::Rc;
use xdrives_core::manager::{Manager, Status};

pub fn init(m: &Manager, cx: &mut App) {
    let set: ThemeSet = serde_json::from_str(include_str!("../../assets/theme.json")).expect("theme.json");
    Theme::update(cx, |t| {
        for c in set.themes {
            match c.mode {
                ThemeMode::Light => t.light_theme = Rc::new(c),
                ThemeMode::Dark => t.dark_theme = Rc::new(c),
            }
        }
    });
    apply(&m.settings().theme, cx);
}
pub fn apply(name: &str, cx: &mut App) {
    match name {
        "light" => Theme::change(ThemeMode::Light, None, cx),
        "dark" => Theme::change(ThemeMode::Dark, None, cx),
        _ => Theme::sync_system_appearance(None, cx),
    }
}
/// Kolor stanu dysku: okno jest szare, barwę mają tylko ostrzeżenia i błędy.
pub fn status(s: &Status, offline: bool, cx: &App) -> Hsla {
    let t = cx.theme();
    match s {
        Status::On if offline => t.warning,
        Status::On => t.foreground,
        Status::Off => t.muted_foreground,
        Status::Failed(_) => t.danger,
        Status::Connecting | Status::Stopping | Status::Retrying(_) => t.warning,
    }
}
