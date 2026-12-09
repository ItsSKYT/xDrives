//! Otwieranie, zamykanie, zmiana nazwy i kasowanie.
use super::auth;
use super::conn::{slice, u16at, u32at, u64at, Conn, Res, W};
use super::share::{file_id, Key, Open, Share};
use super::status as st;
use crate::backend::{now, Meta};
use crate::{vfs::names, Error};
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::Arc;

const DIR_FILE: u32 = 1;
const NON_DIR: u32 = 0x40;
const DELETE_ON_CLOSE: u32 = 0x1000;
pub const FULL: u32 = 0x001F_01FF;
/// Uprawnienia zmieniające treść pliku.
const WRITES: u32 = 0x2 | 0x4;

fn trace_path(p: &str) -> bool {
    ["dok", "tmp", "config", "repl", "bak", ".git"].iter().any(|x| p.contains(x))
}
fn expand(a: u32) -> u32 {
    let mut r = a & 0x01FF_FFFF;
    if a & 0x8000_0000 != 0 {
        r |= 0x0012_0089;
    }
    if a & 0x4000_0000 != 0 {
        r |= 0x0012_0116;
    }
    if a & 0x2000_0000 != 0 {
        r |= 0x0012_00A0;
    }
    if a & 0x1000_0000 != 0 {
        r |= FULL;
    }
    r
}
/// Ścieżka z Windows na wewnętrzną.
pub fn parse_path(raw: &str) -> Result<String, u32> {
    let p = raw.trim_matches('\\');
    if p.contains('\0') || p.contains(|c| matches!(c, '*' | '?' | '<' | '>' | '"' | '|' | '/')) || p.contains("\\\\") {
        return Err(st::NAME_INVALID);
    }
    Ok(p.replace('\\', "/"))
}
/// Dzieli `plik:strumień:$DATA` na ścieżkę pliku i nazwę strumienia (ADS).
/// Domyślny strumień (`plik::$DATA`) to zwykły plik, więc zwraca `None`.
pub fn split_stream(p: &str) -> (&str, Option<&str>) {
    let q = p.strip_suffix(":$DATA").unwrap_or(p);
    match q.split_once(':') {
        Some((base, s)) if !base.is_empty() && !s.is_empty() => (base, Some(s)),
        Some((base, _)) if !base.is_empty() => (base, None),
        _ => (q, None),
    }
}
pub fn attrs(m: &Meta, readonly: bool) -> u32 {
    let ro = if readonly && !m.dir { 1 } else { 0 };
    if m.dir {
        0x10
    } else {
        0x20 | ro
    }
}
pub fn alloc(size: u64) -> u64 {
    size.next_multiple_of(4096)
}
/// Cztery czasy + rozmiary + atrybuty w kolejności wspólnej dla CREATE i CLOSE.
fn stamp(w: W, m: &Meta, ro: bool) -> W {
    let t = if m.mtime == 0 { now() } else { m.mtime };
    w.u64(t).u64(t).u64(t).u64(t).u64(if m.dir { 0 } else { alloc(m.size) }).u64(m.size).u32(attrs(m, ro))
}

impl Open {
    pub fn meta(&self) -> Meta {
        if self.stream {
            return Meta { dir: false, size: 0, mtime: 0 };
        }
        match &self.node {
            Some(n) => {
                let (size, mtime) = n.size_mtime();
                Meta { dir: false, size, mtime }
            }
            None => Meta { dir: true, size: 0, mtime: 0 },
        }
    }
}

impl Conn {
    pub(super) async fn create(self: &Arc<Self>, m: &[u8], sh: Arc<Share>) -> Result<(u64, Vec<u8>), u32> {
        let b = &m[64..];
        let vol = sh.vol.clone();
        let asked = u32at(b, 24);
        let (mode, disp, opts) = (u32at(b, 32), u32at(b, 36), u32at(b, 40));
        let name = slice(m, u16at(b, 44) as usize, u16at(b, 46) as usize).ok_or(st::INVALID_PARAMETER)?;
        let full = parse_path(&auth::from_utf16(name))?;
        let (path, stream) = split_stream(&full);
        let stream = stream.map(str::to_string);
        let ro = vol.opt.readonly;
        tracing::trace!(
            "CREATE {path:?} stream {stream:?} access {asked:#x} share {mode} disp {disp} opts {opts:#x}"
        );

        // Konteksty: dzierżawa, MxAc, QFid.
        let (mut lease, mut mxac, mut qfid) = (None, false, false);
        let (co, cl) = (u32at(b, 48) as usize, u32at(b, 52) as usize);
        if let Some(mut c) = slice(m, co, cl).filter(|c| c.len() >= 16) {
            loop {
                let next = u32at(c, 0) as usize;
                let nm = slice(c, u16at(c, 4) as usize, u16at(c, 6) as usize).unwrap_or(&[]);
                let d = slice(c, u16at(c, 10) as usize, u32at(c, 12) as usize).unwrap_or(&[]);
                match nm {
                    b"RqLs" if d.len() >= 32 => {
                        let key: Key = d[..16].try_into().map_err(|_| st::INVALID_PARAMETER)?;
                        lease = Some((key, u32at(d, 16), u16at(d, 48), d.len() >= 52, u32at(d, 20), d.get(32..48).map(<[u8]>::to_vec)));
                    }
                    b"MxAc" => mxac = true,
                    b"QFid" => qfid = true,
                    _ => {}
                }
                if next == 0 || next >= c.len() {
                    break;
                }
                c = &c[next..];
            }
        }
        if b[3] != 0xFF {
            lease = None;
        }

        let mut access = expand(asked);
        if asked & 0x0200_0000 != 0 {
            access |= if ro { 0x0012_00A9 } else { FULL };
        }
        access &= FULL;
        let wants_write = access & (WRITES | 0x10000 | 0x40) != 0 || opts & DELETE_ON_CLOSE != 0;
        if ro && wants_write && asked & 0x0200_0000 == 0 {
            return Err(st::ACCESS_DENIED);
        }

        let guard = sh.stripe(&path).await;
        let (real, meta, action) = match vol.resolve(path).await {
            Ok((p, m)) => {
                if stream.is_none() && disp == 2 {
                    return Err(st::NAME_COLLISION);
                }
                if opts & DIR_FILE != 0 && !m.dir {
                    return Err(st::NOT_A_DIRECTORY);
                }
                // Metadane katalogów też mogą być strumieniami (np. FinderInfo folderu).
                if m.dir && stream.is_none() && opts & NON_DIR != 0 {
                    return Err(st::FILE_IS_A_DIRECTORY);
                }
                let over = matches!(disp, 0 | 4 | 5);
                if m.dir && over && stream.is_none() {
                    return Err(st::NAME_COLLISION);
                }
                if over && ro {
                    return Err(st::WRITE_PROTECTED);
                }
                let act = match disp {
                    0 => 0u32,
                    4 | 5 => 3,
                    _ => 1,
                };
                (p, Some(m), act)
            }
            Err(Error::NotFound(p)) => {
                if stream.is_some() {
                    return Err(st::NAME_NOT_FOUND);
                }
                if matches!(disp, 1 | 4) {
                    return Err(if sh.is_delete(path) { st::DELETE_PENDING } else { st::NAME_NOT_FOUND });
                }
                if ro {
                    return Err(st::WRITE_PROTECTED);
                }
                (p, None, 2)
            }
            Err(e) => return Err(st::of(&e)),
        };
        // Strumień metadanych nie może wyzerować pliku, do którego należy.
        let over = matches!(action, 0 | 3) && stream.is_none();
        if trace_path(path) {
            tracing::warn!(
                target: "XDTRACE",
                "CREATE {path:?} stream {stream:?} -> {real:?} disp {disp} action {action} found {}",
                meta.is_some()
            );
        }
        let admit_access = if over { access | 2 } else { access };
        sh.admit(&real, admit_access, mode, lease.as_ref().map(|l| l.0)).await?;

        let dir = stream.is_none() && meta.map_or(opts & DIR_FILE != 0, |m| m.dir);
        let write = !dir && (access & WRITES != 0 || over);
        let node = if stream.is_some() {
            // Treść strumieni Apple (FinderInfo, resource fork) jest pusta i nie trafia
            // na serwer — dzięki temu macOS nie tworzy plików `._nazwa`.
            None
        } else {
            match (dir, &meta) {
                (true, None) => {
                    vol.mkdir(&real).await.map_err(|e| st::of(&e))?;
                    None
                }
                (true, Some(_)) => None,
                (false, None) => Some(vol.create_node(&real).map_err(|e| st::of(&e))?),
                (false, Some(m)) => Some(vol.open_node(&real, *m, write).map_err(|e| st::of(&e))?),
            }
        };
        // create_node zawsze liczy piszącego.
        let write = write || (node.is_some() && meta.is_none());
        if over {
            if let Some(n) = &node {
                n.set_size(0).map_err(|e| st::of(&e))?;
            }
        }
        let o = Arc::new(Open {
            fid: self.fid(),
            share: sh.clone(),
            path: parking_lot::Mutex::new(real.clone()),
            dir,
            stream: stream.is_some(),
            access,
            mode,
            node,
            write,
            // Skasowanie strumienia nie może skasować pliku, do którego należy.
            delete_on_close: AtomicBool::new(stream.is_none() && opts & DELETE_ON_CLOSE != 0),
            key: lease.as_ref().filter(|_| !dir && stream.is_none()).map(|l| l.0),
            list: Default::default(),
            notify: Default::default(),
            closed: AtomicBool::new(false),
        });
        sh.insert(&o);
        self.add_open(&o);
        drop(guard);
        if over {
            sh.changed(&o).await;
        }

        // Odpowiedź.
        let mut ctx: Vec<(&[u8], Vec<u8>)> = vec![];
        let mut oplock = 0u8;
        if let Some((key, want, epoch, v2, flags, parent)) = lease.filter(|_| !dir && stream.is_none()) {
            oplock = 0xFF;
            let (state, ep) = sh.lease(&o, key, want, epoch, v2, self);
            let mut w = W::default().raw(&key).u32(state);
            w = if v2 {
                let f = flags & 4;
                let p = parent.filter(|_| f != 0).unwrap_or_else(|| vec![0; 16]);
                w.u32(f).u64(0).raw(&p).u16(ep).u16(0)
            } else {
                w.u32(0).u64(0)
            };
            ctx.push((b"RqLs", w.0));
        }
        if mxac {
            ctx.push((b"MxAc", W::default().u32(0).u32(if ro { 0x0012_00A9 } else { FULL }).0));
        }
        let id = file_id(&real);
        if qfid {
            ctx.push((b"QFid", W::default().u64(id).u64(sh.serial as u64).zero(16).0));
        }
        let mut m2 = o.meta();
        if let Some(m) = meta.filter(|m| m.dir) {
            m2.mtime = m.mtime;
        }
        let w = W::default().u16(89).u8(oplock).u8(0).u32(action);
        let w = stamp(w, &m2, ro).u32(0).u64(o.fid).u64(o.fid);
        let mut cb = vec![];
        for (i, (n, d)) in ctx.iter().enumerate() {
            let mut e = W::default().u32(0).u16(16).u16(4).u16(0).u16(24).u32(d.len() as u32).raw(n).u32(0).raw(d).0;
            if i + 1 < ctx.len() {
                e.resize(e.len().next_multiple_of(8), 0);
                let l = (e.len() as u32).to_le_bytes();
                e[..4].copy_from_slice(&l);
            }
            cb.extend(e);
        }
        let w = if cb.is_empty() { w.u32(0).u32(0).u8(0) } else { w.u32(64 + 88).u32(cb.len() as u32).raw(&cb) };
        Ok((o.fid, w.0))
    }
    fn fid(&self) -> u64 {
        use std::sync::atomic::AtomicU64;
        static FID: AtomicU64 = AtomicU64::new(1);
        FID.fetch_add(1, SeqCst)
    }
    pub(super) async fn close_open(&self, o: &Arc<Open>) {
        if o.closed.swap(true, SeqCst) {
            return;
        }
        self.end_notify(o);
        let last = o.share.remove(o);
        if trace_path(&o.path()) {
            tracing::warn!(target: "XDTRACE", "CLOSE {:?} last={last}", o.path());
        }
        if let Some(n) = &o.node {
            o.share.vol.close(n, o.write);
        }
        if last {
            let p = o.path();
            let r = if o.dir { o.share.vol.remove_dir(&p).await } else { o.share.vol.remove_file(&p).await };
            if let Err(e) = r {
                tracing::warn!("kasowanie {p}: {e}");
            }
            o.share.deleted(&p);
        }
    }
    pub(super) fn close_reply(&self, o: &Open, attrs: bool) -> Vec<u8> {
        let w = W::default().u16(60).u16(attrs as u16).u32(0);
        if attrs {
            stamp(w, &o.meta(), o.share.vol.opt.readonly).0
        } else {
            w.zero(52).0
        }
    }

    pub(super) async fn set_info(&self, o: &Arc<Open>, m: &[u8]) -> Res {
        let (ty, class) = (m.get(66).copied().unwrap_or(0), m.get(67).copied().unwrap_or(0));
        let d = slice(m, u16at(m, 72) as usize, u32at(m, 68) as usize).ok_or(st::INVALID_PARAMETER)?;
        let ok = Ok(W::default().u16(2).0);
        // Uprawnienia NTFS: zdalne serwery ich nie mają, ignorujemy jak inne dyski sieciowe.
        if ty == 3 {
            return ok;
        }
        if ty != 1 {
            return Err(st::NOT_SUPPORTED);
        }
        if o.share.vol.opt.readonly && class != 14 {
            return Err(st::WRITE_PROTECTED);
        }
        // Strumienie metadanych są puste: przyjmujemy informacje o nich, ale ich nie
        // przechowujemy — ważne tylko, żeby klient nie schodził do plików `._nazwa`.
        if o.stream {
            return match class {
                4 | 13 | 14 | 15 | 16 | 19 | 20 | 64 | 65 => ok,
                _ => Err(st::NOT_SUPPORTED),
            };
        }
        let vol = &o.share.vol;
        match class {
            4 => {
                let t = u64at(d, 16);
                if t != 0 && t < u64::MAX - 1 && !o.dir {
                    vol.set_mtime(&o.path(), t).await.map_err(|e| st::of(&e))?;
                }
            }
            10 | 65 => self.rename(o, d).await?,
            13 | 64 => {
                let on = if class == 13 { d.first().copied().unwrap_or(0) != 0 } else { u32at(d, 0) & 1 != 0 };
                if o.access & 0x10000 == 0 {
                    return Err(st::ACCESS_DENIED);
                }
                if on && o.path().is_empty() {
                    return Err(st::CANNOT_DELETE);
                }
                if on && o.dir {
                    let l = vol.list(&o.path()).await.map_err(|e| st::of(&e))?;
                    if !l.is_empty() {
                        return Err(st::DIRECTORY_NOT_EMPTY);
                    }
                }
                if !on {
                    o.delete_on_close.store(false, SeqCst);
                }
                o.share.set_delete(&o.path(), on);
            }
            19 | 20 => {
                let size = u64at(d, 0);
                let n = o.node.as_ref().ok_or(st::INVALID_PARAMETER)?;
                if !o.write {
                    return Err(st::ACCESS_DENIED);
                }
                if size > i64::MAX as u64 {
                    return Err(st::INVALID_PARAMETER);
                }
                // Rezerwacja miejsca (19) może plik tylko skrócić.
                if class == 20 || size < n.size_mtime().0 {
                    o.share.changed(o).await;
                    n.set_size(size).map_err(|e| st::of(&e))?;
                }
            }
            // 15: rozszerzone atrybuty (EA) — przyjmujemy i pomijamy, tak jak strumienie.
            14 | 15 | 16 => {}
            _ => return Err(st::NOT_SUPPORTED),
        }
        ok
    }
    async fn rename(&self, o: &Arc<Open>, d: &[u8]) -> Result<(), u32> {
        let sh = &o.share;
        let replace = d.first().copied().unwrap_or(0) & 1 != 0;
        let name = slice(d, 20, u32at(d, 16) as usize).ok_or(st::INVALID_PARAMETER)?;
        let full = parse_path(&auth::from_utf16(name))?;
        // Zmiana nazwy dotyczy pliku, nie strumienia metadanych.
        let (to, _) = split_stream(&full);
        let to = to.to_string();
        let from = o.path();
        if o.access & 0x10000 == 0 {
            return Err(st::ACCESS_DENIED);
        }
        if from.is_empty() || to.is_empty() || (o.dir && names::under(&to, &from) && to != from) {
            return Err(st::ACCESS_DENIED);
        }
        let _g = sh.stripe(&to).await;
        let target = match sh.vol.resolve(&to).await {
            Ok((p, m)) if p.to_lowercase() != from.to_lowercase() => {
                if !replace {
                    tracing::warn!(target: "XDTRACE", "RENAME {from:?} -> {to:?} busy=no replace=no => COLLISION");
                    return Err(st::NAME_COLLISION);
                }
                if m.dir || o.dir || !sh.replaceable(&p, o.fid).await {
                    tracing::warn!(
                        target: "XDTRACE",
                        "RENAME {from:?} -> {to:?} replace target open without share-delete => DENIED"
                    );
                    return Err(st::ACCESS_DENIED);
                }
                p
            }
            // Zmiana samej wielkości liter.
            Ok(_) => to.clone(),
            Err(Error::NotFound(p)) => p,
            Err(e) => return Err(st::of(&e)),
        };
        if o.dir && sh.busy(&from, o.fid).await {
            tracing::warn!(target: "XDTRACE", "RENAME DIR {from:?} busy => DENIED");
            return Err(st::ACCESS_DENIED);
        }
        // Niewysłane zmiany muszą trafić na serwer bez czekania na zamknięcie tego uchwytu.
        sh.vol.rename(&from, &target, o.dir, replace).await.map_err(|e| {
            tracing::warn!("zmiana nazwy {from} -> {target}: {e}");
            st::of(&e)
        })?;
        if trace_path(&from) || trace_path(&target) {
            tracing::warn!(target: "XDTRACE", "RENAME {from:?} -> {target:?} ok dir={} replace={replace}", o.dir);
        }
        sh.renamed(&from, &target);
        Ok(())
    }
}
