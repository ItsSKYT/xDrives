//! Zasobnik Windows.
use super::{act, Action, Hooks, Item, HOOKS};
use parking_lot::Mutex;
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const ICON: u32 = WM_APP + 1;
const SHOW: u32 = WM_APP + 2;
const QUIT: u32 = WM_APP + 3;
const NOTE: u32 = WM_APP + 4;
const TIP: u32 = WM_APP + 5;
const GONE: u32 = WM_APP + 6;

static HWND_: Mutex<usize> = Mutex::new(0);
static NOTES: Mutex<Vec<(String, String, bool)>> = Mutex::new(vec![]);
static TIP_: Mutex<String> = Mutex::new(String::new());

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn class() -> String {
    // Kopia z osobnym katalogiem danych (testy) nie miesza się ze zwykłą.
    match std::env::var("XDRIVES_DATA") {
        Ok(d) => format!("xDrivesTray|{}", d.replace('\\', "/")),
        Err(_) => "xDrivesTray".into(),
    }
}
fn other() -> HWND {
    unsafe { FindWindowW(wide(&class()).as_ptr(), std::ptr::null()) }
}
/// Prosi działającą kopię o zamknięcie.
pub fn quit_other() {
    let h = other();
    if !h.is_null() {
        unsafe { PostMessageW(h, QUIT, 0, 0) };
    }
}
/// Zwraca false, gdy program już działa (i pokazuje jego okno, jeśli `show`).
pub fn single(show: bool) -> bool {
    unsafe {
        let n = wide(&format!("Local\\{}", class()));
        // Uchwyt celowo zostaje otwarty do końca programu.
        let h = CreateMutexW(std::ptr::null(), 0, n.as_ptr());
        if h.is_null() || GetLastError() != ERROR_ALREADY_EXISTS {
            return true;
        }
        for _ in 0..20 {
            let w = other();
            if !w.is_null() {
                if show {
                    AllowSetForegroundWindow(ASFW_ANY);
                    PostMessageW(w, SHOW, 0, 0);
                }
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        false
    }
}
pub fn start(hooks: Hooks) {
    let _ = HOOKS.set(hooks);
    std::thread::Builder::new().name("tray".into()).spawn(|| unsafe { run() }).expect("wątek zasobnika");
}
/// Zasobnik macOS powstaje w głównym wątku; tutaj nie ma nic do zrobienia.
pub fn attach() {}
fn post(m: u32) {
    let h = *HWND_.lock();
    if h != 0 {
        unsafe { PostMessageW(h as HWND, m, 0, 0) };
    }
}
pub fn notify(title: &str, text: &str, error: bool) {
    NOTES.lock().push((title.into(), text.into(), error));
    post(NOTE);
}
pub fn tip(s: String) {
    let mut g = TIP_.lock();
    if *g != s {
        *g = s;
        drop(g);
        post(TIP);
    }
}
/// Usuwa ikonę przed zakończeniem.
pub fn remove() {
    let h = *HWND_.lock();
    if h != 0 {
        unsafe { SendMessageW(h as HWND, GONE, 0, 0) };
    }
}

fn copy(dst: &mut [u16], s: &str) {
    let w: Vec<u16> = s.encode_utf16().take(dst.len() - 1).collect();
    dst[..w.len()].copy_from_slice(&w);
    dst[w.len()] = 0;
}
unsafe fn data(h: HWND) -> NOTIFYICONDATAW {
    let mut d: NOTIFYICONDATAW = std::mem::zeroed();
    d.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    d.hWnd = h;
    d.uID = 1;
    d
}
unsafe fn icon() -> HICON {
    let (w, h) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
    LoadImageW(GetModuleHandleW(std::ptr::null()), 1 as *const u16, IMAGE_ICON, w, h, LR_SHARED) as HICON
}
unsafe fn add(h: HWND) {
    let mut d = data(h);
    d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    d.uCallbackMessage = ICON;
    d.hIcon = icon();
    let t = TIP_.lock().clone();
    copy(&mut d.szTip, if t.is_empty() { "xDrives" } else { &t });
    Shell_NotifyIconW(NIM_ADD, &d);
}
unsafe fn menu(h: HWND) {
    let Some(hooks) = HOOKS.get() else { return };
    let items = (hooks.menu)();
    let m = CreatePopupMenu();
    for (i, it) in items.iter().enumerate() {
        match it {
            Item::Line => AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null()),
            Item::Text(s, on, _) => {
                let s = wide(&s.replace('&', "&&"));
                AppendMenuW(m, MF_STRING | if *on { MF_CHECKED } else { 0 }, i + 1, s.as_ptr())
            }
        };
    }
    let mut p = POINT { x: 0, y: 0 };
    GetCursorPos(&mut p);
    // Bez tego menu nie zamknie się po kliknięciu obok.
    SetForegroundWindow(h);
    let n = TrackPopupMenu(m, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, p.x, p.y, 0, h, std::ptr::null());
    DestroyMenu(m);
    if let Some(Item::Text(_, _, a)) = (n > 0).then(|| items.get(n as usize - 1)).flatten() {
        (hooks.action)(a.clone());
    }
}
unsafe extern "system" fn proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    static CREATED: OnceLock<u32> = OnceLock::new();
    let created = *CREATED.get_or_init(|| RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()));
    match msg {
        ICON => match l as u32 {
            WM_LBUTTONUP | NIN_BALLOONUSERCLICK => act(Action::Show),
            WM_RBUTTONUP => menu(h),
            _ => {}
        },
        SHOW => act(Action::Show),
        QUIT => act(Action::Quit),
        NOTE => {
            // Jedno powiadomienie naraz; pokazujemy najnowsze.
            let n = std::mem::take(&mut *NOTES.lock());
            if let Some((t, s, e)) = n.into_iter().last() {
                let mut d = data(h);
                d.uFlags = NIF_INFO;
                d.dwInfoFlags = if e { NIIF_WARNING } else { NIIF_INFO } | NIIF_RESPECT_QUIET_TIME;
                copy(&mut d.szInfoTitle, &t);
                copy(&mut d.szInfo, &s);
                Shell_NotifyIconW(NIM_MODIFY, &d);
            }
        }
        TIP => {
            let mut d = data(h);
            d.uFlags = NIF_TIP;
            copy(&mut d.szTip, &TIP_.lock());
            Shell_NotifyIconW(NIM_MODIFY, &d);
        }
        GONE => {
            Shell_NotifyIconW(NIM_DELETE, &data(h));
        }
        WM_QUERYENDSESSION => return 1,
        WM_ENDSESSION if w != 0 => {
            if let Some(k) = HOOKS.get() {
                (k.end)();
            }
        }
        m if m == created => add(h),
        _ => return DefWindowProcW(h, msg, w, l),
    }
    0
}
unsafe fn run() {
    let inst = GetModuleHandleW(std::ptr::null());
    let cls = wide(&class());
    let mut wc: WNDCLASSW = std::mem::zeroed();
    wc.lpfnWndProc = Some(proc);
    wc.hInstance = inst;
    wc.lpszClassName = cls.as_ptr();
    RegisterClassW(&wc);
    // Zwykłe (niewidoczne) okno, bo okna tylko na komunikaty nie dowiadują się o zamykaniu systemu.
    let h = CreateWindowExW(
        0, cls.as_ptr(), wide("xDrives").as_ptr(), WS_OVERLAPPED, 0, 0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), inst,
        std::ptr::null(),
    );
    *HWND_.lock() = h as usize;
    add(h);
    if !NOTES.lock().is_empty() {
        post(NOTE);
    }
    let mut m: MSG = std::mem::zeroed();
    while GetMessageW(&mut m, std::ptr::null_mut(), 0, 0) > 0 {
        TranslateMessage(&m);
        DispatchMessageW(&m);
    }
}
