//! Folder tree built from flat growth rows.

use crate::fold::Delta;
use rustc_hash::FxHashMap;

#[derive(Clone, Debug)]
pub struct Node {
    /// Path segment, or several joined ones when a chain was compacted.
    pub name: String,
    pub path: String,
    pub total: Delta,
    /// Sorted by how much they matter, largest first.
    pub children: Vec<usize>,
    /// True when changes were recorded against this path itself.
    own: bool,
}

pub struct Tree {
    pub nodes: Vec<Node>,
}

pub const ROOT: usize = 0;

/// Ranking weight: the size of the net change, then activity.
fn weight(d: &Delta) -> (i64, i64) {
    (d.net().abs(), d.changes)
}

impl Tree {
    pub fn build<'a>(rows: impl Iterator<Item = (&'a str, Delta)>) -> Self {
        let node = |name: &str, path: &str| Node {
            name: name.into(),
            path: path.into(),
            total: Delta::default(),
            children: vec![],
            own: false,
        };
        let mut nodes = vec![node("/", "/")];
        let mut seen: FxHashMap<&str, usize> = Default::default();
        for (path, d) in rows {
            nodes[ROOT].total.add(d);
            let mut at = ROOT;
            let mut start = 1;
            while start < path.len() {
                let end = path[start..].find('/').map_or(path.len(), |i| start + i);
                let prefix = &path[..end];
                at = *seen.entry(prefix).or_insert_with(|| {
                    nodes.push(node(&path[start..end], prefix));
                    let id = nodes.len() - 1;
                    nodes[at].children.push(id);
                    id
                });
                nodes[at].total.add(d);
                start = end + 1;
            }
            nodes[at].own = true;
        }
        let mut t = Self { nodes };
        for i in 0..t.nodes.len() {
            t.compact(i);
        }
        for i in 0..t.nodes.len() {
            let mut c = std::mem::take(&mut t.nodes[i].children);
            c.sort_by(|a, b| {
                let (a, b) = (&t.nodes[*a], &t.nodes[*b]);
                weight(&b.total).cmp(&weight(&a.total)).then_with(|| a.name.cmp(&b.name))
            });
            t.nodes[i].children = c;
        }
        t
    }

    /// Merges a folder with its only child: "a" > "b" > "c" becomes "a/b/c".
    fn compact(&mut self, i: usize) {
        while i != ROOT && self.nodes[i].children.len() == 1 && !self.nodes[i].own {
            let c = self.nodes[i].children[0];
            let child = std::mem::replace(
                &mut self.nodes[c],
                Node { name: String::new(), path: String::new(), total: Delta::default(), children: vec![], own: true },
            );
            let n = &mut self.nodes[i];
            n.name = format!("{}/{}", n.name, child.name);
            n.path = child.path;
            n.children = child.children;
            n.own = child.own;
        }
    }

    /// The folders worth naming: walks down while a few children explain most of
    /// a folder's growth, so the answer is "~/Library/Caches/x", not "/Users".
    pub fn hotspots(&self, limit: usize) -> Vec<&Node> {
        let total: i64 = self.nodes[ROOT].children.iter().map(|c| self.nodes[*c].total.net().abs()).sum();
        let min = (total / 50).max(1);
        let mut out = Vec::new();
        self.descend(ROOT, min, &mut out);
        out.sort_by_key(|n| std::cmp::Reverse(weight(&n.total)));
        out.truncate(limit);
        out
    }

    fn descend<'a>(&'a self, i: usize, min: i64, out: &mut Vec<&'a Node>) {
        let n = &self.nodes[i];
        let big: Vec<usize> =
            n.children.iter().copied().filter(|c| self.nodes[*c].total.net().abs() >= min).collect();
        let explained: i64 = big.iter().map(|c| self.nodes[*c].total.net()).sum();
        let rest = (n.total.net() - explained).abs();
        // Many mid-sized children read better as one folder than as a long list.
        if i == ROOT || (!big.is_empty() && big.len() <= 4 && rest * 5 <= n.total.net().abs()) {
            for c in big {
                self.descend(c, min, out);
            }
        } else if n.total.net().abs() >= min {
            out.push(n);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(rows: &[(&str, i64)]) -> Tree {
        Tree::build(rows.iter().map(|(p, n)| {
            let mut d = Delta::default();
            d.record(*n);
            (*p, d)
        }))
    }

    #[test]
    fn compacts_chains_and_sorts() {
        let t = build(&[("/Users/me/a/x", 5), ("/Users/me/b", 50), ("/private/var/log", -7)]);
        let root = &t.nodes[ROOT];
        assert_eq!(root.total.net(), 48);
        let first = &t.nodes[root.children[0]];
        assert_eq!((first.name.as_str(), first.path.as_str()), ("Users/me", "/Users/me"));
        assert_eq!(t.nodes[first.children[0]].name, "b");
        assert_eq!(t.nodes[first.children[1]].name, "a/x");
        assert_eq!(t.nodes[root.children[1]].name, "private/var/log");
    }

    #[test]
    fn a_folder_with_its_own_row_is_not_merged_away() {
        let t = build(&[("/a/b", 5), ("/a/b/c", 6)]);
        let b = &t.nodes[t.nodes[ROOT].children[0]];
        assert_eq!((b.path.as_str(), b.total.net(), b.children.len()), ("/a/b", 11, 1));
    }

    #[test]
    fn hotspots_name_the_useful_level() {
        let mut rows = vec![("/Users/me/Library/Docker/raw".to_string(), 1000), ("/Users/me/x".into(), 3)];
        rows.extend((0..40).map(|i| (format!("/Users/me/Dev/target/{i}"), 25)));
        let rows: Vec<_> = rows.iter().map(|(p, n)| (p.as_str(), *n)).collect();
        let t = build(&rows);
        let hot: Vec<_> = t.hotspots(5).iter().map(|n| n.path.clone()).collect();
        assert_eq!(hot.len(), 2);
        assert!(hot.contains(&"/Users/me/Library/Docker/raw".to_string()));
        assert!(hot.contains(&"/Users/me/Dev/target".to_string()));
    }
}
