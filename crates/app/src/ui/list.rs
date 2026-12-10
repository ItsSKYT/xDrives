//! Lista dysków: główny widok okna.
use super::form::Form;
use super::prefs::Prefs;
use super::kit::{self, bar, badge, btn, up, PAD};
use super::{bytes, connected, theme, title};
use crate::i18n::{err, t};
use crate::sys;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_component::alert::Alert;
use gpui_component::button::{ButtonVariant, ButtonVariants};
use gpui_component::scroll::ScrollableElement;
use gpui_component::switch::Switch;
use gpui_component::{h_flex, v_flex, ActiveTheme, Disableable, Icon, IconName, TitleBar, WindowExt};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;
use xdrives_core::config::Protocol;
use xdrives_core::manager::{Manager, Status, View};

pub enum Close {
    Cancel,
    /// Zapisano; pokaż to połączenie.
    Saved(Uuid),
}
enum Page {
    List,
    Form(Entity<Form>),
    Prefs(Entity<Prefs>),
}
pub struct Shell {
    m: Arc<Manager>,
    views: Vec<View>,
    /// Numer nowszej wersji programu.
    new: Option<String>,
    open: Option<Uuid>,
    page: Page,
}
impl Shell {
    pub fn new(m: Arc<Manager>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            let r = this.update(cx, |s, cx| {
                let (v, new) = (s.m.views(), s.m.new_version());
                if v != s.views || new != s.new {
                    s.views = v;
                    s.new = new;
                    cx.notify();
                }
            });
            if r.is_err() {
                break;
            }
        })
        .detach();
        Self { views: m.views(), new: m.new_version(), m, open: None, page: Page::List }
    }
    fn edit(&mut self, id: Option<Uuid>, window: &mut Window, cx: &mut Context<Self>) {
        let conn = id.and_then(|id| self.views.iter().find(|v| v.conn.id == id)).map(|v| v.conn.clone());
        let m = self.m.clone();
        let f = cx.new(|cx| Form::new(m, conn, window, cx));
        cx.subscribe(&f, |s, _, e: &Close, cx| s.close(e, cx)).detach();
        self.page = Page::Form(f);
        cx.notify();
    }
    fn prefs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let m = self.m.clone();
        let f = cx.new(|cx| Prefs::new(m, window, cx));
        cx.subscribe(&f, |s, _, e: &Close, cx| s.close(e, cx)).detach();
        self.page = Page::Prefs(f);
        cx.notify();
    }
    fn close(&mut self, e: &Close, cx: &mut Context<Self>) {
        if let Close::Saved(id) = e {
            self.open = Some(*id);
        }
        self.page = Page::List;
        self.refresh(cx);
    }
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.views = self.m.views();
        self.new = self.m.new_version();
        cx.notify();
    }
    fn delete(&mut self, v: &View, window: &mut Window, cx: &mut Context<Self>) {
        let (id, name, left) = (v.conn.id, title(&v.conn), v.transfers.len());
        let me = cx.entity();
        window.open_alert_dialog(cx, move |d, _, _| {
            let me = me.clone();
            let mut text: String = t(
                "Zniknie z listy razem z zapisanym hasłem. Pliki na serwerze zostają.",
                "It will be removed with its saved password. Files on the server stay.",
            )
            .into();
            if left > 0 {
                let w = t("Uwaga: przepadną pliki, które jeszcze się nie wysłały:", "Warning: files not uploaded yet will be lost:");
                text += &format!(" {w} {left}.");
            }
            d.title(format!("{} „{name}”?", t("Usunąć", "Delete")))
                .description(text)
                .show_cancel(true)
                .cancel_text(t("Anuluj", "Cancel"))
                .ok_text(t("Usuń", "Delete"))
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    me.update(cx, |s, cx| {
                        if let Err(e) = s.m.delete(id) {
                            tracing::error!("usuwanie: {e}");
                        }
                        s.refresh(cx);
                    });
                    true
                })
        });
    }

    fn second_line(v: &View) -> String {
        match &v.status {
            Status::Off => t("odłączony", "disconnected").into(),
            Status::Connecting => t("łączenie…", "connecting…").into(),
            Status::Stopping if !v.transfers.is_empty() => {
                format!("{} {}", t("wysyłanie pozostałych plików:", "uploading remaining files:"), v.transfers.len())
            }
            Status::Stopping => t("odłączanie…", "disconnecting…").into(),
            Status::Retrying(e) => format!("{}  {}", t("Ponawiam.", "Retrying."), err(e)),
            Status::Failed(f) => err(&f.text),
            Status::On if v.offline.is_some() => t("brak połączenia, ponawiam…", "offline, reconnecting…").into(),
            Status::On => match v.space {
                Some((total, free)) if total > 0 => format!("{} / {}", bytes(total.saturating_sub(free)), bytes(total)),
                _ => t("bezczynny", "idle").into(),
            },
        }
    }
    fn row(&self, v: &View, cx: &mut Context<Self>) -> AnyElement {
        let id = v.conn.id;
        let open = self.open == Some(id);
        let on = v.status == Status::On;
        let color = theme::status(&v.status, v.offline.is_some(), cx);
        let problem = matches!(v.status, Status::Failed(_) | Status::Retrying(_)) || (on && v.offline.is_some());
        let used = v.space.filter(|s| on && s.0 > 0).map(|(t, f)| (t.saturating_sub(f)) as f32 / t as f32);
        let th = cx.theme();
        let (border, muted, hover, primary, danger, track) =
            (th.border, th.muted_foreground, th.list_hover, th.primary, th.danger, th.muted);
        let letter = if cfg!(windows) {
            v.place.as_deref().and_then(|p| p.chars().next()).unwrap_or('–').to_string()
        } else {
            title(&v.conn).chars().next().unwrap_or('–').to_uppercase().to_string()
        };
        let tile = div()
            .size(px(40.))
            .flex_shrink_0()
            .rounded(px(10.))
            .bg(if v.status == Status::Off { track } else { color.opacity(0.16) })
            .text_color(color)
            .flex()
            .items_center()
            .justify_center()
            .child(div().pb(kit::LIFT).text_size(px(17.)).line_height(px(22.)).font_weight(FontWeight::BOLD).child(letter));
        let busy = if on { v.transfers.len() } else { 0 };
        let moving = on && v.offline.is_none() && v.down + v.up > 0;
        let sub = div().text_size(px(13.)).line_height(px(18.)).text_color(if problem { color } else { muted });
        let sub = if moving {
            sub.child(kit::speed(v.down, v.up))
        } else {
            sub.truncate().child(Self::second_line(v))
        };
        let text = v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(2.))
            .child(
                h_flex()
                    .gap(px(8.))
                    .items_center()
                    .child(div().min_w_0().truncate().pb(kit::LIFT).line_height(px(18.)).font_weight(FontWeight::SEMIBOLD).child(title(&v.conn)))
                    .child(badge(v.conn.protocol.label(), cx))
                    .when(busy > 0, |d| {
                        d.child(
                            h_flex()
                                .flex_shrink_0()
                                .gap(px(2.))
                                .items_center()
                                .text_size(px(12.))
                                .text_color(primary)
                                .child(Icon::new(IconName::ArrowUp).size(px(12.)))
                                .child(up(busy.to_string())),
                        )
                    }),
            )
            .child(sub);
        let key = id.as_u128() as usize;
        let head = h_flex()
            .gap(px(12.))
            .items_center()
            .child(
                h_flex()
                    .id(("row", key))
                    .flex_1()
                    .min_w_0()
                    .gap(px(12.))
                    .items_center()
                    .cursor_pointer()
                    .child(tile)
                    .child(text)
                    .on_click(cx.listener(move |s, e: &ClickEvent, _, cx| {
                        if e.click_count() == 2 {
                            let v = s.views.iter().find(|v| v.conn.id == id && v.status == Status::On);
                            if let Some(l) = v.and_then(|v| v.place.clone()) {
                                sys::open(&l);
                            }
                        }
                        s.open = if s.open == Some(id) { None } else { Some(id) };
                        cx.notify();
                    })),
            )
            .child(
                Switch::new(("sw", key))
                    .checked(v.wanted())
                    .accessibility_label(title(&v.conn))
                    .disabled(v.status == Status::Stopping)
                    .on_click(cx.listener(move |s, on: &bool, _, cx| {
                        s.m.toggle(id, *on);
                        s.refresh(cx);
                    })),
            );
        v_flex()
            .px(PAD)
            .py(px(12.))
            .gap(px(10.))
            .border_b_1()
            .border_color(border)
            .when(!open, |d| d.hover(|d| d.bg(hover)))
            .child(head)
            // Pasek zaczyna się równo z nazwą dysku.
            .when_some(used, |d, u| d.child(bar(u, track, if u > 0.95 { danger } else { primary }).ml(px(52.))))
            .when(open, |d| d.child(self.details(v, cx)))
            .into_any_element()
    }
    fn details(&self, v: &View, cx: &mut Context<Self>) -> AnyElement {
        let id = v.conn.id;
        let th = cx.theme();
        let (muted, danger, primary, track) = (th.muted_foreground, th.danger, th.primary, th.muted);
        let on = v.status == Status::On;
        let key = |k: &'static str, x: String| {
            h_flex()
                .gap(px(12.))
                .items_start()
                .text_size(px(13.))
                .line_height(px(18.))
                .child(div().w(px(88.)).flex_shrink_0().text_color(muted).child(k))
                .child(div().flex_1().min_w_0().child(x))
        };
        let mut b = kit::card(cx).p(px(12.)).gap(px(8.));
        let mut trust = false;
        match &v.status {
            Status::Failed(f) => {
                trust = f.host_key;
                b = b.child(Alert::error("err", err(&f.text)));
            }
            Status::Retrying(e) => b = b.child(Alert::warning("err", err(e))),
            _ => {}
        }
        if trust {
            b = b
                .child(div().text_size(px(13.)).line_height(px(18.)).child(t(
                    "Zaufaj tylko wtedy, gdy wiesz, że serwer zmieniono lub zainstalowano od nowa.",
                    "Trust it only if you know the server was changed or reinstalled.",
                )))
                .child(h_flex().child(
                    btn("trust", None, t("Zaufaj nowemu kluczowi", "Trust the new key")).warning().on_click(
                        cx.listener(move |s, _, _, cx| {
                            s.m.trust(id);
                            s.refresh(cx);
                        }),
                    ),
                ));
        }
        let e = v.conn.endpoint();
        if !e.is_empty() {
            let r = v.conn.root();
            b = b.child(key(t("Adres", "Address"), if r.is_empty() { e } else { format!("{e}/{r}") }));
        }
        if let Some(p) = v.place.clone().filter(|_| on && !cfg!(windows)) {
            b = b.child(key(t("Folder", "Folder"), p));
        }
        if let Some((total, free)) = v.space.filter(|s| on && s.0 > 0) {
            b = b.child(key(t("Wolne", "Free"), format!("{} {} {}", bytes(free), t("z", "of"), bytes(total))));
        }
        if let Some(o) = &v.offline {
            b = b.child(key(t("Połączenie", "Connection"), err(o)));
        }
        for f in &v.conflicts {
            b = b.child(key(t("Konflikt", "Conflict"), f.clone()));
        }
        if !v.transfers.is_empty() {
            b = b.child(key(t("Do wysłania", "To upload"), v.transfers.len().to_string()));
            for x in v.transfers.iter().take(5) {
                let pct = if x.total > 0 { x.done as f32 / x.total as f32 } else { 0. };
                let state = match &x.error {
                    Some(e) => err(e),
                    None if x.active => format!("{} / {}", bytes(x.done), bytes(x.total)),
                    None => t("czeka", "waiting").into(),
                };
                let color = if x.error.is_some() { danger } else { muted };
                b = b.child(
                    v_flex()
                        .gap(px(4.))
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(div().flex_1().min_w_0().truncate().child(x.name.clone()))
                                .child(div().flex_shrink_0().max_w(relative(0.6)).truncate().text_color(color).child(state)),
                        )
                        .when(x.active, |d| d.child(bar(pct, track, primary))),
                );
            }
        }
        let place = v.place.clone();
        let v2 = v.clone();
        let open = btn("open", Some(IconName::FolderOpen), t("Otwórz", "Open")).disabled(!on);
        b.child(
            h_flex()
                .gap(px(8.))
                .pt(px(4.))
                .flex_wrap()
                .child(open.on_click(move |_, _, _| place.iter().for_each(|p| sys::open(p))))
                .when(v.conn.protocol == Protocol::Sftp, |d| {
                    d.child(btn("ssh", Some(IconName::SquareTerminal), "SSH").on_click(move |_, _, _| sys::ssh(id)))
                })
                .child(div().flex_1())
                .child(btn("edit", None, t("Edytuj", "Edit")).on_click(cx.listener(move |s, _, w, cx| s.edit(Some(id), w, cx))))
                .child(btn("del", None, t("Usuń", "Delete")).on_click(cx.listener(move |s, _, w, cx| s.delete(&v2, w, cx)))),
        )
        .into_any_element()
    }
    /// Pasek „jest nowa wersja”.
    fn new_bar(&self, v: &str, cx: &mut Context<Self>) -> Div {
        let (border, bg) = (cx.theme().border, cx.theme().popover);
        let url = xdrives_core::update::page(v);
        h_flex()
            .flex_shrink_0()
            .px(PAD)
            .py(px(8.))
            .gap(px(8.))
            .items_center()
            .border_b_1()
            .border_color(border)
            .bg(bg)
            .text_size(px(13.))
            .child(div().flex_1().min_w_0().child(up(format!("{} {v}", t("Jest nowa wersja:", "New version available:")))))
            .child(btn("new", None, t("Pobierz", "Download")).h(px(28.)).px(px(10.)).on_click(move |_, _, cx| cx.open_url(&url)))
            .child(kit::tool("skip", IconName::Close, t("Ukryj", "Hide")).size(px(28.)).on_click(cx.listener(|s, _, _, cx| {
                s.m.skip_version();
                s.refresh(cx);
            })))
    }
    fn footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let th = cx.theme();
        let n = self.views.iter().filter(|v| v.status == Status::On).count();
        let (d, u) = self.views.iter().fold((0, 0), |a, v| (a.0 + v.down, a.1 + v.up));
        h_flex()
            .h(px(36.))
            .px(PAD)
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(th.border)
            .text_size(px(12.))
            .text_color(th.muted_foreground)
            .child(up(connected(n)))
            .child(kit::speed(d, u))
    }
    fn empty(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_3()
            .p_8()
            .child(Icon::new(IconName::HardDrive).size(px(40.)).text_color(muted))
            .child(div().text_size(px(17.)).font_weight(FontWeight::SEMIBOLD).child(t("Nie masz jeszcze żadnego dysku", "No drives yet")))
            .child(div().text_center().text_color(muted).child(t(
                "Dodaj serwer lub konto w chmurze, a pojawi się wśród plików jak zwykły dysk.",
                "Add a server or a cloud account and it will show up in your files like a regular drive.",
            )))
            .child(
                btn("first", Some(IconName::Plus), t("Dodaj dysk", "Add a drive"))
                    .primary()
                    .on_click(cx.listener(|s, _, w, cx| s.edit(None, w, cx))),
            )
    }
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let stop = |_: &MouseDownEvent, _: &mut Window, cx: &mut App| cx.stop_propagation();
        let list = matches!(self.page, Page::List);
        let tools = h_flex()
            .gap(px(4.))
            .pr(px(6.))
            .items_center()
            .on_mouse_down(MouseButton::Left, stop)
            .child(
                btn("add", Some(IconName::Plus), t("Dodaj", "Add"))
                    .h(px(28.))
                    .px(px(10.))
                    .primary()
                    .on_click(cx.listener(|s, _, w, cx| s.edit(None, w, cx))),
            )
            .child(
                kit::tool("prefs", IconName::Settings, t("Ustawienia", "Settings"))
                    .size(px(28.))
                    .on_click(cx.listener(|s, _, w, cx| s.prefs(w, cx))),
            );
        let bar = TitleBar::new()
            .h(px(44.))
            // Po lewej na Macu są kolorowe przyciski okna.
            .when(!cfg!(target_os = "macos"), |b| b.pl(PAD))
            .border_color(cx.theme().border).child(
            h_flex()
                .flex_1()
                .gap(px(8.))
                .items_center()
                .child(img("icon.png").size(px(18.)))
                .child(up("xDrives").font_weight(FontWeight::SEMIBOLD))
                .child(div().flex_1())
                .when(list, |d| d.child(tools)),
        );
        let body = match &self.page {
            Page::Form(f) => div().flex_1().min_h_0().child(f.clone()).into_any_element(),
            Page::Prefs(p) => div().flex_1().min_h_0().child(p.clone()).into_any_element(),
            Page::List => {
                let warn = self.m.load_error.clone();
                let new = self.new.as_deref().map(|v| self.new_bar(v, cx));
                let rows: Vec<_> = self.views.iter().map(|v| self.row(v, cx)).collect();
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .children(new)
                    .when_some(warn, |d, e| d.child(div().p_3().child(Alert::error("cfg", err(&e)))))
                    .map(|d| {
                        if rows.is_empty() {
                            d.child(self.empty(cx))
                        } else {
                            d.child(div().flex_1().min_h_0().child(v_flex().size_full().overflow_y_scrollbar().children(rows)))
                        }
                    })
                    .child(self.footer(cx))
                    .into_any_element()
            }
        };
        v_flex().size_full().bg(cx.theme().background).text_color(cx.theme().foreground).text_size(px(14.)).line_height(px(20.)).child(bar).child(body)
    }
}
