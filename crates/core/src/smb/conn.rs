//! Jedno połączenie SMB: ramki, sesje, podpisy i rozdzielanie poleceń.
use super::auth::{self, Ntlm, Signer};
use super::share::{Notify, Open, Share};
use super::{status as st, Server};
use bytes::Bytes;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering::*};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

pub const MAX_IO: u32 = 8 << 20;
const MAX_FRAME: usize = MAX_IO as usize + (64 << 10);

// ---- bezpieczny odczyt pól ----

pub fn u16at(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2).map_or(0, |x| u16::from_le_bytes([x[0], x[1]]))
}
pub fn u32at(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map_or(0, |x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
}
pub fn u64at(b: &[u8], o: usize) -> u64 {
    u32at(b, o) as u64 | (u32at(b, o + 4) as u64) << 32
}
pub fn slice(b: &[u8], o: usize, n: usize) -> Option<&[u8]> {
    b.get(o..o.checked_add(n)?)
}

/// Składanie odpowiedzi little-endian.
#[derive(Default)]
pub struct W(pub Vec<u8>);
impl W {
    pub fn u8(mut self, v: u8) -> Self {
        self.0.push(v);
        self
    }
    pub fn u16(mut self, v: u16) -> Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    pub fn u32(mut self, v: u32) -> Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    pub fn u64(mut self, v: u64) -> Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    pub fn raw(mut self, v: &[u8]) -> Self {
        self.0.extend(v);
        self
    }
    pub fn zero(mut self, n: usize) -> Self {
        self.0.resize(self.0.len() + n, 0);
        self
    }
}
/// Ciało odpowiedzi typu „offset + długość + dane” (QUERY_*, CHANGE_NOTIFY).
pub fn body_buf(d: &[u8]) -> Vec<u8> {
    let w = W::default().u16(9).u16(72).u32(d.len() as u32).raw(d).0;
    if d.is_empty() {
        W(w).zero(1).0
    } else {
        w
    }
}
fn body_err(d: &[u8]) -> Vec<u8> {
    let w = W::default().u16(9).u16(0).u32(d.len() as u32);
    if d.is_empty() { w.zero(1).0 } else { w.raw(d).0 }
}

#[derive(Clone, Copy, Debug)]
pub struct Hdr {
    pub cmd: u16,
    pub charge: u16,
    pub credits: u16,
    pub flags: u32,
    pub mid: u64,
    pub async_id: u64,
    pub tree: u32,
    pub sess: u64,
}
impl Hdr {
    fn parse(m: &[u8]) -> Self {
        let flags = u32at(m, 16);
        Self {
            cmd: u16at(m, 12),
            charge: u16at(m, 6),
            credits: u16at(m, 14),
            flags,
            mid: u64at(m, 24),
            async_id: if flags & 2 != 0 { u64at(m, 32) } else { 0 },
            tree: if flags & 2 != 0 { 0 } else { u32at(m, 36) },
            sess: u64at(m, 40),
        }
    }
    fn signed(&self) -> bool {
        self.flags & 8 != 0
    }
    fn related(&self) -> bool {
        self.flags & 4 != 0
    }
}

pub struct Session {
    pre: Mutex<[u8; 64]>,
    challenge: [u8; 8],
    signer: Mutex<Option<Arc<Signer>>>,
    trees: Mutex<HashMap<u32, Option<Arc<Share>>>>,
}

pub struct Conn {
    pub(super) srv: Arc<Server>,
    tx: mpsc::UnboundedSender<Vec<u8>>,
    pre: Mutex<[u8; 64]>,
    /// 0 = przed negocjacją, 1 = CMAC, 2 = GMAC
    algo: AtomicU8,
    sessions: Mutex<HashMap<u64, Arc<Session>>>,
    opens: Mutex<HashMap<u64, Arc<Open>>>,
    next: AtomicU64,
}

/// Stan przenoszony między poleceniami złożonymi.
#[derive(Default)]
pub struct Chain {
    sess: u64,
    tree: u32,
    pub fid: u64,
    failed: u32,
}

pub enum Out {
    Reply(u32, Vec<u8>),
    Nothing,
}
pub type Res = Result<Vec<u8>, u32>;

pub async fn serve(srv: Arc<Server>, sock: TcpStream) {
    let (mut rd, mut wr) = sock.into_split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let writer = tokio::spawn(async move {
        while let Some(b) = rx.recv().await {
            if wr.write_all(&b).await.is_err() {
                break;
            }
        }
    });
    let c = Arc::new(Conn {
        srv,
        tx,
        pre: Mutex::new([0; 64]),
        algo: AtomicU8::new(0),
        sessions: Mutex::default(),
        opens: Mutex::default(),
        next: AtomicU64::new(1),
    });
    let mut rd = tokio::io::BufReader::with_capacity(256 << 10, &mut rd);
    loop {
        let Ok(n) = rd.read_u32().await else { break };
        let n = n as usize & 0xFF_FFFF;
        if !(36..=MAX_FRAME).contains(&n) {
            break;
        }
        let mut b = vec![0; n];
        if rd.read_exact(&mut b).await.is_err() {
            break;
        }
        if b.starts_with(b"\xFFSMB\x72") {
            // Windows zaczyna powitaniem w starym formacie i pyta, czy umiemy SMB 2+.
            if !c.greet(&b) {
                break;
            }
            continue;
        }
        if n < 64 || !b.starts_with(b"\xFESMB") {
            break;
        }
        let b = Bytes::from(b);
        match u16at(&b, 12) {
            // Negocjacja i logowanie muszą iść po kolei (liczony jest skrót rozmowy).
            0 => {
                if !c.negotiate(&b) {
                    break;
                }
            }
            1 => c.session_setup(&b),
            12 => c.cancel(&Hdr::parse(&b)),
            _ => {
                let c = c.clone();
                tokio::spawn(async move { c.process(b).await });
            }
        }
    }
    // Połączenie zniknęło: zamknij wszystko, co było otwarte.
    let all: Vec<_> = c.opens.lock().drain().map(|x| x.1).collect();
    for o in all {
        c.close_open(&o).await;
    }
    writer.abort();
}

impl Conn {
    // ---- wysyłanie ----

    fn message(h: &Hdr, status: u32, body: Vec<u8>, async_id: Option<u64>) -> Vec<u8> {
        let mut flags = 1 | (h.flags & 4);
        if async_id.is_some() {
            flags |= 2;
        }
        let credits = h.credits.clamp(1, 1024).max(h.charge);
        let w = W(Vec::with_capacity(64 + body.len()))
            .raw(b"\xFESMB")
            .u16(64)
            .u16(h.charge)
            .u32(status)
            .u16(h.cmd)
            .u16(credits)
            .u32(flags)
            .u32(0)
            .u64(h.mid);
        match async_id {
            Some(a) => w.u64(a),
            None => w.u32(0xFEFF).u32(h.tree),
        }
        .u64(h.sess)
        .zero(16)
        .raw(&body)
        .0
    }
    fn sign(&self, h: &Hdr, m: &mut [u8]) {
        let signer = self.sessions.lock().get(&h.sess).and_then(|s| s.signer.lock().clone());
        if let Some(s) = signer {
            m[16] |= 8;
            let sig = s.sign(m, true);
            m[48..64].copy_from_slice(&sig);
        }
    }
    fn frame(&self, m: &[Vec<u8>]) {
        let n: usize = m.iter().map(Vec::len).sum();
        let mut f = Vec::with_capacity(n + 4);
        f.extend((n as u32).to_be_bytes());
        for x in m {
            f.extend(x);
        }
        let _ = self.tx.send(f);
    }
    fn reply(&self, h: &Hdr, status: u32, body: Vec<u8>, sign: bool) -> Vec<u8> {
        let mut m = Self::message(h, status, body, None);
        if sign {
            self.sign(h, &mut m);
        }
        self.frame(std::slice::from_ref(&m));
        m
    }
    /// Zapowiedź „odpowiem później”. Podtrzymuje cierpliwość klienta.
    fn interim(&self, h: &Hdr) -> u64 {
        let id = self.next.fetch_add(1, SeqCst);
        self.frame(&[Self::message(h, st::PENDING, body_err(&[]), Some(id))]);
        id
    }
    pub fn finish_async(&self, h: &Hdr, status: u32, body: Vec<u8>) {
        let body = if is_err(status) || status == st::NOTIFY_CLEANUP { body_err(&[]) } else { body };
        let mut h2 = *h;
        h2.credits = 0;
        h2.charge = h.charge;
        let mut m = Self::message(&h2, status, body, Some(h.async_id));
        // Kredyt oddaliśmy już w zapowiedzi.
        m[14..16].copy_from_slice(&0u16.to_le_bytes());
        if h.signed() {
            self.sign(h, &mut m);
        }
        self.frame(&[m]);
    }
    pub fn lease_break(&self, key: &[u8; 16], cur: u32, new: u32, epoch: u16, ack: bool) {
        let h = Hdr { cmd: 18, charge: 0, credits: 0, flags: 0, mid: u64::MAX, async_id: 0, tree: 0, sess: 0 };
        let b = W::default().u16(44).u16(epoch).u32(ack as u32).raw(key).u32(cur).u32(new).zero(12).0;
        let mut m = Self::message(&h, st::OK, b, None);
        m[14..16].copy_from_slice(&0u16.to_le_bytes());
        m[32..40].fill(0);
        self.frame(&[m]);
    }

    // ---- początek rozmowy ----

    /// Odpowiedź „umiem SMB 2, negocjujmy dalej” (dialekt 0x02FF). Nie wchodzi do skrótu rozmowy.
    fn greet(&self, m: &[u8]) -> bool {
        if self.algo.load(SeqCst) != 0 || !m.windows(9).any(|w| w == b"SMB 2.???") {
            return false;
        }
        let h = Hdr { cmd: 0, charge: 0, credits: 1, flags: 0, mid: 0, async_id: 0, tree: 0, sess: 0 };
        let blob = auth::spnego_hint();
        let b = self.hello(0x02FF, 0, 0, &blob).raw(&blob).0;
        self.reply(&h, st::OK, b, false);
        true
    }
    /// Stała część odpowiedzi NEGOTIATE (64 bajty).
    fn hello(&self, dialect: u16, contexts: u16, ctx_off: usize, blob: &[u8]) -> W {
        W::default()
            .u16(65)
            .u16(1)
            .u16(dialect)
            .u16(contexts)
            .raw(&self.srv.guid)
            .u32(0x2 | 0x4)
            .u32(1 << 20)
            .u32(MAX_IO)
            .u32(MAX_IO)
            .u64(crate::backend::now())
            .u64(self.srv.start)
            .u16(128)
            .u16(blob.len() as u16)
            .u32(ctx_off as u32)
    }

    fn negotiate(&self, m: &[u8]) -> bool {
        let h = Hdr::parse(m);
        let n = u16at(m, 66) as usize;
        let has311 = (0..n).any(|i| u16at(m, 64 + 36 + 2 * i) == 0x0311);
        if !has311 || self.algo.load(SeqCst) != 0 {
            self.reply(&h, st::NOT_SUPPORTED, body_err(&[]), false);
            return false;
        }
        // Konteksty negocjacji: szukamy oferty podpisów AES-GMAC.
        let (mut o, cnt) = (u32at(m, 64 + 28) as usize, u16at(m, 64 + 32));
        let (mut gmac, mut offered) = (false, false);
        for _ in 0..cnt {
            let (t, len) = (u16at(m, o), u16at(m, o + 2) as usize);
            if t == 8 {
                offered = true;
                let k = u16at(m, o + 8) as usize;
                gmac = (0..k).any(|i| u16at(m, o + 10 + 2 * i) == 2);
            }
            o = (o + 8 + len).next_multiple_of(8);
        }
        self.algo.store(if gmac { 2 } else { 1 }, SeqCst);
        let blob = auth::spnego_hint();
        let mut salt = [0u8; 32];
        rand::Rng::fill(&mut rand::thread_rng(), &mut salt);
        let ctx_off = (128 + blob.len()).next_multiple_of(8);
        let mut w = self.hello(0x0311, if offered { 2 } else { 1 }, ctx_off, &blob).raw(&blob);
        w = w.zero(ctx_off - 128 - blob.len());
        w = w.u16(1).u16(38).u32(0).u16(1).u16(32).u16(1).raw(&salt);
        if offered {
            w = w.zero(2).u16(8).u16(4).u32(0).u16(1).u16(if gmac { 2 } else { 1 });
        }
        let r = self.reply(&h, st::OK, w.0, false);
        let mut p = self.pre.lock();
        *p = auth::sha512(&[&*p, m]);
        *p = auth::sha512(&[&*p, &r]);
        true
    }
    fn session_setup(&self, m: &[u8]) {
        let mut h = Hdr::parse(m);
        let blob = slice(m, u16at(m, 64 + 12) as usize, u16at(m, 64 + 14) as usize).unwrap_or(&[]);
        let body = |b: &[u8]| W::default().u16(9).u16(0).u16(72).u16(b.len() as u16).raw(b).0;
        match auth::find_ntlm(blob) {
            Some(Ntlm::Negotiate) => {
                // Identyfikatory sesji są losowe, żeby nie dało się ich zgadnąć.
                h.sess = rand::random::<u64>() | 1;
                let s = Arc::new(Session {
                    pre: Mutex::new(auth::sha512(&[&*self.pre.lock(), m])),
                    challenge: rand::random(),
                    signer: Mutex::new(None),
                    trees: Mutex::default(),
                });
                self.sessions.lock().insert(h.sess, s.clone());
                let t = auth::spnego_challenge(&auth::ntlm_challenge(&s.challenge, crate::backend::now()));
                let r = self.reply(&h, st::MORE_PROCESSING, body(&t), false);
                let mut p = s.pre.lock();
                *p = auth::sha512(&[&*p, &r]);
            }
            Some(Ntlm::Authenticate(t)) => {
                let s = self.sessions.lock().get(&h.sess).cloned();
                let Some(s) = s.filter(|s| s.signer.lock().is_none()) else {
                    self.reply(&h, st::USER_SESSION_DELETED, body_err(&[]), false);
                    return;
                };
                let Some(key) = auth::ntlm_verify(t, &s.challenge, &self.srv.user, &self.srv.pass) else {
                    self.sessions.lock().remove(&h.sess);
                    self.reply(&h, st::LOGON_FAILURE, body_err(&[]), false);
                    return;
                };
                let pre = auth::sha512(&[&*s.pre.lock(), m]);
                let k = auth::signing_key(&key, &pre);
                *s.signer.lock() = Some(Arc::new(Signer::new(k, self.algo.load(SeqCst) == 2)));
                self.reply(&h, st::OK, body(&auth::spnego_done()), true);
            }
            None => {
                self.reply(&h, st::LOGON_FAILURE, body_err(&[]), false);
            }
        }
    }
    fn cancel(&self, h: &Hdr) {
        let opens: Vec<_> = self.opens.lock().values().filter(|o| o.dir).cloned().collect();
        for o in opens {
            let w = {
                let mut n = o.notify.lock();
                let hit = n.wait.as_ref().is_some_and(|(_, x, _)| {
                    if h.async_id != 0 { x.async_id == h.async_id } else { x.mid == h.mid }
                });
                if hit { n.wait.take() } else { None }
            };
            if let Some((_, x, _)) = w {
                self.finish_async(&x, st::CANCELLED, vec![]);
                return;
            }
        }
    }

    // ---- polecenia ----

    async fn process(self: Arc<Self>, b: Bytes) {
        let mut chain = Chain::default();
        let mut out: Vec<Vec<u8>> = vec![];
        let mut sign: Vec<Option<Hdr>> = vec![];
        let mut at = 0;
        let compound = u32at(&b, 20) != 0;
        loop {
            let rest = &b[at..];
            if rest.len() < 64 || &rest[..4] != b"\xFESMB" {
                break;
            }
            let next = u32at(rest, 20) as usize;
            let len = if next == 0 { rest.len() } else { next.clamp(64, rest.len()) };
            let msg = b.slice(at..at + len);
            let mut h = Hdr::parse(&msg);
            if h.related() {
                h.sess = chain.sess;
                h.tree = chain.tree;
            } else {
                chain = Chain { sess: h.sess, tree: h.tree, ..Default::default() };
                chain.fid = u64::MAX;
            }
            let mut async_id = None;
            let r = if h.related() && chain.failed != 0 {
                Out::Reply(chain.failed, vec![])
            } else if compound {
                // Złożonych nie da się zapowiedzieć, więc muszą się zmieścić w czasie klienta.
                match tokio::time::timeout(Duration::from_secs(45), self.dispatch(&mut h, &msg, &mut chain)).await {
                    Ok(r) => r,
                    Err(_) => Out::Reply(st::IO_TIMEOUT, vec![]),
                }
            } else {
                let ih = h;
                let f = self.dispatch(&mut h, &msg, &mut chain);
                tokio::pin!(f);
                tokio::select! {
                    r = &mut f => r,
                    _ = tokio::time::sleep(Duration::from_secs(4)) => {
                        async_id = Some(self.interim(&ih));
                        f.await
                    }
                }
            };
            if let Out::Reply(status, _) = &r {
                tracing::trace!("cmd {} mid {} -> {status:#x}", h.cmd, h.mid);
            }
            if let Out::Reply(status, body) = r {
                if is_err(status) && h.cmd == 5 {
                    chain.failed = status;
                }
                let body = if is_err(status) && !(h.cmd == 16 && !body.is_empty()) {
                    body_err(&[])
                } else if is_err(status) {
                    body_err(&body)
                } else {
                    body
                };
                let mut m = Self::message(&h, status, body, async_id);
                if async_id.is_some() {
                    m[14..16].copy_from_slice(&0u16.to_le_bytes());
                }
                out.push(m);
                sign.push(h.signed().then_some(h));
            }
            if next == 0 {
                break;
            }
            at += len;
        }
        let n = out.len();
        for (i, m) in out.iter_mut().enumerate() {
            if i + 1 < n {
                m.resize(m.len().next_multiple_of(8), 0);
                let l = (m.len() as u32).to_le_bytes();
                m[20..24].copy_from_slice(&l);
            }
            if let Some(h) = &sign[i] {
                self.sign(h, m);
            }
        }
        if n > 0 {
            self.frame(&out);
        }
    }
    fn verify(&self, h: &Hdr, m: &[u8]) -> Result<Arc<Session>, u32> {
        let s = self.sessions.lock().get(&h.sess).cloned().ok_or(st::USER_SESSION_DELETED)?;
        let signer = s.signer.lock().clone().ok_or(st::USER_SESSION_DELETED)?;
        if h.signed() {
            let mut z = m.to_vec();
            z[48..64].fill(0);
            if signer.sign(&z, false) != m[48..64] {
                return Err(st::ACCESS_DENIED);
            }
        }
        Ok(s)
    }
    async fn dispatch(self: &Arc<Self>, h: &mut Hdr, m: &Bytes, chain: &mut Chain) -> Out {
        let min = match h.cmd {
            5 => 120,
            16 => 104,
            8 | 9 => 112,
            14 | 15 | 17 => 96,
            6 | 7 | 10 | 11 | 18 => 88,
            _ => 68,
        };
        if m.len() < min {
            return Out::Reply(st::INVALID_PARAMETER, vec![]);
        }
        let s = match self.verify(h, m) {
            Ok(s) => s,
            Err(e) => return Out::Reply(e, vec![]),
        };
        let r = match h.cmd {
            2 => {
                self.logoff(h.sess).await;
                Ok(W::default().u16(4).u16(0).0)
            }
            3 => {
                let r = self.tree_connect(&s, m);
                r.map(|(id, b)| {
                    h.tree = id;
                    chain.tree = id;
                    b
                })
            }
            13 => Ok(W::default().u16(4).u16(0).0),
            18 => self.lease_ack(m),
            _ => {
                let t = s.trees.lock().get(&h.tree).cloned();
                match t {
                    None => Err(st::NETWORK_NAME_DELETED),
                    // IPC$: nie udostępniamy żadnych potoków.
                    Some(None) => match h.cmd {
                        4 => {
                            s.trees.lock().remove(&h.tree);
                            Ok(W::default().u16(4).u16(0).0)
                        }
                        5 => Err(st::NAME_NOT_FOUND),
                        11 if u32at(m, 68) == 0x60194 => Err(st::FS_DRIVER_REQUIRED),
                        _ => Err(st::NOT_SUPPORTED),
                    },
                    Some(Some(sh)) => return self.file_cmd(h, m, chain, &s, sh).await,
                }
            }
        };
        match r {
            Ok(b) => Out::Reply(st::OK, b),
            Err(e) => Out::Reply(e, vec![]),
        }
    }
    async fn file_cmd(self: &Arc<Self>, h: &Hdr, m: &Bytes, chain: &mut Chain, s: &Session, sh: Arc<Share>) -> Out {
        // Położenie FileId w poszczególnych poleceniach.
        let fid_at = match h.cmd {
            8 | 9 | 17 => 80,
            16 => 88,
            _ => 72,
        };
        if h.cmd == 5 {
            return match self.create(m, sh).await {
                Ok((fid, b)) => {
                    chain.fid = fid;
                    Out::Reply(st::OK, b)
                }
                Err(e) => Out::Reply(e, vec![]),
            };
        }
        if h.cmd == 4 {
            s.trees.lock().remove(&h.tree);
            let gone: Vec<_> = {
                let mut g = self.opens.lock();
                let ids: Vec<u64> = g.iter().filter(|(_, o)| Arc::ptr_eq(&o.share, &sh)).map(|x| *x.0).collect();
                ids.iter().filter_map(|i| g.remove(i)).collect()
            };
            for o in gone {
                self.close_open(&o).await;
            }
            return Out::Reply(st::OK, W::default().u16(4).u16(0).0);
        }
        if h.cmd == 11 {
            return Out::Reply(
                match u32at(m, 68) {
                    0x60194 | 0x601B0 => st::FS_DRIVER_REQUIRED,
                    _ => st::INVALID_DEVICE_REQUEST,
                },
                vec![],
            );
        }
        let mut fid = u64at(m, fid_at);
        if fid == u64::MAX && h.related() {
            fid = chain.fid;
        }
        chain.fid = fid;
        let o = self.opens.lock().get(&fid).cloned();
        let Some(o) = o.filter(|o| Arc::ptr_eq(&o.share, &sh)) else { return Out::Reply(st::FILE_CLOSED, vec![]) };
        let mut status = st::OK;
        let r: Res = match h.cmd {
            6 => {
                self.opens.lock().remove(&fid);
                self.close_open(&o).await;
                Ok(self.close_reply(&o, u16at(m, 66) & 1 != 0))
            }
            7 => self.flush(&o).await,
            8 => self.read(&o, m).await,
            9 => self.write(&o, m).await,
            10 => self.lock(&o, m).await,
            14 => self.query_dir(&o, m).await,
            15 => return self.change_notify(h, &o, m),
            16 => match self.query_info(&o, m).await {
                Ok((s, b)) => {
                    status = s;
                    Ok(b)
                }
                Err((e, b)) => return Out::Reply(e, b),
            },
            17 => self.set_info(&o, m).await,
            _ => Err(st::NOT_SUPPORTED),
        };
        match r {
            Ok(b) => Out::Reply(status, b),
            Err(e) => Out::Reply(e, vec![]),
        }
    }
    fn tree_connect(&self, s: &Session, m: &[u8]) -> Result<(u32, Vec<u8>), u32> {
        let p = slice(m, u16at(m, 64 + 4) as usize, u16at(m, 64 + 6) as usize).ok_or(st::INVALID_PARAMETER)?;
        let p = auth::from_utf16(p);
        let name = p.rsplit('\\').next().unwrap_or("");
        let id = self.next.fetch_add(1, SeqCst) as u32;
        let (ty, sh) = if name.eq_ignore_ascii_case("IPC$") {
            (2u8, None)
        } else {
            (1u8, Some(self.srv.share(name).ok_or(st::BAD_NETWORK_NAME)?))
        };
        s.trees.lock().insert(id, sh);
        // 0x30: bez plików offline po stronie Windows.
        Ok((id, W::default().u16(16).u8(ty).u8(0).u32(0x30).u32(0).u32(0x001F_01FF).0))
    }
    async fn logoff(&self, sess: u64) {
        let s = self.sessions.lock().remove(&sess);
        if s.is_some() && self.sessions.lock().is_empty() {
            let all: Vec<_> = self.opens.lock().drain().map(|x| x.1).collect();
            for o in all {
                self.close_open(&o).await;
            }
        }
    }
    fn lease_ack(&self, m: &[u8]) -> Res {
        if u16at(m, 64) != 36 {
            return Err(st::INVALID_PARAMETER);
        }
        let key: [u8; 16] = slice(m, 72, 16).and_then(|k| k.try_into().ok()).ok_or(st::INVALID_PARAMETER)?;
        let state = u32at(m, 88);
        let shares: Vec<_> = self.srv.shares.read().values().cloned().collect();
        for s in shares {
            s.lease_ack(key, state);
        }
        Ok(W::default().u16(36).u16(0).u32(0).raw(&key).u32(state).u64(0).0)
    }
    pub(super) fn add_open(&self, o: &Arc<Open>) {
        self.opens.lock().insert(o.fid, o.clone());
    }
    pub(super) fn weak(self: &Arc<Self>) -> Weak<Self> {
        Arc::downgrade(self)
    }

    // ---- treść pliku ----

    async fn read(&self, o: &Open, m: &[u8]) -> Res {
        let (len, off, min) = (u32at(m, 68), u64at(m, 72), u32at(m, 96));
        // Strumienie metadanych Apple są zawsze puste.
        if o.stream {
            if len == 0 {
                let mut b = vec![17, 0, 80, 0];
                b.resize(16, 0);
                return Ok(b);
            }
            return Err(st::END_OF_FILE);
        }
        let n = o.node.as_ref().ok_or(st::INVALID_DEVICE_REQUEST)?;
        if o.access & 0x21 == 0 {
            return Err(st::ACCESS_DENIED);
        }
        if len > MAX_IO || off.checked_add(len as u64).is_none() {
            return Err(st::INVALID_PARAMETER);
        }
        if o.share.locked(o, off, off + len as u64, false) {
            return Err(st::FILE_LOCK_CONFLICT);
        }
        let d = o.share.vol.read(n, off, len as usize).await.map_err(|e| {
            tracing::warn!("odczyt {}: {e}", o.path());
            st::of(&e)
        })?;
        if (d.is_empty() && len > 0) || (d.len() as u32) < min {
            return Err(st::END_OF_FILE);
        }
        let mut b = Vec::with_capacity(16 + d.len());
        b.extend([17, 0, 80, 0]);
        b.extend((d.len() as u32).to_le_bytes());
        b.extend([0; 8]);
        b.extend(&d);
        Ok(b)
    }
    async fn flush(&self, o: &Open) -> Res {
        if let Some(n) = o.node.clone() {
            let r = tokio::task::spawn_blocking(move || n.sync()).await;
            r.map_err(|_| st::INVALID_DEVICE_REQUEST)?.map_err(|e| st::of(&e))?;
        }
        Ok(W::default().u16(4).u16(0).0)
    }
    async fn write(&self, o: &Open, m: &[u8]) -> Res {
        let (at, len, off) = (u16at(m, 66) as usize, u32at(m, 68), u64at(m, 72));
        if !o.write {
            return Err(st::ACCESS_DENIED);
        }
        // Zapis do strumienia metadanych: przyjmujemy, ale nic nie przechowujemy.
        if o.stream {
            slice(m, at, len as usize).ok_or(st::INVALID_PARAMETER)?;
            return Ok(W::default().u16(17).u16(0).u32(len).u32(0).u32(0).u8(0).0);
        }
        let n = o.node.as_ref().ok_or(st::INVALID_DEVICE_REQUEST)?;
        let d = slice(m, at, len as usize).ok_or(st::INVALID_PARAMETER)?;
        if off.checked_add(len as u64).is_none_or(|e| e > i64::MAX as u64) {
            return Err(st::INVALID_PARAMETER);
        }
        if o.share.locked(o, off, off + len as u64, true) {
            return Err(st::FILE_LOCK_CONFLICT);
        }
        o.share.changed(o).await;
        n.write(off, d).map_err(|e| {
            tracing::error!("zapis {}: {e}", o.path());
            st::of(&e)
        })?;
        Ok(W::default().u16(17).u16(0).u32(len).u32(0).u32(0).u8(0).0)
    }
    async fn lock(&self, o: &Open, m: &[u8]) -> Res {
        for i in 0..u16at(m, 66) as usize {
            let e = 88 + i * 24;
            let (a, len, f) = (u64at(m, e), u64at(m, e + 8), u32at(m, e + 16));
            let b = a.saturating_add(len);
            if f & 4 != 0 {
                if !o.share.unlock(o, a, b) {
                    return Err(st::RANGE_NOT_LOCKED);
                }
                continue;
            }
            let mut tries = 0;
            while !o.share.lock(o, a, b, f & 2 != 0) {
                tries += 1;
                if f & 0x10 != 0 || tries > 600 || o.closed.load(SeqCst) {
                    return Err(st::LOCK_NOT_GRANTED);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        Ok(W::default().u16(4).u16(0).0)
    }
    fn change_notify(self: &Arc<Self>, h: &Hdr, o: &Arc<Open>, m: &[u8]) -> Out {
        if !o.dir {
            return Out::Reply(st::INVALID_PARAMETER, vec![]);
        }
        let max = u32at(m, 68) as usize;
        let mut h = *h;
        h.async_id = self.interim(&h);
        let first = {
            let mut n = o.notify.lock();
            let first = !n.on;
            n.on = true;
            n.tree = u16at(m, 66) & 1 != 0;
            n.wait = Some((self.weak(), h, max));
            first
        };
        if first {
            o.share.vol.watch(&o.path(), true);
        }
        Share::pump(o);
        Out::Nothing
    }
    pub(super) fn end_notify(&self, o: &Open) {
        let n = std::mem::take(&mut *o.notify.lock());
        let Notify { on, wait, .. } = n;
        if on {
            o.share.vol.watch(&o.path(), false);
        }
        if let Some((_, h, _)) = wait {
            self.finish_async(&h, st::NOTIFY_CLEANUP, vec![]);
        }
    }
}

pub fn is_err(s: u32) -> bool {
    s >> 30 == 3 && s != st::MORE_PROCESSING || s == st::NO_MORE_FILES
}
