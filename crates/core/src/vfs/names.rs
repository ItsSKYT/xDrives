//! Ścieżki oraz znaki, których Windows nie dopuszcza w nazwach.
//! Zamieniane są na zakres prywatny Unicode U+F0xx (ta sama konwencja co w Sambie i WSL).

pub fn parent(p: &str) -> &str {
    p.rfind('/').map_or("", |i| &p[..i])
}
pub fn name(p: &str) -> &str {
    p.rfind('/').map_or(p, |i| &p[i + 1..])
}
pub fn join(d: &str, n: &str) -> String {
    if d.is_empty() {
        n.to_string()
    } else {
        format!("{d}/{n}")
    }
}
/// Czy `p` jest katalogiem `d` albo leży w nim na dowolnej głębokości.
pub fn under(p: &str, d: &str) -> bool {
    d.is_empty() || p == d || (p.starts_with(d) && p.as_bytes().get(d.len()) == Some(&b'/'))
}
fn bad(c: char) -> bool {
    matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || (c as u32) < 32
}
pub fn to_local(n: &str) -> String {
    let last = n.chars().count().saturating_sub(1);
    n.chars()
        .enumerate()
        .map(|(i, c)| {
            if bad(c) || (i == last && (c == '.' || c == ' ')) {
                char::from_u32(0xF000 + c as u32).unwrap_or(c)
            } else {
                c
            }
        })
        .collect()
}
pub fn to_remote(p: &str) -> String {
    p.chars()
        .map(|c| match c as u32 {
            0xF001..=0xF07F => {
                char::from_u32(c as u32 - 0xF000).filter(|&x| bad(x) || x == '.' || x == ' ').unwrap_or(c)
            }
            _ => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        for n in ["a:b?.txt", "koniec.", "spacja ", "zażółć", "normal.txt"] {
            let l = to_local(n);
            assert!(!l.contains(':') && !l.ends_with('.') && !l.ends_with(' '));
            assert_eq!(to_remote(&l), n);
        }
        assert!(under("a/b/c", "a/b") && !under("a/bc", "a/b"));
    }
}
