//! Sprawdzanie, czy na GitHubie jest nowsza wersja programu.
use crate::{net, Error, Result};

type Version = [u64; 3];

/// „v2.1.0” → [2, 1, 0]; cokolwiek innego → None.
fn parse(s: &str) -> Option<Version> {
    let s = s.strip_prefix('v').unwrap_or(s);
    let v: Vec<u64> = s.split('.').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    v.try_into().ok()
}
/// Numer wersji `tag`, jeśli jest nowsza niż `now`.
fn newer(tag: &str, now: &str) -> Option<String> {
    let (a, b) = (parse(tag)?, parse(now)?);
    (a > b).then(|| format!("{}.{}.{}", a[0], a[1], a[2]))
}
/// Strona z plikami tej wersji.
pub fn page(version: &str) -> String {
    format!("https://github.com/ItsSKYT/xDrives/releases/tag/v{version}")
}
/// Najnowsza wydana wersja, jeśli jest nowsza od tej.
pub async fn check() -> Result<Option<String>> {
    let r = net::http(false)?.get("https://api.github.com/repos/ItsSKYT/xDrives/releases/latest").send().await?;
    let body = net::check(r).await?.bytes().await?;
    let v: serde_json::Value = serde_json::from_slice(&body).map_err(|e| Error::Other(e.to_string()))?;
    Ok(v["tag_name"].as_str().and_then(|t| newer(t, env!("CARGO_PKG_VERSION"))))
}

#[cfg(test)]
mod tests {
    use super::newer;

    #[test]
    fn compares_versions() {
        assert_eq!(newer("v2.1.0", "2.0.0").as_deref(), Some("2.1.0"));
        assert_eq!(newer("v2.0.10", "2.0.9").as_deref(), Some("2.0.10"));
        assert_eq!(newer("v2.0.0", "2.0.0"), None);
        assert_eq!(newer("v1.9.9", "2.0.0"), None);
        assert_eq!(newer("v2.1.0-beta", "2.0.0"), None);
        assert_eq!(newer("nightly", "2.0.0"), None);
    }
}
