//! Wspólne klocki okna: jedna siatka odstępów i jedna wysokość przycisków.
use super::bytes;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::{h_flex, v_flex, ActiveTheme, Icon, IconName};

/// Margines okna; wszystko w oknie trzyma się tej linii.
pub const PAD: Pixels = px(16.);

/// Segoe UI siedzi w wierszu odrobinę za nisko (inne systemy mają inne czcionki).
pub const LIFT: Pixels = if cfg!(windows) { px(2.) } else { px(0.) };
/// Wyrównuje napis do ikon i przełączników.
pub fn up(text: impl IntoElement) -> Div {
    div().pb(LIFT).line_height(px(18.)).child(text)
}
fn inner(icon: Option<IconName>, text: Option<SharedString>) -> Div {
    h_flex()
        .gap(px(6.))
        .items_center()
        .children(icon.map(|i| Icon::new(i).size(px(15.)).flex_shrink_0()))
        .children(text.map(up))
}
/// Przycisk z napisem.
pub fn btn(id: impl Into<ElementId>, icon: Option<IconName>, text: &'static str) -> Button {
    Button::new(id).h(px(32.)).px(px(12.)).accessibility_label(text).child(inner(icon, Some(text.into())))
}
/// Kwadratowy przycisk z samą ikoną.
pub fn tool(id: impl Into<ElementId>, icon: IconName, tip: &'static str) -> Button {
    Button::new(id).ghost().size(px(32.)).p_0().tooltip(tip).accessibility_label(tip).child(Icon::new(icon).size(px(16.)))
}
/// Przełącznik kilku możliwości: równe pola w jednej ramce.
pub fn segments(id: &'static str, cols: u16, opts: Vec<(SharedString, bool, ClickHandler)>, cx: &App) -> Div {
    let th = cx.theme();
    let (bg, card, fg, muted, border) =
        (th.muted, th.popover, th.foreground, th.muted_foreground, th.border);
    let on_bg = if th.mode.is_dark() { th.secondary_active } else { card };
    div().grid().grid_cols(cols).gap(px(2.)).p(px(3.)).rounded(px(9.)).bg(bg).children(opts.into_iter().enumerate().map(
        move |(i, (text, on, click))| {
            div()
                .id((id, i))
                .h(px(28.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(7.))
                .cursor_pointer()
                .border_1()
                .border_color(if on { border } else { transparent_black() })
                .bg(if on { on_bg } else { transparent_black() })
                .text_color(if on { fg } else { muted })
                .when(on, |d| d.font_weight(FontWeight::MEDIUM))
                .when(!on, |d| d.hover(move |d| d.text_color(fg)))
                .child(up(text).text_size(px(13.)))
                .on_click(move |e, w, cx| click(e, w, cx))
        },
    ))
}
pub type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Ramka grupująca wiersze.
pub fn card(cx: &App) -> Div {
    let th = cx.theme();
    v_flex().rounded(px(10.)).border_1().border_color(th.border).bg(th.popover)
}
/// Wiersz „napis … przełącznik” wewnątrz ramki.
pub fn line(first: bool, left: impl IntoElement, right: impl IntoElement, cx: &App) -> Div {
    h_flex()
        .min_h(px(44.))
        .px(px(12.))
        .py(px(8.))
        .gap(px(12.))
        .items_center()
        .justify_between()
        .when(!first, |d| d.border_t_1().border_color(cx.theme().border))
        .child(div().flex_1().min_w_0().child(left))
        .child(div().flex_shrink_0().child(right))
}
/// Mała plakietka, np. rodzaj połączenia.
pub fn badge(text: impl Into<SharedString>, cx: &App) -> Div {
    let th = cx.theme();
    h_flex()
        .flex_shrink_0()
        .h(px(18.))
        .px(px(6.))
        .items_center()
        .rounded(px(5.))
        .bg(th.muted)
        .text_color(th.muted_foreground)
        .text_size(px(11.))
        .child(div().pb(LIFT / 2.).line_height(px(14.)).child(text.into()))
}
/// Prędkości ze strzałkami.
pub fn speed(down: u64, up_: u64) -> Div {
    let one = |i: IconName, n: u64| {
        h_flex().gap(px(3.)).items_center().child(Icon::new(i).size(px(13.)).flex_shrink_0()).child(up(format!("{}/s", bytes(n))))
    };
    h_flex().gap(px(12.)).items_center().child(one(IconName::ArrowDown, down)).child(one(IconName::ArrowUp, up_))
}
/// Pasek postępu.
pub fn bar(frac: f32, back: Hsla, front: Hsla) -> Div {
    let w = relative(frac.clamp(0., 1.));
    div().h(px(4.)).rounded_full().bg(back).child(div().h_full().rounded_full().w(w).bg(front))
}
/// Nagłówek podstrony ze strzałką; strzałka i treść pod spodem zaczynają się w tej samej linii.
pub fn head(back: Button, text: &'static str) -> Div {
    h_flex()
        .flex_shrink_0()
        .h(px(48.))
        .px(PAD)
        .gap(px(8.))
        .items_center()
        .child(div().ml(px(-8.)).child(back))
        .child(div().pb(LIFT).text_size(px(17.)).line_height(px(22.)).font_weight(FontWeight::SEMIBOLD).child(text))
}
/// Podpis pola lub grupy.
pub fn label(text: impl Into<SharedString>, cx: &App) -> Div {
    div().text_size(px(12.5)).line_height(px(18.)).text_color(cx.theme().muted_foreground).child(text.into())
}
