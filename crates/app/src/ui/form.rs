//! Dodawanie i edycja połączenia.
use super::list::Close;
use super::kit::{self, btn, label, line, up, PAD};
use crate::i18n::{err, t};
use futures::channel::oneshot;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_component::alert::Alert;
use gpui_component::button::ButtonVariants;
use gpui_component::input::{Input, InputState};
use gpui_component::scroll::ScrollableElement;
use gpui_component::select::{Select, SelectState};
use gpui_component::switch::Switch;
use gpui_component::{h_flex, v_flex, ActiveTheme, Disableable, IconName, IndexPath};
use std::collections::HashMap;
use std::sync::Arc;
use xdrives_core::config::{self, Connection, Protocol, Secrets};
use xdrives_core::manager::{Manager, Status};
use xdrives_core::{oauth, Error};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum F {
    Name,
    Host,
    Port,
    User,
    Pass,
    Path,
    Key,
    Phrase,
    Share,
    Domain,
    Bucket,
    Region,
    Endpoint,
    Access,
    Secret,
    ClientId,
    ClientSecret,
    Tenant,
    Cache,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum S {
    Auto,
    ReadOnly,
    Https,
    Insecure,
    PathStyle,
    Agent,
    Strict,
}
impl F {
    const ALL: [F; 19] = [
        F::Name, F::Host, F::Port, F::User, F::Pass, F::Path, F::Key, F::Phrase, F::Share, F::Domain, F::Bucket, F::Region,
        F::Endpoint, F::Access, F::Secret, F::ClientId, F::ClientSecret, F::Tenant, F::Cache,
    ];
    fn label(self, p: Protocol) -> &'static str {
        match self {
            F::Name => t("Nazwa", "Name"),
            F::Host => t("Serwer", "Server"),
            F::Port => "Port",
            F::User => t("Użytkownik", "User"),
            F::Pass => t("Hasło", "Password"),
            F::Path => t("Folder na serwerze", "Folder on the server"),
            F::Key => t("Plik klucza prywatnego", "Private key file"),
            F::Phrase => t("Hasło do klucza", "Key passphrase"),
            F::Share => t("Udział", "Share"),
            F::Domain => t("Domena", "Domain"),
            F::Bucket => t("Wiadro (bucket)", "Bucket"),
            F::Region => "Region",
            F::Endpoint => t("Adres usługi", "Endpoint"),
            F::Access => "Access key",
            F::Secret => "Secret key",
            F::ClientId if p == Protocol::Dropbox => "App key",
            F::ClientId => "Client ID",
            F::ClientSecret if p == Protocol::Dropbox => "App secret",
            F::ClientSecret => "Client secret",
            F::Tenant => "Tenant",
            F::Cache => t("Pamięć podręczna (MB)", "Cache (MB)"),
        }
    }
    fn secret(self) -> bool {
        matches!(self, F::Pass | F::Phrase | F::Secret | F::ClientSecret)
    }
    fn hint(self) -> &'static str {
        match self {
            F::Path => t("cały serwer", "whole server"),
            F::Cache => t("jak w ustawieniach", "as in settings"),
            F::Endpoint => "s3.amazonaws.com",
            F::Region => "us-east-1",
            F::Tenant => "common",
            _ => "",
        }
    }
}
/// Pola podstawowe i rozszerzone danego protokołu, wierszami.
fn fields(p: Protocol) -> (Vec<Vec<F>>, Vec<Vec<F>>, Vec<S>) {
    use Protocol::*;
    let one = |f| vec![f];
    match p {
        Sftp => (
            vec![vec![F::Host, F::Port], one(F::User), one(F::Pass)],
            vec![one(F::Path), one(F::Key), one(F::Phrase), one(F::Cache)],
            vec![S::ReadOnly, S::Agent, S::Strict],
        ),
        Webdav => (
            vec![vec![F::Host, F::Port], one(F::User), one(F::Pass)],
            vec![one(F::Path), one(F::Cache)],
            vec![S::ReadOnly, S::Https, S::Insecure],
        ),
        Ftp => (
            vec![vec![F::Host, F::Port], one(F::User), one(F::Pass)],
            vec![one(F::Path), one(F::Cache)],
            vec![S::ReadOnly],
        ),
        Ftps => (
            vec![vec![F::Host, F::Port], one(F::User), one(F::Pass)],
            vec![one(F::Path), one(F::Cache)],
            vec![S::ReadOnly, S::Insecure],
        ),
        Smb => (vec![one(F::Host), one(F::Share), one(F::User), one(F::Pass)], vec![one(F::Path), one(F::Domain)], vec![]),
        S3 => (
            vec![one(F::Bucket), one(F::Endpoint), one(F::Region), one(F::Access), one(F::Secret)],
            vec![one(F::Path), one(F::Cache)],
            vec![S::ReadOnly, S::PathStyle, S::Insecure],
        ),
        OneDrive => (
            vec![one(F::ClientId)],
            vec![one(F::ClientSecret), one(F::Tenant), one(F::Path), one(F::Cache)],
            vec![S::ReadOnly],
        ),
        GoogleDrive => (vec![one(F::ClientId), one(F::ClientSecret)], vec![one(F::Path), one(F::Cache)], vec![S::ReadOnly]),
        Dropbox => (vec![one(F::ClientId), one(F::ClientSecret)], vec![one(F::Path), one(F::Cache)], vec![S::ReadOnly]),
    }
}

enum Msg {
    None,
    Busy(&'static str),
    Good(&'static str),
    Bad(String),
    /// Serwer ma nieznany klucz.
    Key(String),
}
pub struct Form {
    m: Arc<Manager>,
    base: Connection,
    fresh: bool,
    inputs: HashMap<F, Entity<InputState>>,
    letters: Vec<SharedString>,
    letter: Entity<SelectState<Vec<SharedString>>>,
    secrets: Secrets,
    old: Secrets,
    advanced: bool,
    msg: Msg,
    focus: bool,
}
impl EventEmitter<Close> for Form {}

impl Form {
    pub fn new(m: Arc<Manager>, conn: Option<Connection>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let fresh = conn.is_none();
        let base = conn.unwrap_or_else(|| Connection::new(Protocol::Sftp));
        let (secrets, msg) = match config::secrets(base.id) {
            Ok(s) if !fresh => (s, Msg::None),
            Err(e) if !fresh => (Secrets::default(), Msg::Bad(err(&e.to_string()))),
            _ => (Secrets::default(), Msg::None),
        };
        let x = &base.extra;
        let s = |o: &Option<String>| o.clone().unwrap_or_default();
        let inputs = F::ALL
            .into_iter()
            .map(|f| {
                let v = match f {
                    F::Name => base.name.clone(),
                    F::Host => s(&base.host),
                    F::Port => base.port.map(|p| p.to_string()).unwrap_or_default(),
                    F::User => s(&base.username),
                    F::Path => base.remote_path.clone(),
                    F::Key => s(&x.private_key_path),
                    F::Share => s(&x.smb_share),
                    F::Domain => s(&x.smb_domain),
                    F::Bucket => s(&x.bucket),
                    F::Region => s(&x.region),
                    F::Endpoint => s(&x.endpoint),
                    F::Access => s(&x.access_key_id),
                    F::ClientId => s(&x.oauth_client_id),
                    F::ClientSecret => s(&x.oauth_client_secret),
                    F::Tenant => s(&x.oauth_tenant),
                    F::Cache => x.cache_size_mb.map(|c| c.to_string()).unwrap_or_default(),
                    F::Pass | F::Phrase | F::Secret => String::new(),
                };
                let kept = match f {
                    F::Pass => secrets.password.is_some(),
                    F::Phrase => secrets.passphrase.is_some(),
                    F::Secret => secrets.secret_key.is_some(),
                    _ => false,
                };
                let hint = if kept { t("bez zmian", "unchanged") } else { f.hint() };
                let i = cx.new(|cx| InputState::new(window, cx).masked(f.secret()).placeholder(hint).default_value(v));
                (f, i)
            })
            .collect();
        let mine = base.letter();
        #[cfg(not(windows))]
        let mut letters: Vec<SharedString> = vec![];
        #[cfg(windows)]
        let mut letters: Vec<SharedString> = m.letters(Some(base.id)).into_iter().rev().map(|c| format!("{c}:").into()).collect();
        if let Some(c) = mine.map(|c| SharedString::from(format!("{c}:"))).filter(|c| !letters.contains(c)) {
            letters.insert(0, c);
        }
        let at = match mine {
            Some(c) => letters.iter().position(|l| l.starts_with(c)),
            None => Some(0),
        };
        let letter = cx.new(|cx| SelectState::new(letters.clone(), at.map(IndexPath::new), window, cx));
        Self { m, base, fresh, inputs, letters, letter, old: secrets.clone(), secrets, advanced: false, msg, focus: true }
    }
    fn val(&self, f: F, cx: &App) -> String {
        let v = self.inputs[&f].read(cx).value().to_string();
        // Spacja na końcu hasła może być jego częścią.
        if f.secret() { v } else { v.trim().into() }
    }
    fn get(&self, s: S) -> bool {
        let (b, x) = (&self.base, &self.base.extra);
        match s {
            S::Auto => b.autostart,
            S::ReadOnly => b.readonly,
            S::Https => x.webdav_https,
            S::Insecure => x.insecure_tls,
            S::PathStyle => x.path_style,
            S::Agent => x.use_agent,
            S::Strict => x.known_hosts_strict,
        }
    }
    fn set(&mut self, s: S, v: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (b, x) = (&mut self.base.autostart, &mut self.base.extra);
        match s {
            S::Auto => *b = v,
            S::ReadOnly => self.base.readonly = v,
            S::Https => {
                x.webdav_https = v;
                // Port 443 oznacza HTTPS, a 80 zwykłe HTTP.
                let i = self.inputs[&F::Port].clone();
                let now = i.read(cx).value();
                if (now == "443" && !v) || (now == "80" && v) {
                    i.update(cx, |i, cx| i.set_value("", window, cx));
                }
            }
            S::Insecure => x.insecure_tls = v,
            S::PathStyle => x.path_style = v,
            S::Agent => x.use_agent = v,
            S::Strict => x.known_hosts_strict = v,
        }
        cx.notify();
    }
    fn protocol(&mut self, p: Protocol, window: &mut Window, cx: &mut Context<Self>) {
        let old = self.base.protocol;
        let i = self.inputs[&F::Port].clone();
        let now = i.read(cx).value().to_string();
        if now.is_empty() || Some(now) == old.port().map(|p| p.to_string()) {
            let n = p.port().filter(|_| p != Protocol::Webdav).map(|p| p.to_string()).unwrap_or_default();
            i.update(cx, |i, cx| i.set_value(n, window, cx));
        }
        if old != p && self.fresh {
            self.secrets = Secrets::default();
        }
        self.base.protocol = p;
        self.msg = Msg::None;
        cx.notify();
    }
    /// Zbiera pola; błąd mówi, czego brakuje.
    fn collect(&self, cx: &App) -> Result<(Connection, Secrets), String> {
        let mut c = self.base.clone();
        let p = c.protocol;
        let v = |f| self.val(f, cx);
        let o = |f| Some(v(f)).filter(|x| !x.is_empty());
        let (a, b, _) = fields(p);
        let shown = |f: F| a.iter().chain(&b).any(|r| r.contains(&f));
        let need = match p {
            Protocol::S3 => vec![F::Bucket, F::Access],
            Protocol::Smb => vec![F::Host, F::Share],
            _ if p.oauth() => vec![F::ClientId],
            _ => vec![F::Host],
        };
        for f in need {
            if v(f).is_empty() {
                return Err(format!("{} {}", t("Uzupełnij pole:", "Fill in:"), f.label(p)));
            }
        }
        c.name = v(F::Name);
        c.host = if shown(F::Host) { o(F::Host) } else { None };
        c.port = match o(F::Port).filter(|_| shown(F::Port)) {
            None => None,
            Some(x) => Some(x.parse().ok().filter(|x| *x > 0).ok_or_else(|| t("Port to liczba od 1 do 65535.", "The port must be 1–65535."))?),
        };
        c.username = if shown(F::User) { o(F::User) } else { None };
        c.remote_path = v(F::Path).replace('\\', "/");
        // Poza Windows liter nie ma, ale przeniesiona konfiguracja nie powinna ich gubić.
        #[cfg(windows)]
        {
        c.mount_point = self.letter.read(cx).selected_value().map(|l| l.to_string()).unwrap_or_default();
        }
        let x = &mut c.extra;
        x.private_key_path = o(F::Key);
        x.smb_share = o(F::Share);
        x.smb_domain = o(F::Domain);
        x.bucket = o(F::Bucket);
        x.region = o(F::Region);
        x.endpoint = o(F::Endpoint);
        x.access_key_id = o(F::Access);
        x.oauth_client_id = o(F::ClientId);
        x.oauth_client_secret = o(F::ClientSecret);
        x.oauth_tenant = o(F::Tenant);
        x.cache_size_mb = match o(F::Cache) {
            None => None,
            Some(n) => Some(n.parse().map_err(|_| t("Pamięć podręczna to liczba megabajtów.", "The cache must be a number of megabytes."))?),
        };
        let mut s = self.secrets.clone();
        for (f, slot) in [(F::Pass, &mut s.password), (F::Phrase, &mut s.passphrase), (F::Secret, &mut s.secret_key)] {
            if let Some(x) = o(f) {
                *slot = Some(x);
            }
        }
        if p.oauth() && s.refresh_token.is_none() {
            return Err(t("Najpierw zaloguj się w przeglądarce.", "Sign in with the browser first.").into());
        }
        Ok((c, s))
    }
    fn save(&mut self, cx: &mut Context<Self>) {
        let r = self.collect(cx).and_then(|(c, s)| {
            let id = c.id;
            let s = (self.fresh || s != self.old).then_some(s);
            self.m.save(c, s).map(|_| id).map_err(|e| err(&e.to_string()))
        });
        match r {
            Ok(id) => {
                let failed = self.m.views().iter().any(|v| v.conn.id == id && matches!(v.status, Status::Failed(_)));
                if self.fresh || failed {
                    self.m.toggle(id, true);
                }
                cx.emit(Close::Saved(id));
            }
            Err(e) => {
                self.msg = Msg::Bad(e);
                cx.notify();
            }
        }
    }
    fn test(&mut self, cx: &mut Context<Self>) {
        let (c, s) = match self.collect(cx) {
            Ok(x) => x,
            Err(e) => {
                self.msg = Msg::Bad(e);
                return cx.notify();
            }
        };
        self.msg = Msg::Busy(t("Sprawdzam połączenie…", "Testing the connection…"));
        let (tx, rx) = oneshot::channel();
        let m = self.m.clone();
        self.m.handle().spawn(async move { tx.send(m.test(c, s).await) });
        cx.spawn(async move |this, cx| {
            let r = rx.await;
            let _ = this.update(cx, |f, cx| {
                f.msg = match r {
                    Ok(Ok(())) => Msg::Good(t("Połączenie działa.", "The connection works.")),
                    Ok(Err(Error::HostKey(e))) => Msg::Key(err(&e)),
                    Ok(Err(e)) => Msg::Bad(err(&e.to_string())),
                    Err(_) => Msg::None,
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn login(&mut self, cx: &mut Context<Self>) {
        let mut c = self.base.clone();
        let o = |f| Some(self.val(f, cx)).filter(|x| !x.is_empty());
        c.extra.oauth_client_id = o(F::ClientId);
        c.extra.oauth_client_secret = o(F::ClientSecret);
        c.extra.oauth_tenant = o(F::Tenant);
        self.msg = Msg::Busy(t("Dokończ logowanie w przeglądarce…", "Finish signing in with the browser…"));
        let (tx, rx) = oneshot::channel();
        let (utx, urx) = oneshot::channel::<String>();
        self.m.handle().spawn(async move {
            let r = oauth::login(&c, move |u| drop(utx.send(u.into()))).await;
            tx.send(r)
        });
        cx.spawn(async move |_, cx| {
            if let Ok(u) = urx.await {
                cx.update(|cx| cx.open_url(&u));
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let r = rx.await;
            let _ = this.update(cx, |f, cx| {
                f.msg = match r {
                    Ok(Ok(s)) => {
                        f.secrets = s;
                        Msg::Good(t("Zalogowano. Teraz zapisz.", "Signed in. Now save."))
                    }
                    Ok(Err(e)) => Msg::Bad(err(&e.to_string())),
                    Err(_) => Msg::None,
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let r = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
        let i = self.inputs[&F::Key].clone();
        cx.spawn_in(window, async move |_, cx| {
            if let Ok(Ok(Some(p))) = r.await {
                if let Some(p) = p.first() {
                    let p = p.display().to_string();
                    let _ = i.update_in(cx, |i, window, cx| i.set_value(p, window, cx));
                }
            }
        })
        .detach();
    }

    fn field(&self, f: F, cx: &mut Context<Self>) -> Div {
        let mut i = Input::new(&self.inputs[&f]);
        if f.secret() {
            i = i.mask_toggle();
        }
        let d = v_flex().gap(px(4.)).child(label(f.label(self.base.protocol), cx));
        match f {
            F::Port => d.w(px(92.)).flex_shrink_0().child(i),
            F::Key => d.flex_1().min_w_0().child(
                h_flex().gap_2().child(div().flex_1().min_w_0().child(i)).child(
                    btn("browse", None, t("Wybierz…", "Browse…")).on_click(cx.listener(|s, _, w, cx| s.browse(w, cx))),
                ),
            ),
            _ => d.flex_1().child(i),
        }
    }
    fn rows(&self, rows: Vec<Vec<F>>, cx: &mut Context<Self>) -> Vec<Div> {
        rows.into_iter()
            .map(|r| {
                let v: Vec<_> = r.into_iter().map(|f| self.field(f, cx)).collect();
                h_flex().gap_3().items_start().children(v)
            })
            .collect()
    }
    fn switch(&self, first: bool, s: S, cx: &mut Context<Self>) -> Div {
        let (id, text, sub) = match s {
            S::Auto => ("auto", t("Podłączaj przy starcie programu", "Connect when the app starts"), ""),
            S::ReadOnly => ("ro", t("Tylko do odczytu", "Read-only"), ""),
            S::Https => ("https", t("Szyfrowanie (HTTPS)", "Encryption (HTTPS)"), ""),
            S::Insecure => (
                "ins",
                t("Akceptuj niezaufany certyfikat", "Accept an untrusted certificate"),
                t(
                    "Ktoś w sieci może podszyć się pod serwer i przejąć hasło. Włącz tylko dla własnego serwera.",
                    "Someone on the network could impersonate the server and steal the password. Only for your own server.",
                ),
            ),
            S::PathStyle => ("ps", t("Adres w stylu ścieżki (MinIO)", "Path-style address (MinIO)"), ""),
            S::Agent => ("ag", t("Używaj agenta SSH", "Use the SSH agent"), ""),
            S::Strict => (
                "st",
                t("Pytaj o klucz nowego serwera", "Ask about a new server's key"),
                t("Bez tego klucz z pierwszego połączenia jest zapamiętywany sam.", "Otherwise the first key is remembered automatically."),
            ),
        };
        let sw = Switch::new(id)
            .checked(self.get(s))
            .accessibility_label(text)
            .on_click(cx.listener(move |f, v: &bool, w, cx| f.set(s, *v, w, cx)));
        let left = if sub.is_empty() { up(text) } else { v_flex().gap(px(2.)).child(text).child(label(sub, cx)) };
        line(first, left, sw, cx)
    }
    fn cloud(&self, cx: &mut Context<Self>) -> Div {
        let p = self.base.protocol;
        let muted = cx.theme().muted_foreground;
        let (help, url) = match p {
            Protocol::GoogleDrive => (
                t(
                    "W Google Cloud włącz Google Drive API i utwórz klienta OAuth typu „Aplikacja komputerowa”.",
                    "In Google Cloud, enable the Google Drive API and create an OAuth client of type “Desktop app”.",
                ),
                "https://console.cloud.google.com/apis/credentials",
            ),
            Protocol::OneDrive => (
                t(
                    "W portalu Azure zarejestruj aplikację (platforma „mobilna i klasyczna”) z adresem przekierowania:",
                    "In the Azure portal, register an app (“Mobile and desktop” platform) with this redirect URI:",
                ),
                "https://portal.azure.com/#view/Microsoft_AAD_RegisteredApps/ApplicationsListBlade",
            ),
            _ => (
                t(
                    "W panelu Dropbox utwórz aplikację z uprawnieniami do plików i dodaj adres przekierowania:",
                    "In the Dropbox console, create an app with file permissions and add this redirect URI:",
                ),
                "https://www.dropbox.com/developers/apps",
            ),
        };
        let busy = matches!(self.msg, Msg::Busy(_));
        let signed = self.secrets.refresh_token.is_some();
        v_flex()
            .gap_2()
            .child(div().text_size(px(13.)).line_height(px(18.)).text_color(muted).child(help))
            .when_some(oauth::redirect_hint(p), |d, r| {
                let r2 = r.clone();
                d.child(
                    h_flex().gap_2().child(div().flex_1().text_size(px(13.)).child(r)).child(
                        kit::tool("copy", IconName::Copy, t("Kopiuj", "Copy"))
                            .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(r2.clone()))),
                    ),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        btn(
                            "login",
                            None,
                            if signed { t("Zaloguj ponownie", "Sign in again") } else { t("Zaloguj w przeglądarce", "Sign in with the browser") },
                        )
                            .when(!signed, |b| b.primary())
                            .disabled(busy)
                            .on_click(cx.listener(|f, _, _, cx| f.login(cx))),
                    )
                    .child(btn("panel", Some(IconName::ExternalLink), t("Otwórz panel", "Open console")).on_click(
                        move |_, _, cx| cx.open_url(url),
                    )),
            )
    }
}

impl Render for Form {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.focus) {
            self.inputs[&F::Name].read(cx).focus_handle(cx).focus(window, cx);
        }
        let p = self.base.protocol;
        let (main, more, switches) = fields(p);
        let busy = matches!(self.msg, Msg::Busy(_));
        let th = cx.theme();
        let border = th.border;
        let back = kit::tool("back", IconName::ArrowLeft, t("Wróć", "Back")).on_click(cx.listener(|_, _, _, cx| cx.emit(Close::Cancel)));
        let name = if self.fresh { t("Nowy dysk", "New drive") } else { t("Edycja dysku", "Edit drive") };
        let mut body = v_flex().px(PAD).pb(PAD).gap(px(12.));
        if self.fresh {
            let kinds = Protocol::ALL
                .into_iter()
                // Jądro Linuksa nie pozwala zwykłemu użytkownikowi montować udziałów SMB.
                .filter(|x| !cfg!(target_os = "linux") || *x != Protocol::Smb)
                .map(|x| {
                    let f = cx.listener(move |f, _: &ClickEvent, w, cx| f.protocol(x, w, cx));
                    (x.label().into(), x == p, Box::new(f) as kit::ClickHandler)
                })
                .collect();
            body = body.child(v_flex().gap(px(4.)).child(label(t("Rodzaj", "Type"), cx)).child(kit::segments("kind", 3, kinds, cx)));
        }
        body = body.child(
            h_flex().gap_3().items_start().child(self.field(F::Name, cx)).when(cfg!(windows), |d| d.child(
                v_flex()
                    .w(px(92.))
                    .flex_shrink_0()
                    .gap(px(4.))
                    .child(label(t("Litera", "Letter"), cx))
                    .child(Select::new(&self.letter).disabled(self.letters.is_empty()).placeholder("auto")),
            )),
        );
        body = body.children(self.rows(main, cx));
        if p.oauth() {
            body = body.child(self.cloud(cx));
        }
        let auto = self.switch(true, S::Auto, cx);
        body = body.child(kit::card(cx).child(auto));
        let adv = self.advanced;
        let icon = if adv { IconName::ChevronDown } else { IconName::ChevronRight };
        body = body.child(
            h_flex().child(btn("adv", Some(icon), t("Więcej opcji", "More options")).ghost().ml(px(-8.)).px(px(8.)).on_click(cx.listener(
                |f, _, _, cx| {
                    f.advanced = !f.advanced;
                    cx.notify();
                },
            ))),
        );
        if adv {
            body = body.children(self.rows(more, cx));
            let all: Vec<_> = switches.into_iter().enumerate().map(|(i, s)| self.switch(i == 0, s, cx)).collect();
            if !all.is_empty() {
                body = body.child(kit::card(cx).children(all));
            }
        }
        let note = match &self.msg {
            Msg::None => None,
            Msg::Busy(s) => Some(label(*s, cx).into_any_element()),
            Msg::Good(s) => Some(Alert::success("msg", *s).into_any_element()),
            Msg::Bad(s) => Some(Alert::error("msg", s.clone()).into_any_element()),
            Msg::Key(s) => Some(
                v_flex()
                    .gap_2()
                    .child(Alert::warning("msg", s.clone()))
                    .child(h_flex().child(btn("trust", None, t("Zaufaj temu kluczowi", "Trust this key")).warning().on_click(
                        cx.listener(|f, _, _, cx| {
                            if let Ok((c, _)) = f.collect(cx) {
                                f.m.trust_host(&c);
                                f.test(cx);
                            }
                        }),
                    )))
                    .into_any_element(),
            ),
        };
        let save = if self.fresh { t("Zapisz i podłącz", "Save and connect") } else { t("Zapisz", "Save") };
        v_flex()
            .size_full()
            .child(kit::head(back, name))
            .child(div().flex_1().min_h_0().child(v_flex().size_full().overflow_y_scrollbar().child(body)))
            .child(
                v_flex()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(border)
                    .p(PAD)
                    .gap(px(12.))
                    .children(note)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                btn("test", None, t("Sprawdź połączenie", "Test connection"))
                                    .disabled(busy)
                                    .on_click(cx.listener(|f, _, _, cx| f.test(cx))),
                            )
                            .child(div().flex_1())
                            .child(btn("save", None, save).primary().on_click(cx.listener(|f, _, _, cx| f.save(cx)))),
                    ),
            )
    }
}
