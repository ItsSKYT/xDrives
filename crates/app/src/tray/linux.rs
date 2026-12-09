//! Zasobnik Linuksa (StatusNotifierItem). Gdy środowisko go nie ma, program działa dalej bez ikony.
use super::{act, Action, Hooks, Item, HOOKS};
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{CheckmarkItem, StandardItem};
use ksni::MenuItem;
use std::sync::Mutex;

static HANDLE: Mutex<Option<Handle<Icon>>> = Mutex::new(None);
static TIP: Mutex<String> = Mutex::new(String::new());
static SHOWN: Mutex<String> = Mutex::new(String::new());

struct Icon;
impl ksni::Tray for Icon {
    fn id(&self) -> String {
        "xdrives".into()
    }
    fn title(&self) -> String {
        "xDrives".into()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![ksni::Icon { width: 48, height: 48, data: include_bytes!("../../assets/tray.argb").to_vec() }]
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: TIP.lock().unwrap_or_else(|e| e.into_inner()).clone(), ..Default::default() }
    }
    fn activate(&mut self, _: i32, _: i32) {
        act(Action::Show);
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let items = HOOKS.get().map(|h| (h.menu)()).unwrap_or_default();
        items
            .into_iter()
            .map(|i| match i {
                Item::Line => MenuItem::Separator,
                Item::Text(s, on, a) => {
                    // W menu podkreślenie oznacza skrót klawiszowy.
                    let label = s.replace('_', "__");
                    let toggle = matches!(a, Action::Toggle(..));
                    let f = Box::new(move |_: &mut Self| act(a.clone()));
                    if toggle {
                        CheckmarkItem { label, checked: on, activate: f, ..Default::default() }.into()
                    } else {
                        StandardItem { label, activate: f, ..Default::default() }.into()
                    }
                }
            })
            .collect()
    }
}

pub fn start(hooks: Hooks) {
    let _ = HOOKS.set(hooks);
    super::listen();
    std::thread::spawn(|| match Icon.assume_sni_available(true).spawn() {
        Ok(h) => *HANDLE.lock().unwrap_or_else(|e| e.into_inner()) = Some(h),
        Err(e) => tracing::warn!("zasobnik niedostępny: {e}"),
    });
}
/// Zasobnik macOS powstaje w głównym wątku; tutaj nie ma nic do zrobienia.
pub fn attach() {}

pub fn notify(title: &str, text: &str, error: bool) {
    let (t, s) = (title.to_string(), text.to_string());
    std::thread::spawn(move || {
        let icon = if error { "dialog-warning" } else { "xdrives" };
        // Treść powiadomienia bywa czytana jako HTML.
        let s = s.replace('&', "&amp;").replace('<', "&lt;");
        if let Err(e) = notify_rust::Notification::new().appname("xDrives").summary(&t).body(&s).icon(icon).show() {
            tracing::warn!("powiadomienie: {e}");
        }
    });
}
/// Wywoływane co chwilę: odświeża podpowiedź i menu, jeśli coś się zmieniło.
pub fn tip(s: String) {
    let menu: Vec<String> = HOOKS
        .get()
        .map(|h| (h.menu)())
        .unwrap_or_default()
        .iter()
        .map(|i| if let Item::Text(s, on, _) = i { format!("{s}{on}") } else { String::new() })
        .collect();
    let sig = format!("{s}|{}", menu.join("|"));
    let g = HANDLE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(h) = &*g else { return };
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    if *shown != sig {
        *shown = sig;
        *TIP.lock().unwrap_or_else(|e| e.into_inner()) = s;
        h.update(|_| {});
    }
}
/// Usuwa ikonę przed zakończeniem.
pub fn remove() {
    if let Some(h) = HANDLE.lock().unwrap_or_else(|e| e.into_inner()).take() {
        h.shutdown();
    }
}
