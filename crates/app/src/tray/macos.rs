//! Ikona na pasku menu macOS. Menu jest budowane na nowo przy każdym otwarciu.
use super::{act, Action, Hooks, Item, HOOKS};
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, sel, AllocAnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSImage, NSMenu, NSMenuDelegate, NSMenuItem, NSStatusBar, NSStatusItem};
use objc2_foundation::{NSData, NSSize, NSString};
use std::cell::RefCell;

thread_local! {
    /// Wszystko, co dotyczy ikony, żyje w głównym wątku.
    static TRAY: RefCell<Option<(Retained<NSStatusItem>, Retained<Target>)>> = const { RefCell::new(None) };
    static ACTIONS: RefCell<Vec<Action>> = const { RefCell::new(vec![]) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "XDrivesTray"]
    struct Target;

    unsafe impl NSObjectProtocol for Target {}

    unsafe impl NSMenuDelegate for Target {
        #[unsafe(method(menuNeedsUpdate:))]
        fn update(&self, menu: &NSMenu) {
            fill(self, menu);
        }
    }
    impl Target {
        #[unsafe(method(pick:))]
        fn pick(&self, item: &NSMenuItem) {
            let a = ACTIONS.with(|v| v.borrow().get(item.tag() as usize).cloned());
            if let Some(a) = a {
                act(a);
            }
        }
    }
);

fn fill(target: &Target, menu: &NSMenu) {
    let mtm = target.mtm();
    menu.removeAllItems();
    let items = HOOKS.get().map(|h| (h.menu)()).unwrap_or_default();
    let mut actions = vec![];
    for i in items {
        match i {
            Item::Line => menu.addItem(&NSMenuItem::separatorItem(mtm)),
            Item::Text(s, on, a) => {
                let toggle = matches!(a, Action::Toggle(..));
                unsafe {
                    let m = NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        &NSString::from_str(&s),
                        Some(sel!(pick:)),
                        &NSString::from_str(""),
                    );
                    m.setTarget(Some(target));
                    m.setTag(actions.len() as isize);
                    m.setState(isize::from(toggle && on));
                    menu.addItem(&m);
                }
                actions.push(a);
            }
        }
    }
    ACTIONS.with(|v| *v.borrow_mut() = actions);
}

pub fn start(hooks: Hooks) {
    let _ = HOOKS.set(hooks);
    super::listen();
}
/// Tworzy ikonę. Trzeba wywołać w głównym wątku, gdy aplikacja już działa.
pub fn attach() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    unsafe {
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(-2.0);
        if let Some(b) = item.button(mtm) {
            let data = NSData::with_bytes(include_bytes!("../../assets/menubar.png"));
            if let Some(i) = NSImage::initWithData(NSImage::alloc(), &data) {
                i.setSize(NSSize::new(18.0, 18.0));
                // Szablon: system sam dobiera kolor do jasnego i ciemnego paska.
                i.setTemplate(true);
                b.setImage(Some(&i));
            }
        }
        let target: Retained<Target> = msg_send![Target::alloc(mtm), init];
        let menu = NSMenu::new(mtm);
        menu.setDelegate(Some(ProtocolObject::from_ref(&*target)));
        item.setMenu(Some(&menu));
        TRAY.with(|t| *t.borrow_mut() = Some((item, target)));
    }
}
pub fn notify(title: &str, text: &str, _error: bool) {
    // Treść idzie jako argument, więc nie da się nią wstrzyknąć polecenia.
    let script = "on run a\ndisplay notification (item 2 of a) with title (item 1 of a)\nend run";
    let (t, s) = (title.to_string(), text.to_string());
    std::thread::spawn(move || {
        let r = std::process::Command::new("/usr/bin/osascript").args(["-e", script, "--", &t, &s]).output();
        if let Err(e) = r {
            tracing::warn!("powiadomienie: {e}");
        }
    });
}
/// Stan widać w menu, podpowiedzi macOS nie potrzebuje.
pub fn tip(_: String) {}
/// System sam usuwa ikonę razem z programem.
pub fn remove() {}
