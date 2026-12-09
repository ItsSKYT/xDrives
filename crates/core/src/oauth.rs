//! Logowanie OAuth 2.0 (PKCE) i odświeżanie tokenów dla dysków w chmurze.
use crate::config::{Connection, Protocol, Secrets};
use crate::{net, time, Error, Result};
use base64::Engine;
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const DROPBOX_PORT: u16 = 53682;
/// Adres przekierowania do wpisania w panelu usługi.
pub fn redirect_hint(p: Protocol) -> Option<String> {
    match p {
        Protocol::Dropbox => Some(format!("http://localhost:{DROPBOX_PORT}/callback")),
        Protocol::OneDrive => Some("http://localhost/callback".into()),
        _ => None,
    }
}
struct Provider {
    id: String,
    secret: Option<String>,
    auth: String,
    token: String,
    scope: &'static str,
    extra: &'static [(&'static str, &'static str)],
}
fn provider(c: &Connection) -> Result<Provider> {
    let some = |x: &Option<String>| x.clone().map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
    let id = some(&c.extra.oauth_client_id).ok_or_else(|| Error::Auth("podaj identyfikator klienta (client ID)".into()))?;
    let secret = some(&c.extra.oauth_client_secret);
    Ok(match c.protocol {
        Protocol::GoogleDrive => Provider {
            id,
            secret,
            auth: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token: "https://oauth2.googleapis.com/token".into(),
            scope: "https://www.googleapis.com/auth/drive",
            extra: &[("access_type", "offline"), ("prompt", "consent")],
        },
        Protocol::OneDrive => {
            let t = some(&c.extra.oauth_tenant).unwrap_or_else(|| "common".into());
            let b = format!("https://login.microsoftonline.com/{}/oauth2/v2.0", net::enc(&t));
            Provider {
                id,
                secret,
                auth: format!("{b}/authorize"),
                token: format!("{b}/token"),
                scope: "offline_access Files.ReadWrite.All User.Read",
                extra: &[],
            }
        }
        Protocol::Dropbox => Provider {
            id,
            secret,
            auth: "https://www.dropbox.com/oauth2/authorize".into(),
            token: "https://api.dropboxapi.com/oauth2/token".into(),
            scope: "files.metadata.write files.metadata.read files.content.write files.content.read account_info.read",
            extra: &[("token_access_type", "offline")],
        },
        _ => return Err(Error::Unsupported),
    })
}
fn b64(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}
fn random() -> String {
    let mut b = [0; 32];
    rand::thread_rng().fill_bytes(&mut b);
    b64(&b)
}

/// Pełne logowanie w przeglądarce. `open` otwiera podany adres.
pub async fn login(c: &Connection, open: impl FnOnce(&str)) -> Result<Secrets> {
    let p = provider(c)?;
    // Dropbox wymaga adresu co do znaku, Microsoft pomija port tylko dla nazwy localhost.
    let (host, port) = match c.protocol {
        Protocol::Dropbox => ("localhost", DROPBOX_PORT),
        Protocol::OneDrive => ("localhost", 0),
        _ => ("127.0.0.1", 0),
    };
    let l = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| Error::Other(format!("port {port}: {e}")))?;
    let redirect = format!("http://{host}:{}/callback", l.local_addr()?.port());
    let (verifier, state) = (random(), random());
    let challenge = b64(&Sha256::digest(&verifier));
    let mut q = vec![
        ("response_type", "code"),
        ("client_id", &p.id),
        ("redirect_uri", &redirect),
        ("scope", p.scope),
        ("state", &state),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
    ];
    q.extend(p.extra);
    open(&format!("{}?{}", p.auth, net::query(&q)));
    let code = tokio::time::timeout(Duration::from_secs(300), callback(&l, &state))
        .await
        .map_err(|_| Error::Auth("upłynął czas logowania".into()))??;
    let form = vec![
        ("grant_type", "authorization_code"),
        ("code", &code[..]),
        ("redirect_uri", &redirect),
        ("code_verifier", &verifier),
    ];
    let s = token(&p, form).await?;
    if s.refresh_token.is_none() {
        return Err(Error::Auth("usługa nie wydała tokenu odświeżania; zaloguj się jeszcze raz".into()));
    }
    Ok(s)
}
async fn callback(l: &tokio::net::TcpListener, state: &str) -> Result<String> {
    loop {
        let (mut s, _) = l.accept().await?;
        let mut b = vec![0; 16 << 10];
        let mut n = 0;
        while n < b.len() {
            let r = tokio::time::timeout(Duration::from_secs(5), s.read(&mut b[n..])).await;
            match r {
                Ok(Ok(k)) if k > 0 => n += k,
                _ => break,
            }
            if b[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let head = String::from_utf8_lossy(&b[..n]).into_owned();
        let target = head.split(' ').nth(1).unwrap_or_default();
        let Some(q) = target.strip_prefix("/callback?") else {
            let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
            continue;
        };
        let get = |k: &str| {
            q.split('&').find_map(|x| x.split_once('=').filter(|x| x.0 == k).map(|x| net::dec(&x.1.replace('+', " "))))
        };
        // Cudze żądanie do naszego portu nie może przerwać logowania.
        if get("state").as_deref() != Some(state) {
            let _ = s.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
            continue;
        }
        let r = match (get("code"), get("error")) {
            (Some(c), None) => Ok(c),
            (_, e) => Err(Error::Auth(get("error_description").or(e).unwrap_or_else(|| "odmowa".into()))),
        };
        let msg = if r.is_ok() {
            "Gotowe. Możesz zamknąć tę kartę i wrócić do xDrives.<br>Done. You can close this tab."
        } else {
            "Logowanie nie powiodło się. Wróć do xDrives.<br>Sign-in failed."
        };
        let html = format!("<!doctype html><meta charset=utf-8><title>xDrives</title><body style=\"font:16px system-ui;display:grid;place-items:center;height:90vh;text-align:center\"><p>{msg}");
        let _ = s
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
                    html.len()
                )
                .as_bytes(),
            )
            .await;
        let _ = s.shutdown().await;
        return r;
    }
}
async fn token(p: &Provider, mut form: Vec<(&str, &str)>) -> Result<Secrets> {
    form.push(("client_id", &p.id));
    if let Some(s) = &p.secret {
        form.push(("client_secret", s));
    }
    let r = net::http(false)?
        .post(&p.token)
        .header("content-type", "application/x-www-form-urlencoded")
        .timeout(Duration::from_secs(30))
        .body(net::query(&form))
        .send()
        .await?;
    let code = r.status();
    let j: serde_json::Value = serde_json::from_slice(&r.bytes().await?).unwrap_or_default();
    if code.is_server_error() || code.as_u16() == 429 {
        return Err(Error::Net(format!("logowanie: HTTP {code}")));
    }
    let Some(a) = j["access_token"].as_str() else {
        let m = j["error_description"].as_str().or(j["error"].as_str()).unwrap_or("odmowa");
        return Err(Error::Auth(m.lines().next().unwrap_or_default().into()));
    };
    let exp = crate::backend::now() + j["expires_in"].as_u64().unwrap_or(3600) * 10_000_000;
    Ok(Secrets {
        access_token: Some(a.into()),
        refresh_token: j["refresh_token"].as_str().map(String::from),
        token_expires_at: Some(time::rfc3339(exp)),
        ..Default::default()
    })
}

/// Pilnuje ważności tokenu dostępu.
pub struct Tokens {
    conn: Connection,
    cur: tokio::sync::Mutex<Secrets>,
    save: Arc<dyn Fn(&Secrets) + Send + Sync>,
}
impl Tokens {
    pub fn new(conn: Connection, s: Secrets, save: Arc<dyn Fn(&Secrets) + Send + Sync>) -> Self {
        Self { conn, cur: s.into(), save }
    }
    /// `bad`: token, który serwer właśnie odrzucił.
    pub async fn get(&self, bad: Option<&str>) -> Result<String> {
        let mut g = self.cur.lock().await;
        let soon = crate::backend::now() + 90 * 10_000_000;
        let fresh = g.token_expires_at.as_deref().and_then(time::parse_rfc3339).is_some_and(|t| t > soon);
        if let Some(t) = g.access_token.as_deref().filter(|t| fresh && Some(*t) != bad) {
            return Ok(t.into());
        }
        let Some(r) = g.refresh_token.clone() else {
            return Err(Error::Auth("zaloguj się ponownie".into()));
        };
        let p = provider(&self.conn)?;
        let n = token(&p, vec![("grant_type", "refresh_token"), ("refresh_token", &r)]).await?;
        g.access_token = n.access_token;
        g.token_expires_at = n.token_expires_at;
        if n.refresh_token.is_some() {
            g.refresh_token = n.refresh_token;
        }
        (self.save)(&g);
        Ok(g.access_token.clone().unwrap_or_default())
    }
}

/// Klient HTTP z tokenem: odświeża go i cierpliwie ponawia, gdy serwer każe zwolnić.
pub struct Api {
    pub http: reqwest::Client,
    tokens: Tokens,
}
impl Api {
    pub fn new(tokens: Tokens) -> Result<Self> {
        Ok(Self { http: net::http(false)?, tokens })
    }
    /// Zwraca odpowiedź z dowolnym kodem poza 401/429/5xx.
    pub async fn send(&self, make: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder) -> Result<reqwest::Response> {
        let mut bad: Option<String> = None;
        for n in 0..5u32 {
            let t = self.tokens.get(bad.as_deref()).await?;
            let r = make(&self.http).bearer_auth(&t).send().await?;
            let c = r.status().as_u16();
            let body_limit = c == 403 && {
                // Google zgłasza limit zapytań kodem 403.
                r.headers().get("content-type").is_some_and(|v| v.as_bytes().starts_with(b"application/json"))
            };
            match c {
                401 if bad.is_none() => bad = Some(t),
                401 => return Err(Error::Auth("zaloguj się ponownie".into())),
                429 | 500 | 502 | 503 | 504 => {
                    let after = r.headers().get("retry-after").and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
                    let b = r.text().await.unwrap_or_default();
                    if n == 4 {
                        return Err(Error::Net(format!("serwer prosi o przerwę (HTTP {c}) {}", b.chars().take(100).collect::<String>())));
                    }
                    let ms = after.map_or(500 << n, |s| s.min(60) * 1000) + rand::random::<u64>() % 400;
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                }
                _ if body_limit => {
                    let b = r.text().await.unwrap_or_default();
                    if n == 4 || !b.to_lowercase().contains("ratelimit") {
                        return Err(if b.contains("storageQuotaExceeded") { Error::NoSpace } else { net::http_error(403, &message(&b)) });
                    }
                    tokio::time::sleep(Duration::from_millis((700 << n) + rand::random::<u64>() % 500)).await;
                }
                _ => return Ok(r),
            }
        }
        Err(Error::Net("serwer prosi o przerwę".into()))
    }
    /// Jak `send`, ale błędne kody zamienia na błąd, a treść czyta jako JSON.
    pub async fn json(&self, make: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder) -> Result<serde_json::Value> {
        let r = self.send(make).await?;
        let c = r.status();
        let b = r.bytes().await?;
        if !c.is_success() {
            return Err(net::http_error(c.as_u16(), &message(&String::from_utf8_lossy(&b))));
        }
        if b.is_empty() {
            return Ok(serde_json::Value::Null);
        }
        Ok(serde_json::from_slice(&b)?)
    }
    /// Pobranie zakresu pliku.
    pub async fn range(&self, url: &str, off: u64, len: u64) -> Result<bytes::Bytes> {
        let r = self.send(|h| h.get(url).header("range", net::range(off, len))).await?;
        let c = r.status().as_u16();
        if c == 416 || (200..300).contains(&c) {
            return net::ranged(r, off, len).await;
        }
        let b = r.text().await.unwrap_or_default();
        Err(net::http_error(c, &message(&b)))
    }
}
/// Czytelny komunikat z odpowiedzi błędu.
pub fn message(b: &str) -> String {
    let j: serde_json::Value = serde_json::from_str(b).unwrap_or_default();
    j["error"]["message"]
        .as_str()
        .or(j["error_summary"].as_str())
        .or(j["error_description"].as_str())
        .unwrap_or(b)
        .into()
}

/// Ile bajtów rozpoczętej wysyłki dotarło.
async fn arrived(http: &reqwest::Client, url: &str, size: u64, google: bool) -> Result<Option<u64>> {
    if google {
        let r = http.put(url).header("content-length", 0).header("content-range", format!("bytes */{size}")).send().await?;
        let got = r.headers().get("range").and_then(|v| v.to_str().ok()?.rsplit('-').next()?.parse::<u64>().ok());
        return Ok((r.status().as_u16() == 308).then(|| got.map_or(0, |x| x + 1)));
    }
    let r = http.get(url).send().await?;
    if !r.status().is_success() {
        return Ok(None);
    }
    let v: serde_json::Value = serde_json::from_slice(&r.bytes().await?)?;
    Ok(v["nextExpectedRanges"][0].as_str().and_then(|s| s.split('-').next()?.parse().ok()))
}
/// Wysyłka w częściach z wznawianiem. `chunk` musi być wielokrotnością wymaganą przez usługę.
/// Adres sesji sam jest uprawnieniem, więc token nie jest dołączany.
pub async fn resumable(
    http: &reqwest::Client, url: &str, src: &crate::backend::Source, chunk: u64, google: bool,
) -> Result<serde_json::Value> {
    let mut off = 0;
    let mut fails = 0;
    loop {
        let end = (off + chunk).min(src.size);
        let mut rq = http.put(url).header("content-length", end - off);
        if src.size > 0 {
            rq = rq.header("content-range", format!("bytes {off}-{}/{}", end - 1, src.size)).body(net::body(src, off, end));
        }
        let why = match rq.send().await {
            Ok(r) => {
                let c = r.status().as_u16();
                match c {
                    200 | 201 => return Ok(serde_json::from_slice(&r.bytes().await?)?),
                    // 308 (Google) i 202 (Microsoft): część przyjęta.
                    202 | 308 => {
                        fails = 0;
                        let got = r.headers().get("range").and_then(|v| v.to_str().ok()?.rsplit('-').next()?.parse::<u64>().ok());
                        off = if c == 308 { got.map_or(0, |g| g + 1) } else { end };
                        continue;
                    }
                    400..=499 if c != 408 && c != 429 && c != 416 => {
                        return Err(net::http_error(c, &message(&r.text().await.unwrap_or_default())));
                    }
                    _ => format!("HTTP {c}"),
                }
            }
            Err(e) => Error::from(e).to_string(),
        };
        fails += 1;
        if fails > 6 {
            return Err(Error::Net(why));
        }
        tokio::time::sleep(Duration::from_secs(1 << fails.min(5))).await;
        // Zapytaj, ile dotarło; gdy się nie da, powtórz tę samą część.
        match arrived(http, url, src.size, google).await {
            Ok(Some(o)) => off = o.min(src.size),
            Ok(None) => {}
            Err(e) if e.transient() => {}
            Err(e) => return Err(e),
        }
    }
}
