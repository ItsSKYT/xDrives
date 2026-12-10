//! Ustawienia programu; każda zmiana działa od razu.
use super::list::Close;
use super::kit::{self, btn, label, line, up, PAD};
use super::theme;
use crate::i18n::{self, t};
use gpui::*;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::ScrollableElement;
use gpui_component::switch::Switch;
use gpui_component::{h_flex, v_flex, IconName};
use std::sync::Arc;
use xdrives_core::config::{self, Settings};
use xdrives_core::manager::Manager;

pub struct Prefs {
    m: Arc<Manager>,
    s: Settings,
    cache: Entity<InputState>,
}
impl EventEmitter<Close> for Prefs {}
impl Prefs {
    pub fn new(m: Arc<Manager>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let s = m.settings();
        let gb = format!("{}", (s.default_cache_size_mb as f64 / 102.4).round() / 10.0);
        let cache = cx.new(|cx| InputState::new(window, cx).default_value(gb));
        cx.subscribe(&cache, |p, i, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                if let Ok(x) = i.read(cx).value().trim().replace(',', ".").parse::<f64>() {
                    if (0.25..=100_000.0).contains(&x) {
                        p.s.default_cache_size_mb = (x * 1024.0) as u64;
                        p.save(cx);
                    }
                }
            }
        })
        .detach();
        Self { m, s, cache }
    }
    fn save(&mut self, cx: &mut Context<Self>) {
        if let Err(e) = self.m.set_settings(self.s.clone()) {
            tracing::error!("ustawienia: {e}");
        }
        cx.notify();
    }
    fn choice(
        &self, id: &'static str, opts: &[(&'static str, &'static str)], now: &str, set: fn(&mut Self, &str, &mut App),
        cx: &mut Context<Self>,
    ) -> Div {
        let all = opts
            .iter()
            .map(|(val, text)| {
                let val = *val;
                let f = cx.listener(move |p, _: &ClickEvent, _, cx| {
                    set(p, val, cx);
                    p.save(cx);
                });
                ((*text).into(), val == now, Box::new(f) as kit::ClickHandler)
            })
            .collect();
        kit::segments(id, opts.len() as u16, all, cx)
    }
    fn toggle(&self, first: bool, id: &'static str, text: &'static str, on: bool, set: fn(&mut Self, bool), cx: &mut Context<Self>) -> Div {
        let sw = Switch::new(id).checked(on).accessibility_label(text).on_click(cx.listener(move |p, on: &bool, _, cx| {
            set(p, *on);
            p.save(cx);
        }));
        line(first, up(text), sw, cx)
    }
}
impl Render for Prefs {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.s.clone();
        let themes = [("auto", t("Jak system", "System")), ("light", t("Jasny", "Light")), ("dark", t("Ciemny", "Dark"))];
        let langs = [("auto", t("Jak system", "System")), ("pl", "Polski"), ("en", "English")];
        let th = self.choice(
            "th",
            &themes,
            &s.theme,
            |p, v, cx| {
                p.s.theme = v.into();
                theme::apply(v, cx);
            },
            cx,
        );
        let lang = self.choice(
            "lang",
            &langs,
            &s.language,
            |p, v, cx| {
                p.s.language = v.into();
                i18n::set(v);
                cx.refresh_windows();
            },
            cx,
        );
        let run = self.toggle(
            true,
            "run",
            t("Uruchamiaj razem z systemem", "Start at login"),
            s.autostart_app,
            |p, v| {
                p.s.autostart_app = v;
                crate::sys::autorun(v);
            },
            cx,
        );
        let min = t("Nie pokazuj okna przy starcie", "Start without a window");
        let min = self.toggle(false, "min", min, s.start_minimized, |p, v| p.s.start_minimized = v, cx);
        let ne = t("Gdy coś się nie uda", "When something fails");
        let ne = self.toggle(true, "ne", ne, s.notify_on_error, |p, v| p.s.notify_on_error = v, cx);
        let nm = t("Gdy dysk się podłączy", "When a drive connects");
        let nm = self.toggle(false, "nm", nm, s.notify_on_mount, |p, v| p.s.notify_on_mount = v, cx);
        let nv = t("Gdy jest nowa wersja programu", "When a new version is out");
        let nv = self.toggle(false, "nv", nv, s.check_updates, |p, v| p.s.check_updates = v, cx);
        let back = kit::tool("back", IconName::ArrowLeft, t("Wróć", "Back")).on_click(cx.listener(|_, _, _, cx| cx.emit(Close::Cancel)));
        let log = btn("log", None, t("Pokaż dziennik", "Show log")).on_click(|_, _, _| {
            crate::sys::show_text(&config::data_dir().join("xdrives.log"));
        });
        let group = |name: &'static str, body: Div, cx: &App| v_flex().gap(px(6.)).child(label(name, cx)).child(body);
        let cache = line(
            true,
            v_flex().child(t("Miejsce dla każdego dysku (GB)", "Space for each drive (GB)")).child(label(
                t("Zadziała po ponownym podłączeniu dysku.", "Takes effect when the drive reconnects."),
                cx,
            )),
            div().w(px(84.)).child(Input::new(&self.cache)),
            cx,
        );
        let start = kit::card(cx).child(run).child(min);
        let notes = kit::card(cx).child(ne).child(nm).child(nv);
        let cache = kit::card(cx).child(cache);
        v_flex().size_full().child(kit::head(back, t("Ustawienia", "Settings"))).child(
            div().flex_1().min_h_0().child(
                v_flex().size_full().overflow_y_scrollbar().child(
                    v_flex()
                        .px(PAD)
                        .pb(PAD)
                        .gap(px(16.))
                        .child(group(t("Wygląd", "Appearance"), th, cx))
                        .child(group(t("Język", "Language"), lang, cx))
                        .child(group(t("Uruchamianie", "Startup"), start, cx))
                        .child(group(t("Powiadomienia", "Notifications"), notes, cx))
                        .child(group(t("Pamięć podręczna", "Cache"), cache, cx))
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(label(format!("xDrives {}", env!("CARGO_PKG_VERSION")), cx))
                                .child(log),
                        ),
                ),
            ),
        )
    }
}
