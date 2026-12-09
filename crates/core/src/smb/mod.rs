//! Serwer SMB 3.1.1 wbudowany w program. Słucha wyłącznie na adresie pętli zwrotnej,
//! a klientem jest mechanizm dysków sieciowych wbudowany w Windows.
mod auth;
mod conn;
mod create;
mod info;
mod share;
pub mod status;

pub use share::Share;

use parking_lot::RwLock;
use rand::Rng;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;

pub struct Server {
    pub addr: SocketAddr,
    pub user: String,
    pub pass: String,
    pub(crate) guid: [u8; 16],
    pub(crate) start: u64,
    /// SID właściciela plików (bieżący użytkownik Windows).
    pub(crate) owner: Vec<u8>,
    pub(crate) shares: RwLock<HashMap<String, Arc<Share>>>,
}

impl Server {
    /// Uruchamia serwer z losowym hasłem, ważnym tylko do zamknięcia programu.
    pub async fn start() -> std::io::Result<Arc<Self>> {
        // Klient SMB w Windows łączy się z pętlą zwrotną tylko pod 127.0.0.1.
        let l = TcpListener::bind(("127.0.0.1", 0)).await?;
        let pass: String = {
            let mut r = rand::thread_rng();
            (0..40).map(|_| r.sample(rand::distributions::Alphanumeric) as char).collect()
        };
        let s = Arc::new(Self {
            addr: l.local_addr()?,
            user: "xdrives".into(),
            pass,
            guid: rand::random(),
            start: crate::backend::now(),
            owner: current_sid(),
            shares: RwLock::default(),
        });
        let srv = s.clone();
        tokio::spawn(async move {
            loop {
                match l.accept().await {
                    Ok((sock, peer)) if peer.ip().is_loopback() => {
                        let _ = sock.set_nodelay(true);
                        tokio::spawn(conn::serve(srv.clone(), sock));
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::error!("accept: {e}");
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    }
                }
            }
        });
        Ok(s)
    }
    pub fn add(&self, s: Arc<Share>) {
        self.shares.write().insert(s.name.to_uppercase(), s);
    }
    pub fn remove(&self, name: &str) {
        self.shares.write().remove(&name.to_uppercase());
    }
    pub(crate) fn share(&self, name: &str) -> Option<Arc<Share>> {
        self.shares.read().get(&name.to_uppercase()).cloned()
    }
}

#[cfg(windows)]
fn current_sid() -> Vec<u8> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::*;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut t = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut t) == 0 {
            return vec![];
        }
        let (mut b, mut n) = ([0u64; 32], 0u32);
        let ok = GetTokenInformation(t, TokenUser, b.as_mut_ptr().cast(), 256, &mut n);
        CloseHandle(t);
        if ok == 0 {
            return vec![];
        }
        let sid = (*b.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        std::slice::from_raw_parts(sid.cast::<u8>(), GetLengthSid(sid) as usize).to_vec()
    }
}
#[cfg(not(windows))]
fn current_sid() -> Vec<u8> {
    // „Wszyscy”: poza Windows właściciel z tego opisu nie ma znaczenia.
    vec![1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0]
}
