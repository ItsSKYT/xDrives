//! Zapytania o atrybuty, dysk i zawartość katalogów.
use super::auth::{from_utf16, utf16};
use super::conn::{body_buf, slice, u16at, u32at, Conn, Res, W};
use super::create::{alloc, attrs, FULL};
use super::share::{file_id, Open};
use super::status as st;
use crate::backend::{now, Entry, Meta};
use crate::vfs::names;

/// Znaki wieloznaczne Windows: * ? oraz < > " (DOS_STAR, DOS_QM, DOS_DOT).
pub fn matches(pat: &[char], s: &[char]) -> bool {
    match pat.first() {
        None => s.is_empty(),
        Some('*') | Some('<') => {
            let rest = &pat[1..];
            rest.is_empty() || (0..=s.len()).any(|i| matches(rest, &s[i..]))
        }
        Some('?') => !s.is_empty() && matches(&pat[1..], &s[1..]),
        Some('>') => matches(&pat[1..], if s.is_empty() || s[0] == '.' { s } else { &s[1..] }),
        Some('"') => {
            if s.first() == Some(&'.') {
                matches(&pat[1..], &s[1..])
            } else {
                s.is_empty() && matches(&pat[1..], s)
            }
        }
        Some(c) => s.first() == Some(c) && matches(&pat[1..], &s[1..]),
    }
}

fn times(w: W, m: &Meta) -> W {
    let t = if m.mtime == 0 { now() } else { m.mtime };
    w.u64(t).u64(t).u64(t).u64(t)
}
fn sizes(m: &Meta) -> (u64, u64) {
    if m.dir {
        (0, 0)
    } else {
        (alloc(m.size), m.size)
    }
}

fn dir_entry(class: u8, e: &Entry, path: &str, ro: bool) -> Option<Vec<u8>> {
    let nm = utf16(&e.name);
    let id = file_id(path);
    if class == 12 {
        return Some(W::default().u32(0).u32(0).u32(nm.len() as u32).raw(&nm).0);
    }
    let (al, eof) = sizes(&e.meta);
    let w = times(W::default().u32(0).u32(0), &e.meta).u64(eof).u64(al).u32(attrs(&e.meta, ro)).u32(nm.len() as u32);
    Some(
        match class {
            1 => w,
            2 => w.u32(0),
            3 => w.u32(0).zero(26),
            37 => w.u32(0).zero(26).u16(0).u64(id),
            38 => w.u32(0).u32(0).u64(id),
            60 => w.u32(0).u32(0).u64(id).u64(0),
            _ => return None,
        }
        .raw(&nm)
        .0,
    )
}

impl Conn {
    pub(super) async fn query_dir(&self, o: &Open, m: &[u8]) -> Res {
        if !o.dir {
            return Err(st::INVALID_PARAMETER);
        }
        let (class, flags) = (m[66], m[67]);
        let pat = slice(m, u16at(m, 88) as usize, u16at(m, 90) as usize).map(from_utf16).unwrap_or_default();
        let max = (u32at(m, 92) as usize).min(1 << 20);
        if !matches!(class, 1 | 2 | 3 | 12 | 37 | 38 | 60) {
            return Err(st::INVALID_INFO_CLASS);
        }
        let need = {
            let l = o.list.lock();
            flags & 0x11 != 0 || l.items.is_none()
        };
        let base = o.path();
        if need {
            let mut items = o.share.vol.list(&base).await.map_err(|e| st::of(&e))?;
            let dot = Meta { dir: true, size: 0, mtime: 0 };
            items.insert(0, Entry { name: "..".into(), meta: dot });
            items.insert(0, Entry { name: ".".into(), meta: dot });
            if !pat.is_empty() && pat != "*" {
                let p: Vec<char> = pat.to_lowercase().chars().collect();
                let plain = !pat.contains(|c| matches!(c, '*' | '?' | '<' | '>' | '"'));
                let low = pat.to_lowercase();
                items.retain(|e| {
                    let n = e.name.to_lowercase();
                    if plain { n == low } else { matches(&p, &n.chars().collect::<Vec<_>>()) }
                });
            }
            let mut l = o.list.lock();
            l.items = Some(items);
            l.pos = 0;
            l.pattern = pat;
        }
        let mut l = o.list.lock();
        let first = l.pos == 0;
        let ro = o.share.vol.opt.readonly;
        let mut out: Vec<u8> = vec![];
        let (mut last, mut pos) = (0, l.pos);
        if let Some(items) = &l.items {
            while let Some(e) = items.get(pos) {
                let path = if e.name == "." || e.name == ".." { base.clone() } else { names::join(&base, &e.name) };
                let Some(b) = dir_entry(class, e, &path, ro) else { return Err(st::INVALID_INFO_CLASS) };
                let at = out.len().next_multiple_of(8);
                if at + b.len() > max {
                    break;
                }
                if !out.is_empty() {
                    out.resize(at, 0);
                    let d = ((at - last) as u32).to_le_bytes();
                    out[last..last + 4].copy_from_slice(&d);
                }
                last = at;
                out.extend(b);
                pos += 1;
                if flags & 2 != 0 {
                    break;
                }
            }
            if out.is_empty() {
                return Err(if pos < items.len() {
                    st::INFO_LENGTH_MISMATCH
                } else if first {
                    st::NO_SUCH_FILE
                } else {
                    st::NO_MORE_FILES
                });
            }
        }
        l.pos = pos;
        Ok(body_buf(&out))
    }

    /// Ok((status, ciało)); Err((status, dane błędu)).
    pub(super) async fn query_info(&self, o: &Open, m: &[u8]) -> Result<(u32, Vec<u8>), (u32, Vec<u8>)> {
        let (ty, class, max) = (m[66], m[67], u32at(m, 68) as usize);
        let (d, cut) = match ty {
            1 => self.file_info(o, class).await,
            2 => self.fs_info(o, class).await,
            3 => Ok((security(u32at(m, 80), &self.srv.owner), false)),
            _ => Err(st::NOT_SUPPORTED),
        }
        .map_err(|e| (e, vec![]))?;
        if d.len() <= max {
            return Ok((st::OK, body_buf(&d)));
        }
        if ty == 3 {
            return Err((st::BUFFER_TOO_SMALL, (d.len() as u32).to_le_bytes().to_vec()));
        }
        if cut && max >= 8 {
            return Ok((st::BUFFER_OVERFLOW, body_buf(&d[..max])));
        }
        Err((st::INFO_LENGTH_MISMATCH, vec![]))
    }
    async fn file_info(&self, o: &Open, class: u8) -> Result<(Vec<u8>, bool), u32> {
        let path = o.path();
        let mut m = o.meta();
        if o.dir {
            if let Ok((_, x)) = o.share.vol.resolve(&path).await {
                m.mtime = x.mtime;
            }
        }
        let ro = o.share.vol.opt.readonly;
        let (al, eof) = sizes(&m);
        let at = attrs(&m, ro);
        let id = file_id(&path);
        let del = o.share.is_delete(&path) as u8;
        let name = utf16(&format!("\\{}", path.replace('/', "\\")));
        let basic = |w: W| times(w, &m).u32(at).u32(0);
        let std = |w: W| w.u64(al).u64(eof).u32(1).u8(del).u8(m.dir as u8).u16(0);
        let w = W::default();
        Ok(match class {
            4 => (basic(w).0, false),
            5 => (std(w).0, false),
            6 => (w.u64(id).0, false),
            7 => (w.u32(0).0, false),
            8 => (w.u32(o.access).0, false),
            // Pusta lista rozszerzonych atrybutów.
            15 => (w.u32(0).0, false),
            14 => (w.u64(0).0, false),
            16 | 17 => (w.u32(0).0, false),
            18 => {
                let w = std(basic(w)).u64(id).u32(0).u32(o.access).u64(0).u32(0).u32(0);
                (w.u32(name.len() as u32).raw(&name).0, true)
            }
            22 => {
                if m.dir {
                    (vec![], true)
                } else {
                    let n = utf16("::$DATA");
                    (w.u32(0).u32(n.len() as u32).u64(eof).u64(al).raw(&n).0, true)
                }
            }
            28 => (w.u64(eof).u64(0).0, false),
            34 => (times(w, &m).u64(al).u64(eof).u32(at).u32(0).0, false),
            35 => (w.u32(at).u32(0).0, false),
            48 => (w.u32(name.len() as u32 - 2).raw(&name[2..]).0, true),
            59 => (w.u64(o.share.serial as u64).u64(id).u64(0).0, false),
            21 => return Err(st::NAME_NOT_FOUND),
            _ => return Err(st::INVALID_INFO_CLASS),
        })
    }
    async fn fs_info(&self, o: &Open, class: u8) -> Result<(Vec<u8>, bool), u32> {
        const UNIT: u64 = 4096;
        let sh = &o.share;
        let w = W::default();
        Ok(match class {
            1 => {
                let l = utf16(&sh.label.chars().take(32).collect::<String>());
                (w.u64(0).u32(sh.serial).u32(l.len() as u32).u8(0).u8(0).raw(&l).0, true)
            }
            3 => {
                let (t, f) = sh.vol.space().await;
                (w.u64(t / UNIT).u64(f / UNIT).u32(8).u32(512).0, false)
            }
            4 => (w.u32(7).u32(0x20).0, false),
            5 => {
                // Zachowuje wielkość liter, Unicode; opcjonalnie tylko do odczytu.
                let mut f = 0x2 | 0x4 | if sh.vol.opt.readonly { 0x8_0000 } else { 0 };
                if cfg!(target_os = "macos") {
                    // Nazwane strumienie i EA: bez nich macOS zapisuje metadane w plikach `._nazwa`.
                    f |= 0x0004_0000 | 0x0080_0000;
                }
                let n = utf16("NTFS");
                (w.u32(f).u32(255).u32(n.len() as u32).raw(&n).0, true)
            }
            7 => {
                let (t, f) = sh.vol.space().await;
                (w.u64(t / UNIT).u64(f / UNIT).u64(f / UNIT).u32(8).u32(512).0, false)
            }
            11 => (w.u32(512).u32(4096).u32(4096).u32(4096).u32(0).u32(0).u32(0).0, false),
            _ => return Err(st::INVALID_INFO_CLASS),
        })
    }
}

/// Właściciel: bieżący użytkownik; dostęp: pełny. O faktycznych prawach decyduje serwer zdalny.
fn security(what: u32, owner: &[u8]) -> Vec<u8> {
    const EVERYONE: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0];
    let owner = if owner.is_empty() { &EVERYONE[..] } else { owner };
    let (own, grp, dacl) = (what & 1 != 0, what & 2 != 0, what & 4 != 0);
    let mut body = vec![];
    let mut put = |on: bool, d: &[u8]| {
        if !on {
            return 0;
        }
        let at = 20 + body.len() as u32;
        body.extend(d);
        at
    };
    let (a, b) = (put(own, owner), put(grp, owner));
    let acl = W::default().u8(2).u8(0).u16(28).u16(1).u16(0).u8(0).u8(3).u16(20).u32(FULL).raw(&EVERYONE).0;
    let c = put(dacl, &acl);
    W::default().u8(1).u8(0).u16(0x8000 | if dacl { 4 } else { 0 }).u32(a).u32(b).u32(0).u32(c).raw(&body).0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wildcards() {
        let t = |p: &str, s: &str| matches(&p.chars().collect::<Vec<_>>(), &s.chars().collect::<Vec<_>>());
        assert!(t("*", "abc.txt") && t("*.txt", "abc.txt") && t("a?c.*", "abc.txt"));
        assert!(!t("*.doc", "abc.txt") && t("abc<", "abc.txt") && t("abc\"*", "abc.txt"));
    }
}
