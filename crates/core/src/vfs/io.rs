//! Treść plików: odczyt z wyprzedzeniem, wysyłka w tle, porządki w cache.
use super::node::{Saved, Wait, UNIT};
use super::*;
use crate::backend::{to_unix, Source};
use bytes::Bytes;

/// Największe wyprzedzenie przy odczycie sekwencyjnym.
const RA_MAX: u64 = 32 << 20;
/// Dopuszczalna różnica czasów (2 s), bo protokoły podają go z różną dokładnością.
const TIME_SLACK: u64 = 20_000_000;

impl Volume {
    /// Otwiera plik zwrócony przez `resolve`. Trzeba go potem zamknąć przez `close`.
    pub fn open_node(&self, p: &str, m: Meta, write: bool) -> Result<Arc<Node>> {
        if write {
            self.check_rw()?;
        }
        let mut g = self.nodes.lock();
        let n = g
            .entry(p.to_string())
            .or_insert_with(|| Node::new(&self.opt.cache_dir, p.into(), m.size, m.mtime, Some((m.size, m.mtime))))
            .clone();
        {
            let mut s = n.s.lock();
            s.used = Instant::now();
            // Plik zmienił się na serwerze od czasu pobrania.
            if !s.dirty() && n.opens.load(SeqCst) == 0 && s.remote != Some((m.size, m.mtime)) {
                s.invalidate(m.size, m.mtime);
            }
        }
        n.opens.fetch_add(1, SeqCst);
        if write {
            n.writers.fetch_add(1, SeqCst);
        }
        Ok(n)
    }
    pub fn create_node(&self, p: &str) -> Result<Arc<Node>> {
        self.check_rw()?;
        let n = Node::new(&self.opt.cache_dir, p.into(), 0, now(), None);
        n.mark_created()?;
        n.opens.fetch_add(1, SeqCst);
        n.writers.fetch_add(1, SeqCst);
        self.nodes.lock().insert(p.into(), n.clone());
        self.edit_dir(parent(p), |d| d.put(name(p), Meta { dir: false, size: 0, mtime: now() }));
        self.emit(p, Act::Added, false);
        Ok(n)
    }
    pub async fn set_mtime(&self, p: &str, t: crate::backend::FileTime) -> Result<()> {
        if let Some(n) = self.node(p) {
            let busy = n.s.lock().dirty() || n.writers.load(SeqCst) > 0;
            if busy {
                n.set_mtime(t);
                return Ok(());
            }
        }
        let rp = to_remote(p);
        self.retry(|| self.be.set_mtime(&rp, t)).await?;
        let m = self.retry(|| self.be.stat(&rp)).await?;
        if let Some(n) = self.node(p) {
            let mut s = n.s.lock();
            if !s.dirty() && s.size == m.size {
                s.mtime = m.mtime;
                s.remote = Some((m.size, m.mtime));
                s.unsaved = true;
            }
        }
        self.edit_dir(parent(p), |d| d.put(name(p), m));
        Ok(())
    }
    pub fn close(&self, n: &Arc<Node>, write: bool) {
        if write {
            n.writers.fetch_sub(1, SeqCst);
        }
        n.opens.fetch_sub(1, SeqCst);
        if !write {
            return;
        }
        let (dirty, p, m) = {
            let s = n.s.lock();
            (s.dirty(), s.path.clone(), Meta { dir: false, size: s.size, mtime: s.mtime })
        };
        if dirty {
            if let Err(e) = n.checkpoint() {
                tracing::error!("cache {p}: {e}");
            }
            self.edit_dir(parent(&p), |d| d.put(name(&p), m));
            self.emit(&p, Act::Modified, false);
            if n.writers.load(SeqCst) == 0 {
                n.s.lock().sticky = false;
                self.enqueue(n, Duration::from_millis(250));
            }
        }
    }
    pub async fn read(&self, n: &Arc<Node>, off: u64, len: usize) -> Result<Bytes> {
        let end = off + len as u64;
        let ahead = {
            let mut s = n.s.lock();
            let known = s.seq_end != u64::MAX;
            // Windows wysyła kilka odczytów naraz i potrafią się wyprzedzać.
            let cont = known && off <= s.seq_end + (2 << 20) && off + (4 << 20) >= s.seq_end;
            if cont {
                s.seq = (s.seq + 1).min(12);
                s.seq_end = s.seq_end.max(end);
            } else {
                s.seq = u32::from(off == 0);
                s.seq_end = end;
            }
            match s.seq {
                0 => 0,
                k => ((len as u64).max(UNIT) << k.min(8)).min(RA_MAX).min(self.opt.cache_limit / 4),
            }
        };
        let mut first = true;
        for _ in 0..64 {
            let gap = match n.try_read(off, len)? {
                Ok(b) => {
                    if first && ahead > 0 {
                        self.fetch(n, end, end + ahead, true);
                    }
                    return Ok(b);
                }
                Err(g) => g.0,
            };
            let w = self.fetch(n, gap, end, false);
            if first && ahead > 0 {
                self.fetch(n, end, end + ahead, true);
            }
            first = false;
            if w.is_empty() {
                tokio::task::yield_now().await;
            }
            wait_all(w).await?;
        }
        Err(Error::Other("plik zmienia się w trakcie odczytu".into()))
    }
    /// Uruchamia brakujące pobierania [a, b); zwraca te, na które można czekać.
    fn fetch(&self, n: &Arc<Node>, a: u64, b: u64, ahead: bool) -> Vec<Wait> {
        let mut waits = vec![];
        let Some(me) = self.me.upgrade() else { return waits };
        let mut s = n.s.lock();
        let rlen = s.rlen;
        let b = b.min(rlen);
        if a >= b || s.deleted {
            return waits;
        }
        let (mut u, last) = (a / UNIT, (b - 1) / UNIT);
        let max_units = (self.caps.max_read / UNIT).max(1);
        while u <= last {
            if s.valid.covers(u * UNIT, ((u + 1) * UNIT).min(rlen)) {
                u += 1;
                continue;
            }
            if let Some(w) = s.inflight.get(&u) {
                waits.push(w.clone());
                u += 1;
                continue;
            }
            let mut v = u + 1;
            while v <= last
                && v - u < max_units
                && !s.inflight.contains_key(&v)
                && !s.valid.covers(v * UNIT, ((v + 1) * UNIT).min(rlen))
            {
                v += 1;
            }
            let (tx, rx) = watch::channel(None);
            for k in u..v {
                s.inflight.insert(k, rx.clone());
            }
            waits.push(rx);
            let (path, epoch) = (to_remote(&s.path), s.epoch);
            let (x, y) = (u * UNIT, (v * UNIT).min(rlen));
            let (me, node, units) = (me.clone(), n.clone(), u..v);
            tokio::spawn(async move {
                let r = me.fetch_one(&node, &path, epoch, x, y, ahead).await;
                {
                    let mut s = node.s.lock();
                    if s.epoch == epoch {
                        for k in units {
                            s.inflight.remove(&k);
                        }
                    }
                }
                let _ = tx.send(Some(r));
            });
            u = v;
        }
        waits
    }
    async fn fetch_one(&self, n: &Arc<Node>, path: &str, epoch: u64, x: u64, y: u64, ahead: bool) -> Result<()> {
        // Odczyt wyprzedzający nie zajmuje ostatniego miejsca: zostaje dla odczytu na żądanie.
        let mut permit = self
            .fetches
            .clone()
            .acquire_many_owned(if ahead { 2 } else { 1 })
            .await
            .map_err(|_| Error::Net("zatrzymano".into()))?;
        if ahead {
            drop(permit.split(1));
        }
        let d = self.retry_in(180, || self.be.read(path, x, y - x)).await?;
        self.down.fetch_add(d.len() as u64, Relaxed);
        if (d.len() as u64) < y - x {
            let same = n.s.lock().epoch == epoch;
            if same {
                // Lista katalogu jest nieaktualna: wymuś jej odświeżenie.
                self.slot(parent(&n.path())).d.lock().at = None;
                return Err(Error::Other("plik na serwerze jest krótszy niż na liście".into()));
            }
        }
        n.store(epoch, x, &d)
    }

    // ---- wysyłka ----

    pub(super) fn enqueue(&self, n: &Arc<Node>, delay: Duration) {
        {
            let mut s = n.s.lock();
            if s.queued || !s.dirty() {
                return;
            }
            s.queued = true;
            if s.unsaved {
                let _ = s.save();
            }
        }
        let (Some(me), n) = (self.me.upgrade(), n.clone()) else { return };
        tokio::spawn(async move {
            let mut wait = delay;
            let mut fails = 0u32;
            let mut stop = me.stopped.subscribe();
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = stop.wait_for(|x| *x) => break,
                }
                // Po odłączeniu dysku wysyłkę dokończy następne połączenie.
                let r = tokio::select! {
                    r = me.upload(&n) => r,
                    _ = stop.wait_for(|x| *x) => break,
                };
                match r {
                    Ok(true) => break,
                    Ok(false) => wait = Duration::from_millis(500),
                    Err(e) => {
                        fails += 1;
                        n.s.lock().error = Some(e.to_string());
                        tracing::warn!("wysyłka {}: {e}", n.path());
                        wait = Duration::from_secs((1u64 << fails.min(6)).min(60));
                    }
                }
            }
            n.s.lock().queued = false;
        });
    }
    /// Ok(true): wszystko wysłane. Ok(false): w trakcie doszły nowe zmiany.
    async fn upload(&self, n: &Arc<Node>) -> Result<bool> {
        let _permit = self.uploads.acquire().await.map_err(|_| Error::Net("zatrzymano".into()))?;
        loop {
            // Jeden transfer danego pliku naraz.
            {
                let mut s = n.s.lock();
                if s.deleted || !s.dirty() {
                    return Ok(true);
                }
                if !s.uploading {
                    s.uploading = true;
                    s.tried = true;
                    s.sending = std::mem::take(&mut s.dirty);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        n.sent.store(0, Relaxed);
        let r = self.upload_inner(n).await;
        let mut s = n.s.lock();
        s.uploading = false;
        let sending = std::mem::take(&mut s.sending);
        match r {
            Ok((gen, size, m)) => {
                s.remote = Some((m.size, m.mtime));
                s.rlen = size.min(s.size);
                s.error = None;
                let clean = s.gen == gen;
                if clean {
                    s.changed = false;
                    s.dirty.clear();
                    s.mtime = m.mtime;
                }
                let _ = s.save();
                let p = s.path.clone();
                let gone = s.deleted;
                drop(s);
                if clean && !gone {
                    self.edit_dir(parent(&p), |d| {
                        if d.at.is_some() {
                            d.put(name(&p), m)
                        }
                    });
                }
                Ok(clean)
            }
            Err(e) => {
                s.dirty.merge(&sending);
                let z = s.size;
                s.dirty.clip(z);
                s.changed = true;
                if s.deleted {
                    Ok(true)
                } else {
                    Err(e)
                }
            }
        }
    }
    async fn upload_inner(&self, n: &Arc<Node>) -> Result<(u64, u64, Meta)> {
        let (path, mut remote) = {
            let s = n.s.lock();
            (s.path.clone(), s.remote)
        };
        let mut rp = to_remote(&path);
        let mut conflict = false;
        if let Some((sz, mt)) = remote {
            // Czy ktoś nie zmienił pliku na serwerze w międzyczasie?
            match self.retry(|| self.be.stat(&rp)).await {
                Ok(m) if m.size == sz && m.mtime.abs_diff(mt) <= TIME_SLACK => {}
                Ok(_) => {
                    // Brakujących fragmentów starej wersji nie da się już pobrać.
                    if !n.s.lock().complete() {
                        return Err(Error::Other("plik zmienił się na serwerze, nie można połączyć zmian".into()));
                    }
                    let c = conflict_name(&path);
                    tracing::warn!("konflikt: {path} zmieniony na serwerze, zapis jako {c}");
                    rp = to_remote(&c);
                    self.conflicts.lock().push(c);
                    remote = None;
                    conflict = true;
                }
                Err(Error::NotFound(_)) => {
                    if !n.s.lock().complete() {
                        return Err(Error::Other("plik usunięto z serwera przed pobraniem całości".into()));
                    }
                    remote = None;
                }
                Err(e) => return Err(e),
            }
        }
        let patch = self.caps.range_write && remote.is_some();
        if !patch {
            self.ensure_all(n).await?;
        }
        let (gen, src, keep, ranges) = {
            let mut s = n.s.lock();
            if s.deleted {
                return Err(Error::Other("usunięto".into()));
            }
            let file = s.open_file()?;
            let (node, vol) = (n.clone(), self.me.clone());
            let progress = Arc::new(move |k: u64| {
                node.sent.fetch_add(k, Relaxed);
                if let Some(v) = vol.upgrade() {
                    v.up.fetch_add(k, Relaxed);
                }
            });
            let mut r = s.sending.clone();
            r.merge(&s.dirty);
            r.clip(s.size);
            let src = Source { file: Some(file), size: s.size, mtime: s.mtime, progress };
            (s.gen, src, s.rlen, r.iter().collect::<Vec<_>>())
        };
        let up = async {
            if patch {
                self.be.patch(&rp, &src, keep, &ranges).await
            } else {
                self.be.put(&rp, &src).await
            }
        };
        // Przerwij, jeśli w trakcie plik skasowano albo transfer stanął.
        let guard = async {
            let (mut last, mut at) = (0, Instant::now());
            loop {
                tokio::time::sleep(Duration::from_millis(100)).await;
                // Mały plik niech się dokończy: to pewniejsze niż zrywanie transferu w połowie.
                if src.size > 4 << 20 && n.s.lock().deleted {
                    break Error::Other("usunięto".into());
                }
                let k = n.sent.load(Relaxed);
                if k != last {
                    (last, at) = (k, Instant::now());
                } else if at.elapsed() > Duration::from_secs(180) {
                    break Error::Net("wysyłka stanęła".into());
                }
            }
        };
        let r = tokio::select! { r = up => r, e = guard => Err(e) };
        let mut m = match r {
            Ok(m) => {
                self.set_link(Link::Online);
                m
            }
            Err(e) => {
                if e.transient() {
                    self.set_link(Link::Retrying(e.to_string()));
                }
                return Err(e);
            }
        };
        let want = n.s.lock().user_mtime;
        if let Some(t) = want.filter(|t| t.abs_diff(m.mtime) > TIME_SLACK) {
            if self.be.set_mtime(&rp, t).await.is_ok() {
                if let Ok(x) = self.be.stat(&rp).await {
                    m = x;
                }
            }
        }
        if conflict {
            // Lokalny plik wraca do wersji z serwera; nasza jest obok pod nową nazwą.
            let x = self.be.stat(&to_remote(&path)).await?;
            {
                let mut s = n.s.lock();
                if s.gen == gen {
                    s.changed = false;
                    s.invalidate(x.size, x.mtime);
                }
            }
            self.slot(parent(&path)).d.lock().at = None;
            let _ = self.events.send(Event { path, act: Act::Modified, dir: false, remote: true });
            return Ok((gen, x.size, x));
        }
        Ok((gen, src.size, m))
    }
    /// Pobiera brakujące fragmenty: protokół bez zapisu częściowego wymaga całego pliku.
    async fn ensure_all(&self, n: &Arc<Node>) -> Result<()> {
        loop {
            let (a, rlen) = {
                let s = n.s.lock();
                match s.valid.gaps(0, s.rlen).first() {
                    None => return Ok(()),
                    Some(g) => (g.0, s.rlen),
                }
            };
            let b = (a + (8 << 20)).min(rlen);
            let w = self.fetch(n, a, b, false);
            self.fetch(n, b, b + (24 << 20), true);
            wait_all(w).await?;
        }
    }
    pub(super) async fn flush_node(&self, n: &Arc<Node>) -> Result<()> {
        for _ in 0..20 {
            if !n.s.lock().dirty() {
                return Ok(());
            }
            self.upload(n).await?;
        }
        Err(Error::Other("plik jest wciąż zapisywany".into()))
    }
    /// Czeka na wysłanie wszystkiego. Zwraca liczbę plików, które zostały w kolejce.
    pub async fn flush_all(&self, limit: Duration) -> usize {
        let end = Instant::now() + limit;
        for n in self.all_nodes() {
            self.enqueue(&n, Duration::ZERO);
        }
        while self.pending() > 0 && Instant::now() < end {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.pending()
    }
    /// Niewysłane pliki zostają na dysku i wyślą się po ponownym połączeniu.
    pub async fn stop(&self) {
        let _ = self.stopped.send(true);
        for n in self.all_nodes() {
            let mut s = n.s.lock();
            if !s.deleted && (s.dirty() || !s.valid.is_empty()) {
                let _ = s.save();
            }
        }
        self.be.close().await;
    }

    // ---- konserwacja ----

    pub(super) fn load_cache(&self) {
        let Ok(rd) = std::fs::read_dir(&self.opt.cache_dir) else { return };
        let mut known = std::collections::HashSet::new();
        let files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        for p in files.iter().filter(|p| p.extension().is_some_and(|e| e == "json")) {
            let Some(mut s) = std::fs::read(p).ok().and_then(|b| serde_json::from_slice::<Saved>(&b).ok()) else {
                continue;
            };
            let dirty = s.changed || !s.dirty.is_empty();
            let dat = std::fs::metadata(p.with_extension("dat")).map(|m| m.len()).ok();
            let has = dat.is_some();
            if (!dirty && s.remote.is_none()) || (s.size > 0 && !has) {
                continue;
            }
            known.insert(p.with_extension(""));
            let len = dat.unwrap_or(0);
            if dirty && s.dirty.iter().any(|(_, b)| b > len) {
                // Utrata zasilania: treść nie zdążyła się zapisać. Zer na serwer nie wysyłamy.
                tracing::error!("{}: niepełne dane w cache, nie wysyłam ({})", s.path, p.display());
                continue;
            }
            if dirty && len > s.size {
                // Program przerwano w trakcie zapisu: treści jest więcej, niż mówi opis.
                s.valid.add(s.size, len);
                s.dirty.add(s.size, len);
                s.size = len;
            }
            let n = Node::with_base(p.with_extension(""), s.path.clone(), s.size, s.mtime, s.remote);
            {
                let mut t = n.s.lock();
                t.rlen = s.rlen;
                t.tried = true;
                t.valid = s.valid;
                t.dirty = s.dirty;
                t.changed = s.changed;
                t.user_mtime = s.user_mtime;
            }
            self.nodes.lock().insert(s.path.clone(), n.clone());
            if dirty {
                tracing::info!("wznawiam wysyłkę {}", s.path);
                let m = Meta { dir: false, size: s.size, mtime: s.mtime };
                self.edit_dir(parent(&s.path), |d| d.put(name(&s.path), m));
                self.enqueue(&n, Duration::from_secs(1));
            }
        }
        for p in files {
            if !known.contains(&p.with_extension("")) {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    pub(super) fn tick(&self, n: u32) {
        let nodes = self.all_nodes();
        let mut used = 0u64;
        for x in &nodes {
            let idle = {
                let mut s = x.s.lock();
                if s.unsaved && !s.deleted {
                    let _ = s.save();
                }
                used += s.valid.total();
                s.dirty() && !s.queued && s.written.elapsed() > Duration::from_secs(5)
            };
            if idle {
                // Plik długo otwarty do zapisu (nagrywanie, logi): wysyłamy w przerwach.
                self.enqueue(x, Duration::ZERO);
            }
        }
        if used > self.opt.cache_limit {
            self.evict(nodes, used);
        }
        if n % 5 == 0 {
            let w: Vec<String> = self.watched.lock().keys().cloned().collect();
            for p in w {
                let d = self.slot(&p);
                let old = d.d.lock().at.is_none_or(|t| t.elapsed() > FRESH);
                if old {
                    self.refresh_bg(&p, &d);
                }
            }
        }
    }
    fn evict(&self, nodes: Vec<Arc<Node>>, mut used: u64) {
        let goal = self.opt.cache_limit / 10 * 9;
        let mut v: Vec<_> = nodes
            .into_iter()
            .map(|n| {
                let t = n.s.lock().used;
                (t, n)
            })
            .collect();
        v.sort_by_key(|x| x.0);
        for (_, n) in &v {
            if used <= goal {
                return;
            }
            let mut g = self.nodes.lock();
            let mut s = n.s.lock();
            if s.deleted || s.dirty() || n.opens.load(SeqCst) > 0 {
                continue;
            }
            used = used.saturating_sub(s.valid.total());
            s.discard();
            g.remove(&s.path);
        }
        // Zostały otwarte duże pliki (np. film): zwalniamy fragmenty daleko od miejsca odczytu.
        for (_, n) in &v {
            if used <= goal {
                return;
            }
            let mut s = n.s.lock();
            if s.deleted || s.dirty() {
                continue;
            }
            let Some(f) = s.file.clone() else { continue };
            let pos = if s.seq_end == u64::MAX { 0 } else { s.seq_end };
            let (lo, hi) = (pos.saturating_sub(64 << 20), pos + (64 << 20));
            let all: Vec<_> = s.valid.iter().collect();
            for (a, b) in all {
                for (a, b) in [(a, b.min(lo)), (a.max(hi), b)] {
                    if a < b && local::punch(&f, a, b) {
                        s.valid.remove(a, b);
                        used = used.saturating_sub(b - a);
                    }
                }
            }
            s.unsaved = true;
        }
    }
}

impl super::node::St {
    /// Czy mamy lokalnie całą treść.
    fn complete(&self) -> bool {
        self.valid.covers(0, self.rlen)
    }
}

async fn wait_all(w: Vec<Wait>) -> Result<()> {
    for mut r in w {
        let x = r.wait_for(|x| x.is_some()).await.map_err(|_| Error::Net("pobieranie przerwane".into()))?;
        if let Some(Err(e)) = &*x {
            return Err(e.clone());
        }
    }
    Ok(())
}
fn conflict_name(p: &str) -> String {
    let n = name(p);
    let (stem, ext) = n.rfind('.').filter(|i| *i > 0).map_or((n, ""), |i| (&n[..i], &n[i..]));
    join(parent(p), &format!("{stem} (konflikt xDrives {}){ext}", to_unix(now())))
}
