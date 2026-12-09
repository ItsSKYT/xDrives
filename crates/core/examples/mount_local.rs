//! Montuje katalog lokalny (z opcjonalnym opóźnieniem) jako dysk: do testów i pomiarów.
//! mount_local <katalog> <litera> <opóźnienie ms> <sekundy> [norange]
use std::time::Duration;
use xdrives_core::{backend::local::LocalBackend, mount, vfs};

#[tokio::main]
async fn main() {
    let lvl = if std::env::var("XD_DEBUG").is_ok() { tracing::Level::TRACE } else { tracing::Level::WARN };
    tracing_subscriber::fmt().with_max_level(lvl).with_ansi(false).init();
    mount::clean_stale();
    let a: Vec<String> = std::env::args().collect();
    let l = a[2].chars().next().unwrap();
    let be: std::sync::Arc<dyn xdrives_core::backend::Backend> = if a[1].ends_with(".json") {
        // Zamiast katalogu: plik {"connection": ..., "secrets": ...}
        let j: serde_json::Value = serde_json::from_slice(&std::fs::read(&a[1]).unwrap()).unwrap();
        let hosts = xdrives_core::backend::ssh::HostKeys::load(std::path::Path::new(&a[1]).with_extension("hosts"));
        let ctx = xdrives_core::backend::Ctx { hosts: hosts.into(), on_tokens: std::sync::Arc::new(|_| {}) };
        let (c, s) = (j["connection"].clone(), j["secrets"].clone());
        xdrives_core::backend::make(&serde_json::from_value(c).unwrap(), serde_json::from_value(s).unwrap(), ctx).unwrap()
    } else {
        let lag = Duration::from_millis(a[3].parse().unwrap());
        std::sync::Arc::new(LocalBackend::new(a[1].clone().into(), lag, a.get(5).is_none()))
    };
    let vol = vfs::Volume::open(
        be,
        vfs::Options { cache_dir: std::path::Path::new(&a[1]).with_extension("cache"), cache_limit: 4 << 30, readonly: false, exact: cfg!(target_os = "linux") },
    )
    .await
    .unwrap();
    let t = std::time::Instant::now();
    let host = mount::Host::default();
    let mut c = xdrives_core::config::Connection::new(xdrives_core::config::Protocol::Sftp);
    c.name = "test".into();
    let h = match host.attach(Some(l), "test", &c, "", Some(vol.clone())).await {
        Ok(h) => h,
        Err(e) => {
            println!("BŁĄD: {e}");
            std::process::exit(1)
        }
    };
    println!("zamontowano {} w {:?}", h.place(), t.elapsed());
    tokio::time::sleep(Duration::from_secs(a[4].parse().unwrap())).await;
    host.detach(&h).await;
    println!("w kolejce po zapisie: {}", vol.flush_all(Duration::from_secs(30)).await);
    host.release(&h);
    vol.stop().await;
}
