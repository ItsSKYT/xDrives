use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::time::timeout;

use crate::error::{AppError, Result};

pub struct LoopbackServer {
    pub redirect_uri: String,
    pub addr: SocketAddr,
    rx: oneshot::Receiver<HashMap<String, String>>,
}

impl LoopbackServer {
    pub async fn bind() -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let redirect_uri = format!("http://127.0.0.1:{}/callback", addr.port());
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            if let Err(err) = accept_once(listener, tx).await {
                tracing::warn!("oauth loopback failed: {err}");
            }
        });
        Ok(Self {
            redirect_uri,
            addr,
            rx,
        })
    }

    pub async fn wait(self, wait: Duration) -> Result<HashMap<String, String>> {
        match timeout(wait, self.rx).await {
            Ok(Ok(map)) => Ok(map),
            Ok(Err(_)) => Err(AppError::Oauth("loopback closed".into())),
            Err(_) => Err(AppError::Timeout),
        }
    }
}

async fn accept_once(
    listener: TcpListener,
    tx: oneshot::Sender<HashMap<String, String>>,
) -> Result<()> {
    let (mut socket, _) = listener.accept().await?;
    let mut buf = vec![0u8; 8192];
    let n = socket.read(&mut buf).await?;
    let req = String::from_utf8_lossy(&buf[..n]);
    let params = parse_query(&req);
    let body = if params.get("error").is_some() {
        html_page("Authorization failed", "You can close this window.")
    } else {
        html_page(
            "xDrives connected",
            "Authorization complete. You can close this window and return to the app.",
        )
    };
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = socket.write_all(resp.as_bytes()).await;
    let _ = socket.shutdown().await;
    let _ = tx.send(params);
    Ok(())
}

fn parse_query(req: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let first = req.lines().next().unwrap_or("");
    let path = first.split_whitespace().nth(1).unwrap_or("");
    if let Some(idx) = path.find('?') {
        for pair in path[idx + 1..].split('&') {
            if pair.is_empty() {
                continue;
            }
            let mut it = pair.splitn(2, '=');
            let k = it.next().unwrap_or("");
            let v = it.next().unwrap_or("");
            map.insert(
                urlencoding::decode(k).unwrap_or_default().into_owned(),
                urlencoding::decode(v).unwrap_or_default().into_owned(),
            );
        }
    }
    map
}

fn html_page(title: &str, body: &str) -> String {
    format!(
        r#"<!doctype html>
<html><head><meta charset="utf-8"><title>{title}</title>
<style>
body{{margin:0;font-family:IBM Plex Sans,Segoe UI,sans-serif;background:#090d16;color:#e5e7eb;display:flex;min-height:100vh;align-items:center;justify-content:center}}
.card{{background:#111827;border:1px solid #1f2937;border-radius:16px;padding:32px 40px;max-width:420px;text-align:center}}
h1{{font-size:20px;margin:0 0 8px}} p{{color:#9ca3af;margin:0}}
</style></head>
<body><div class="card"><h1>{title}</h1><p>{body}</p></div></body></html>"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_oauth_query() {
        let req = "GET /callback?code=abc%2Fde&state=zz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        let map = parse_query(req);
        assert_eq!(map.get("code").map(String::as_str), Some("abc/de"));
        assert_eq!(map.get("state").map(String::as_str), Some("zz"));
    }
}
