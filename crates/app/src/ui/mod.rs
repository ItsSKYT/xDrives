//! Okno programu.
mod form;
mod kit;
mod list;
mod prefs;
pub mod theme;

use crate::i18n::en;
use gpui::*;
use gpui_component::{Root, TitleBar};
use std::borrow::Cow;
use std::sync::Arc;
use xdrives_core::config::Connection;
use xdrives_core::manager::Manager;

#[derive(Clone)]
pub struct Assets;
impl AssetSource for Assets {
    fn load(&self, p: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if p == "icon.png" {
            return Ok(Some(Cow::Borrowed(include_bytes!("../../assets/icon.png"))));
        }
        gpui_kit_assets::Assets.load(p)
    }
    fn list(&self, p: &str) -> Result<Vec<SharedString>> {
        gpui_kit_assets::Assets.list(p)
    }
}

pub fn title(c: &Connection) -> String {
    if !c.name.trim().is_empty() {
        return c.name.trim().into();
    }
    let e = c.endpoint();
    if e.is_empty() { c.protocol.label().into() } else { e }
}
pub fn connected(n: usize) -> String {
    if en() {
        return format!("{n} connected");
    }
    match n {
        0 => "brak połączonych".into(),
        1 => "1 połączony".into(),
        2..=4 => format!("{n} połączone"),
        _ => format!("{n} połączonych"),
    }
}
/// 1234567 → „1,2 MB”.
pub fn bytes(n: u64) -> String {
    let (mut x, mut i) = (n as f64, 0);
    while x >= 999.5 && i < 5 {
        x /= 1024.0;
        i += 1;
    }
    let s = if i == 0 || x >= 99.95 { format!("{x:.0}") } else { format!("{x:.1}") };
    let s = if en() { s } else { s.replace('.', ",") };
    format!("{s} {}", ["B", "KB", "MB", "GB", "TB", "PB"][i])
}

struct Win(WindowHandle<Root>);
impl Global for Win {}

/// Pokazuje okno; gdy jest w zasobniku, otwiera je na nowo.
pub fn show(m: &Arc<Manager>, cx: &mut App) {
    if let Some(w) = cx.try_global::<Win>().map(|w| w.0) {
        if w.update(cx, |_, window, _| window.activate_window()).is_ok() {
            return;
        }
    }
    let m = m.clone();
    let o = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(460.), px(660.)), cx))),
        window_min_size: Some(size(px(400.), px(400.))),
        titlebar: Some(TitlebarOptions { title: Some("xDrives".into()), ..TitleBar::title_bar_options() }),
        app_id: Some("xdrives".into()),
        ..TitleBar::window_options()
    };
    let open = cx.open_window(o, move |window, cx| {
        let s = cx.new(|cx| list::Shell::new(m.clone(), window, cx));
        window
            .observe_window_appearance(move |_, cx| {
                let th = m.settings().theme;
                if th == "auto" {
                    theme::apply(&th, cx);
                }
            })
            .detach();
        cx.new(|cx| Root::new(s, window, cx))
    });
    cx.spawn(async move |cx| match open.await {
        Ok(w) => cx.update(|cx| {
            cx.set_global(Win(w));
            let _ = w.update(cx, |_, window, _| window.activate_window());
        }),
        Err(e) => tracing::error!("okno: {e}"),
    })
    .detach();
}
