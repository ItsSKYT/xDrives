use std::collections::BTreeMap;

/// Zbiór rozłącznych przedziałów [a, b).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Ranges(BTreeMap<u64, u64>);

impl Ranges {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn clear(&mut self) {
        self.0.clear()
    }
    pub fn total(&self) -> u64 {
        self.0.iter().map(|(a, b)| b - a).sum()
    }
    pub fn iter(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.0.iter().map(|(a, b)| (*a, *b))
    }
    pub fn add(&mut self, mut a: u64, mut b: u64) {
        if a >= b {
            return;
        }
        if let Some((&x, &y)) = self.0.range(..=a).next_back() {
            if y >= b {
                return;
            }
            if y >= a {
                a = x;
            }
        }
        let del: Vec<u64> = self.0.range(a..=b).map(|(x, y)| { b = b.max(*y); *x }).collect();
        for x in del {
            self.0.remove(&x);
        }
        self.0.insert(a, b);
    }
    pub fn remove(&mut self, a: u64, b: u64) {
        if a >= b {
            return;
        }
        let hit: Vec<(u64, u64)> = self.0.range(..b).rev().take_while(|(_, y)| **y > a).map(|(x, y)| (*x, *y)).collect();
        for (x, y) in hit {
            self.0.remove(&x);
            if x < a {
                self.0.insert(x, a);
            }
            if y > b {
                self.0.insert(b, y);
            }
        }
    }
    pub fn clip(&mut self, end: u64) {
        self.remove(end, u64::MAX)
    }
    pub fn merge(&mut self, o: &Ranges) {
        for (a, b) in o.iter() {
            self.add(a, b)
        }
    }
    /// Luki wewnątrz [a, b).
    pub fn gaps(&self, a: u64, b: u64) -> Vec<(u64, u64)> {
        let mut out = vec![];
        let mut p = a;
        if let Some((_, &y)) = self.0.range(..=a).next_back() {
            p = p.max(y);
        }
        for (&x, &y) in self.0.range(a..) {
            if x >= b || p >= b {
                break;
            }
            if x > p {
                out.push((p, x));
            }
            p = p.max(y);
        }
        if p < b {
            out.push((p, b));
        }
        out
    }
    pub fn covers(&self, a: u64, b: u64) -> bool {
        a >= b || self.0.range(..=a).next_back().is_some_and(|(_, &y)| y >= b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::Rng;
    #[test]
    fn matches_bitmap() {
        let mut g = rand::thread_rng();
        for _ in 0..300 {
            let mut r = Ranges::default();
            let mut m = [false; 80];
            for _ in 0..30 {
                let a = g.gen_range(0..80u64);
                let b = g.gen_range(a..=80);
                let on = g.gen_bool(0.6);
                if on { r.add(a, b) } else { r.remove(a, b) }
                m[a as usize..b as usize].fill(on);
                let mut got = [false; 80];
                for (x, y) in r.iter() { got[x as usize..y as usize].fill(true) }
                assert_eq!(got, m);
                let (a, b) = (10, 60);
                let mut gg = [true; 80];
                for (x, y) in r.gaps(a, b) { gg[x as usize..y as usize].fill(false) }
                for i in 10..60 { assert_eq!(gg[i], m[i]) }
                assert_eq!(r.covers(a, b), m[10..60].iter().all(|x| *x));
            }
        }
    }
}
