//! Turns raw file events into "process P made path X grow by N bytes".

use crate::{
    fold::Growth,
    fsevents::{self as fse, Event, Info},
    index::{Size, SizeIndex},
};
use rustc_hash::FxHashMap;

/// The few file system questions attribution depends on.
pub trait Fs {
    /// Inode and allocated bytes of a path, without following symlinks.
    fn stat(&self, path: &str) -> Option<(u64, u64)>;
    /// Allocated bytes of everything below a folder, if it is cheap enough to find out.
    fn tree_size(&self, path: &str) -> Option<u64>;
}

struct Pending {
    path: Box<str>,
    proc: u32,
    changes: i64,
    created: bool,
}

pub struct Tracker {
    dev: i32,
    pub index: SizeIndex,
    pending: FxHashMap<u64, Pending>,
    growth: Growth,
    pub dropped: u64,
}

fn parent(p: &str) -> &str {
    &p[..p.rfind('/').unwrap_or(0)]
}

impl Tracker {
    pub fn new(dev: i32, index: SizeIndex) -> Self {
        Self { dev, index, pending: Default::default(), growth: Default::default(), dropped: 0 }
    }

    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    fn grow(&mut self, proc: u32, path: &str, by: i64) {
        if by != 0 {
            self.growth.entry((proc, path.into())).or_default().record(by);
        }
    }

    pub fn on_event(&mut self, ev: &Event, proc: u32, fs: &impl Fs) {
        if ev.kind == fse::DROPPED {
            self.dropped += 1;
            return;
        }
        if ev.info.dev != self.dev || ev.path.is_empty() {
            return;
        }
        let Info { ino, .. } = ev.info;
        match ev.kind {
            fse::CREATE_FILE | fse::CONTENT_MODIFIED if ev.info.is_file() => {
                let created = ev.kind == fse::CREATE_FILE;
                if created && ev.info.mode & fse::MODE_CLONE != 0 {
                    if let Some((i, bytes)) = fs.stat(ev.path) {
                        self.index.set(i, Size { bytes, cloned: true });
                    }
                    return;
                }
                if created && ev.info.mode & fse::MODE_HLINK != 0 {
                    return; // Another name for data that already exists.
                }
                let changed = !created as i64;
                let p = self.pending.entry(ino).or_insert_with(|| Pending {
                    path: ev.path.into(),
                    proc,
                    changes: 0,
                    created: false,
                });
                p.changes += changed;
                p.created |= created;
                if changed == 1 {
                    p.proc = proc; // Whoever wrote last, not whoever created it.
                    if *p.path != *ev.path {
                        p.path = ev.path.into();
                    }
                }
            }
            fse::DELETE if ev.info.is_file() && !ev.info.still_linked() => self.freed(ino, ev.path, proc),
            fse::RENAME => self.renamed(ev, proc, fs),
            fse::CLONE => {
                if let Some(new) = ev.dest_info.filter(Info::is_file) {
                    let bytes = match self.index.get(ino) {
                        Some(s) => s.bytes,
                        None => ev.dest.and_then(|d| fs.stat(d)).map_or(0, |s| s.1),
                    };
                    self.index.set(new.ino, Size { bytes, cloned: true });
                    self.pending.remove(&new.ino);
                }
            }
            fse::EXCHANGE => {} // Two files swap places on one volume: nothing grew.
            _ => {}
        }
    }

    fn freed(&mut self, ino: u64, path: &str, proc: u32) {
        self.pending.remove(&ino);
        if let Some(old) = self.index.remove(ino)
            && !old.cloned
        {
            self.grow(proc, path, -(old.bytes as i64));
        }
    }

    fn renamed(&mut self, ev: &Event, proc: u32, fs: &impl Fs) {
        let Some(dest) = ev.dest else { return };
        if let Some(old) = ev.dest_info
            && old.ino != ev.info.ino
            && old.is_file()
            && !old.still_linked()
        {
            self.freed(old.ino, dest, proc);
        }
        let moved = parent(ev.path) != parent(dest);
        if ev.info.is_dir() {
            for p in self.pending.values_mut() {
                if let Some(rest) = p.path.strip_prefix(ev.path)
                    && rest.starts_with('/')
                {
                    p.path = format!("{dest}{rest}").into();
                }
            }
            if moved && let Some(bytes) = fs.tree_size(dest) {
                self.grow(proc, ev.path, -(bytes as i64));
                self.grow(proc, dest, bytes as i64);
            }
        } else if ev.info.is_file() {
            if let Some(p) = self.pending.get_mut(&ev.info.ino) {
                p.path = dest.into();
            }
            if moved && let Some(size) = self.index.get(ev.info.ino).filter(|s| !s.cloned) {
                self.grow(proc, ev.path, -(size.bytes as i64));
                self.grow(proc, dest, size.bytes as i64);
            }
        }
    }

    /// Measures files changed since the last call. Waiting a few seconds first
    /// merges repeated writes and lets APFS allocate the blocks.
    pub fn settle(&mut self, fs: &impl Fs) {
        for (ino, p) in std::mem::take(&mut self.pending) {
            // Gone or replaced already; its own event accounts for that.
            let Some((now_ino, bytes)) = fs.stat(&p.path) else { continue };
            if now_ino == ino {
                self.measured(ino, &p.path, bytes, p.proc, p.created, p.changes);
            }
        }
    }

    /// Records the current size of a file some process holds open. Files that are
    /// never closed (logs, disk images) produce no event, so they are polled.
    pub fn observe(&mut self, ino: u64, path: &str, bytes: u64, proc: u32) {
        if !self.pending.contains_key(&ino) {
            self.measured(ino, path, bytes, proc, false, 0);
        }
    }

    fn measured(&mut self, ino: u64, path: &str, bytes: u64, proc: u32, created: bool, changes: i64) {
        let old = self.index.get(ino);
        let new = Size { bytes: bytes.div_ceil(4096) * 4096, cloned: old.is_some_and(|o| o.cloned) };
        if old != Some(new) {
            self.index.set(ino, new);
        }
        // With no earlier size, only a file known to be new counts as growth.
        let before = old.map(|o| o.bytes).or(created.then_some(0));
        let by = before.map_or(0, |b| new.bytes as i64 - b as i64);
        if by != 0 || changes != 0 {
            let d = self.growth.entry((proc, path.into())).or_default();
            d.record(by);
            d.changes += changes;
        }
    }

    pub fn add(&mut self, proc: u32, path: &str, by: i64) {
        self.grow(proc, path, by);
    }

    pub fn take(&mut self) -> Growth {
        std::mem::take(&mut self.growth)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fold::Delta;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Fake(RefCell<BTreeMap<String, (u64, u64)>>);
    impl Fake {
        fn put(&self, p: &str, ino: u64, bytes: u64) {
            self.0.borrow_mut().insert(p.into(), (ino, bytes));
        }
    }
    impl Fs for Fake {
        fn stat(&self, p: &str) -> Option<(u64, u64)> {
            self.0.borrow().get(p).copied()
        }
        fn tree_size(&self, p: &str) -> Option<u64> {
            let pre = format!("{p}/");
            Some(self.0.borrow().iter().filter(|e| e.0.starts_with(&pre)).map(|e| e.1.1).sum())
        }
    }

    const M: u64 = 1 << 20;
    fn file(ino: u64) -> Info {
        Info { ino, dev: 1, mode: 0o100644 }
    }
    fn ev<'a>(kind: i32, path: &'a str, ino: u64) -> Event<'a> {
        Event { kind, path, info: file(ino), ..Default::default() }
    }
    fn tracker() -> Tracker {
        Tracker::new(1, SizeIndex::new("/nonexistent".into()))
    }
    fn net(g: &Growth, proc: u32, path: &str) -> i64 {
        g.get(&(proc, path.into())).map_or(0, Delta::net)
    }

    #[test]
    fn create_rewrite_delete() {
        let (mut t, fs) = (tracker(), Fake::default());
        fs.put("/u/f", 9, 10 * M);
        t.on_event(&ev(fse::CREATE_FILE, "/u/f", 9), 1, &fs);
        t.on_event(&ev(fse::CONTENT_MODIFIED, "/u/f", 9), 2, &fs);
        t.settle(&fs);
        // Rewritten in place: written to, but no growth.
        t.on_event(&ev(fse::CONTENT_MODIFIED, "/u/f", 9), 2, &fs);
        t.settle(&fs);
        let g = t.take();
        assert_eq!(g[&(2, "/u/f".into())], Delta { grew: 10 * M as i64, shrunk: 0, changes: 2 });
        t.on_event(&ev(fse::DELETE, "/u/f", 9), 3, &fs);
        assert_eq!(net(&t.take(), 3, "/u/f"), -(10 * M as i64));
    }

    #[test]
    fn existing_file_with_unknown_size_is_not_blamed() {
        let (mut t, fs) = (tracker(), Fake::default());
        fs.put("/u/vm.img", 5, 50_000 * M);
        t.on_event(&ev(fse::CONTENT_MODIFIED, "/u/vm.img", 5), 1, &fs);
        t.settle(&fs);
        assert_eq!(net(&t.take(), 1, "/u/vm.img"), 0);
        fs.put("/u/vm.img", 5, 50_010 * M);
        t.observe(5, "/u/vm.img", 50_010 * M, 1);
        assert_eq!(net(&t.take(), 1, "/u/vm.img"), 10 * M as i64);
    }

    #[test]
    fn atomic_save_counts_the_replaced_file() {
        let (mut t, fs) = (tracker(), Fake::default());
        t.index.set(1, Size { bytes: 4 * M, cloned: false });
        fs.put("/u/doc.tmp", 2, 5 * M);
        t.on_event(&ev(fse::CREATE_FILE, "/u/doc.tmp", 2), 1, &fs);
        t.on_event(&ev(fse::CONTENT_MODIFIED, "/u/doc.tmp", 2), 1, &fs);
        t.on_event(
            &Event { dest: Some("/u/doc"), dest_info: Some(file(1)), ..ev(fse::RENAME, "/u/doc.tmp", 2) },
            1,
            &fs,
        );
        fs.put("/u/doc", 2, 5 * M);
        t.settle(&fs);
        let g = t.take();
        assert_eq!(net(&g, 1, "/u/doc"), M as i64);
        assert_eq!(g.len(), 1);
    }

    #[test]
    fn moving_a_folder_moves_its_size() {
        let (mut t, fs) = (tracker(), Fake::default());
        fs.put("/u/.Trash/d/a", 2, 3 * M);
        fs.put("/u/.Trash/d/b", 3, 4 * M);
        let dir = Info { ino: 8, dev: 1, mode: 0o040755 };
        t.on_event(
            &Event { kind: fse::RENAME, path: "/u/x/d", info: dir, dest: Some("/u/.Trash/d"), ..Default::default() },
            1,
            &fs,
        );
        let g = t.take();
        assert_eq!(net(&g, 1, "/u/x/d"), -(7 * M as i64));
        assert_eq!(net(&g, 1, "/u/.Trash/d"), 7 * M as i64);
    }

    #[test]
    fn clones_and_hard_links_take_no_space() {
        let (mut t, fs) = (tracker(), Fake::default());
        t.index.set(1, Size { bytes: 4 * M, cloned: false });
        t.on_event(
            &Event { dest: Some("/u/c"), dest_info: Some(file(2)), ..ev(fse::CLONE, "/u/a", 1) },
            1,
            &fs,
        );
        t.on_event(&ev(fse::DELETE, "/u/c", 2), 1, &fs);
        let mut linked = ev(fse::DELETE, "/u/a", 1);
        linked.info.mode |= fse::MODE_HLINK;
        t.on_event(&linked, 1, &fs);
        assert!(t.take().is_empty());
        assert!(t.index.get(1).is_some());
    }

    #[test]
    fn other_volumes_are_ignored() {
        let (mut t, fs) = (tracker(), Fake::default());
        let mut e = ev(fse::CREATE_FILE, "/Volumes/usb/f", 9);
        e.info.dev = 2;
        t.on_event(&e, 1, &fs);
        assert_eq!(t.pending(), 0);
    }
}
