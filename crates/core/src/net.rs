//! Wspólna obsługa TLS i HTTP.
use crate::backend::Source;
use crate::{Error, Result};
use bytes::Bytes;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use std::sync::Arc;
use std::time::Duration;

pub const AGENT: &str = concat!("xDrives/", env!("CARGO_PKG_VERSION"));

/// Akceptuje każdy certyfikat; tylko gdy użytkownik sam to włączył dla danego dysku.
#[derive(Debug)]
struct AnyCert(Arc<rustls::crypto::CryptoProvider>);
impl ServerCertVerifier for AnyCert {
    fn verify_server_cert(
        &self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(
        &self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// TLS z certyfikatami zaufanymi przez system (albo dowolnymi, gdy `insecure`).
pub fn tls(insecure: bool) -> Result<ClientConfig> {
    tls_with(insecure, rustls::DEFAULT_VERSIONS)
}
/// Dla FTPS: serwery wymagają, by kanał danych wznawiał sesję, a bilety TLS 1.3 są jednorazowe.
pub fn tls12(insecure: bool) -> Result<ClientConfig> {
    tls_with(insecure, &[&rustls::version::TLS12])
}
#[allow(deprecated)]
fn tls_with(insecure: bool, v: &[&'static rustls::SupportedProtocolVersion]) -> Result<ClientConfig> {
    let versions = v;
    let p = Arc::new(rustls::crypto::ring::default_provider());
    let _ = rustls::crypto::ring::default_provider().install_default();
    let e = |e: rustls::Error| Error::Other(e.to_string());
    let b = ClientConfig::builder_with_provider(p.clone()).with_protocol_versions(versions).map_err(e)?.dangerous();
    let v: Arc<dyn ServerCertVerifier> = if insecure {
        Arc::new(AnyCert(p))
    } else {
        Arc::new(rustls_platform_verifier::Verifier::new(p).map_err(e)?)
    };
    Ok(b.with_custom_certificate_verifier(v).with_no_client_auth())
}
pub fn http(insecure: bool) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls(insecure)?)
        .user_agent(AGENT)
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .pool_max_idle_per_host(16)
        .tcp_nodelay(true)
        .build()
        .map_err(Error::from)
}

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        // Sam komunikat reqwest jest ogólny; przyczyna jest głębiej. Adres pomijamy (może mieć dane).
        let e = e.without_url();
        let mut m = e.to_string();
        let mut s: Option<&dyn std::error::Error> = std::error::Error::source(&e);
        while let Some(x) = s {
            m = x.to_string();
            s = x.source();
        }
        if m.contains("certificate") || m.contains("UnknownIssuer") || m.contains("NotValidForName") {
            return Error::Auth(format!("certyfikat serwera nie jest zaufany ({m})"));
        }
        if e.is_builder() {
            return Error::Other(m);
        }
        Error::Net(m)
    }
}

/// Błąd odpowiedzi HTTP.
pub fn http_error(code: u16, body: &str) -> Error {
    let b = body.trim();
    let b: String = b.chars().take(200).collect();
    let m = format!("HTTP {code} {b}");
    match code {
        401 => Error::Auth(m),
        403 => Error::Denied(m),
        404 | 410 => Error::NotFound(m),
        405 | 501 => Error::Unsupported,
        409 => Error::Exists(m),
        413 | 507 => Error::NoSpace,
        408 | 423 | 425 | 429 | 500 | 502..=504 => Error::Net(m),
        _ => Error::Other(m),
    }
}
/// Zamienia odpowiedź z kodem błędu na `Error`.
pub async fn check(r: reqwest::Response) -> Result<reqwest::Response> {
    let s = r.status();
    if s.is_success() {
        return Ok(r);
    }
    Err(http_error(s.as_u16(), &r.text().await.unwrap_or_default()))
}
/// Strumień fragmentu [a, b) pliku lokalnego.
pub fn body(src: &Source, a: u64, b: u64) -> reqwest::Body {
    const CHUNK: u64 = 256 << 10;
    let src = src.clone();
    reqwest::Body::wrap_stream(futures::stream::try_unfold(a, move |o| {
        let src = src.clone();
        async move {
            if o >= b {
                return Ok::<_, std::io::Error>(None);
            }
            let d = src.read_at(o, (b - o).min(CHUNK) as usize).map_err(|e| std::io::Error::other(e.to_string()))?;
            if d.is_empty() {
                return Err(std::io::Error::other("plik skrócono w trakcie wysyłki"));
            }
            (src.progress)(d.len() as u64);
            let n = o + d.len() as u64;
            Ok(Some((d, n)))
        }
    }))
}
/// Treść zakresu [off, off+len) z odpowiedzi na GET z nagłówkiem Range.
pub async fn ranged(mut r: reqwest::Response, off: u64, len: u64) -> Result<Bytes> {
    match r.status().as_u16() {
        416 => return Ok(Bytes::new()),
        206 => {}
        // Serwer zignorował zakres i wysyła całość.
        200 => {
            let (mut skip, mut out) = (off, Vec::with_capacity(len.min(8 << 20) as usize));
            while let Some(c) = r.chunk().await? {
                let k = skip.min(c.len() as u64);
                skip -= k;
                out.extend_from_slice(&c[k as usize..]);
                if out.len() as u64 >= len {
                    break;
                }
            }
            out.truncate(len as usize);
            return Ok(out.into());
        }
        _ => {
            check(r).await?;
            return Err(Error::Other("nieoczekiwana odpowiedź serwera".into()));
        }
    }
    let mut out = Vec::with_capacity(len.min(64 << 20) as usize);
    while let Some(c) = r.chunk().await? {
        out.extend_from_slice(&c);
    }
    out.truncate(len as usize);
    Ok(out.into())
}
pub fn range(off: u64, len: u64) -> String {
    format!("bytes={off}-{}", off + len - 1)
}

const SEG: &percent_encoding::AsciiSet =
    &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');
/// Koduje fragment adresu URL.
pub fn enc(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, SEG).to_string()
}
/// Koduje ścieżkę, zostawiając ukośniki.
pub fn enc_path(s: &str) -> String {
    s.split('/').map(enc).collect::<Vec<_>>().join("/")
}
pub fn dec(s: &str) -> String {
    percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned()
}
/// a=b&c=d
pub fn query(q: &[(&str, &str)]) -> String {
    q.iter().map(|(k, v)| format!("{}={}", enc(k), enc(v))).collect::<Vec<_>>().join("&")
}
