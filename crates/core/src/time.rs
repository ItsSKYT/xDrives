//! Przeliczanie dat z protokołów na FILETIME i z powrotem.
use crate::backend::{from_unix, to_unix, FileTime};

pub fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}
/// (rok, miesiąc, dzień, godzina, minuta, sekunda)
pub fn civil(unix: i64) -> (i64, i64, i64, i64, i64, i64) {
    let (z, s) = (unix.div_euclid(86_400) + 719_468, unix.rem_euclid(86_400));
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, doy - (153 * mp + 2) / 5 + 1, s / 3600, s / 60 % 60, s % 60)
}
pub fn unix(y: i64, m: i64, d: i64, h: i64, mi: i64, s: i64) -> i64 {
    days(y, m, d) * 86_400 + h * 3600 + mi * 60 + s
}
fn num(s: &str) -> Option<i64> {
    s.parse().ok()
}
/// 2026-12-09T18:20:30.123Z albo z przesunięciem +01:00.
pub fn parse_rfc3339(s: &str) -> Option<FileTime> {
    let g = |a: usize, b: usize| s.get(a..b).and_then(num);
    let t = unix(g(0, 4)?, g(5, 7)?, g(8, 10)?, g(11, 13)?, g(14, 16)?, g(17, 19)?);
    let rest = s.get(19..)?;
    let (frac, zone) = match rest.strip_prefix('.') {
        Some(r) => r.split_at(r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len())),
        None => ("", rest),
    };
    let ns = num(&format!("{frac:0<9}")[..9]).unwrap_or(0) as u32;
    let off = match zone.get(..1) {
        Some(c @ ("+" | "-")) => {
            let o = num(zone.get(1..3)?)? * 3600 + zone.get(zone.len() - 2..).and_then(num).unwrap_or(0) * 60;
            if c == "+" { o } else { -o }
        }
        _ => 0,
    };
    Some(from_unix(t - off, ns))
}
pub fn rfc3339(t: FileTime) -> String {
    let (y, m, d, h, mi, s) = civil(to_unix(t));
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}
pub fn month(s: &str) -> Option<i64> {
    let i = "janfebmaraprmayjunjulaugsepoctnovdec".find(&s.get(..3)?.to_lowercase())?;
    (i % 3 == 0).then_some(i as i64 / 3 + 1)
}
/// Wed, 09 Dec 2026 18:20:30 GMT
pub fn parse_http(s: &str) -> Option<FileTime> {
    let p: Vec<&str> = s.split(|c| c == ' ' || c == '-').filter(|x| !x.is_empty()).collect();
    let (d, m, y) = (num(p.get(1)?)?, month(p.get(2)?)?, num(p.get(3)?)?);
    let t: Vec<i64> = p.get(4)?.split(':').filter_map(num).collect();
    let y = if y < 70 { y + 2000 } else if y < 100 { y + 1900 } else { y };
    Some(from_unix(unix(y, m, d, *t.first()?, *t.get(1)?, *t.get(2)?), 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dates() {
        let t = parse_rfc3339("2026-12-09T18:20:30.5Z").unwrap();
        assert_eq!(to_unix(t), 1_796_840_430);
        assert_eq!(t % 10_000_000, 5_000_000);
        assert_eq!(rfc3339(t), "2026-12-09T18:20:30Z");
        assert_eq!(parse_rfc3339("2026-12-09T19:20:30+01:00").map(to_unix), Some(1_796_840_430));
        assert_eq!(parse_http("Wed, 09 Dec 2026 18:20:30 GMT").map(to_unix), Some(1_796_840_430));
        for u in [0, 951_782_400, 1_709_164_800, 1_796_840_430] {
            let (y, m, d, h, mi, s) = civil(u);
            assert_eq!(unix(y, m, d, h, mi, s), u);
        }
    }
}
