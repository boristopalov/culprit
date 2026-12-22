//! Keeps history small: changes too minor to matter on their own are summed
//! into their parent folder, so nothing is lost from the totals.

use rustc_hash::FxHashMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Delta {
    pub grew: i64,
    pub shrunk: i64,
    pub changes: i64,
}

impl Delta {
    pub fn net(&self) -> i64 {
        self.grew - self.shrunk
    }
    pub fn add(&mut self, o: Delta) {
        self.grew += o.grew;
        self.shrunk += o.shrunk;
        self.changes += o.changes;
    }
    pub fn record(&mut self, by: i64) {
        if by >= 0 { self.grew += by } else { self.shrunk -= by }
    }
}

pub type Growth = FxHashMap<(u32, Box<str>), Delta>;

/// Folders this shallow ("/Users/me") are never folded further.
const KEEP_DEPTH: usize = 2;

pub fn fold(rows: Growth, min_bytes: i64, min_changes: i64) -> Growth {
    let depth = |p: &str| p.bytes().filter(|b| *b == b'/').count();
    let mut levels: Vec<Growth> = Vec::new();
    for ((proc, path), d) in rows {
        let l = depth(&path);
        if levels.len() <= l {
            levels.resize_with(l + 1, Default::default);
        }
        levels[l].entry((proc, path)).or_default().add(d);
    }
    let mut out = Growth::default();
    while let Some(level) = levels.pop() {
        let l = levels.len();
        for ((proc, path), d) in level {
            if d == Delta::default() {
                continue;
            }
            let small = d.grew + d.shrunk < min_bytes && d.changes < min_changes;
            match path.rfind('/') {
                Some(cut) if small && l > KEEP_DEPTH => {
                    levels[l - 1].entry((proc, path[..cut].into())).or_default().add(d);
                }
                _ => {
                    out.insert((proc, path), d);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_changes_roll_up_and_totals_hold() {
        let mut g = Growth::default();
        for i in 0..100 {
            g.insert((1, format!("/Users/me/cache/a/{i}").into()), Delta { grew: 10, shrunk: 0, changes: 1 });
        }
        g.insert((1, "/Users/me/big.iso".into()), Delta { grew: 5000, shrunk: 0, changes: 1 });
        g.insert((2, "/Users/me/deep/er/x".into()), Delta { grew: 1, shrunk: 2, changes: 1 });
        let f = fold(g, 1000, 1_000_000);
        assert_eq!(f[&(1, "/Users/me/cache/a".into())].grew, 1000);
        assert_eq!(f[&(1, "/Users/me/big.iso".into())].grew, 5000);
        assert_eq!(f[&(2, "/Users/me".into())], Delta { grew: 1, shrunk: 2, changes: 1 });
        assert_eq!(f.len(), 3);
    }
}
