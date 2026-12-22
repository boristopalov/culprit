//! Last known on-disk size of every file, keyed by inode.
//!
//! Needed because the kernel reports *that* a file changed or was deleted but
//! not how big it used to be. A Mac has millions of files, so the bulk lives in
//! a sorted memory-mapped file (12 bytes per file, evictable by the OS) and only
//! recent changes are held on the heap.

use anyhow::Result;
use memmap2::Mmap;
use rustc_hash::FxHashMap;
use std::{fs::File, io::{BufWriter, Write}, path::PathBuf};

const BLOCK: u64 = 4096;
const CLONED: u32 = 1 << 31;
const GONE: u32 = u32::MAX;
const MERGE_AT: usize = 1 << 18;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub bytes: u64,
    /// Shares its blocks with another file, so deleting it frees nothing.
    pub cloned: bool,
}

impl Size {
    fn pack(self) -> u32 {
        let blocks = self.bytes.div_ceil(BLOCK).min((CLONED - 2) as u64) as u32;
        blocks | if self.cloned { CLONED } else { 0 }
    }
    fn unpack(v: u32) -> Self {
        Self { bytes: (v & !CLONED) as u64 * BLOCK, cloned: v & CLONED != 0 }
    }
}

pub struct SizeIndex {
    file: PathBuf,
    base: Option<Mmap>,
    len: usize,
    recent: FxHashMap<u64, u32>,
}

impl SizeIndex {
    pub fn new(file: PathBuf) -> Self {
        Self { file, base: None, len: 0, recent: FxHashMap::default() }
    }

    fn inos(&self) -> &[u64] {
        match &self.base {
            // SAFETY: the map is page aligned and holds len u64s followed by len u32s.
            Some(m) => unsafe { std::slice::from_raw_parts(m.as_ptr().cast(), self.len) },
            None => &[],
        }
    }
    fn sizes(&self) -> &[u32] {
        match &self.base {
            // SAFETY: as above; the offset is a multiple of 8.
            Some(m) => unsafe { std::slice::from_raw_parts(m.as_ptr().add(self.len * 8).cast(), self.len) },
            None => &[],
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0 && self.recent.is_empty()
    }

    pub fn get(&self, ino: u64) -> Option<Size> {
        let v = match self.recent.get(&ino) {
            Some(v) => *v,
            None => self.sizes()[self.inos().binary_search(&ino).ok()?],
        };
        (v != GONE).then(|| Size::unpack(v))
    }

    pub fn set(&mut self, ino: u64, size: Size) {
        self.recent.insert(ino, size.pack());
    }

    pub fn remove(&mut self, ino: u64) -> Option<Size> {
        let old = self.get(ino);
        self.recent.insert(ino, GONE);
        old
    }

    /// Installs the result of a full scan. Anything already in `recent` was seen
    /// while scanning and is newer, so it keeps precedence.
    pub fn install_scan(&mut self, mut found: Vec<(u64, u32)>) -> Result<()> {
        found.sort_unstable_by_key(|e| e.0);
        found.dedup_by_key(|e| e.0); // hard links
        self.write_base(found.len(), || found.iter().copied())
    }

    pub fn pack(bytes: u64) -> u32 {
        Size { bytes, cloned: false }.pack()
    }

    /// Folds recent changes into the mapped file once there are many.
    pub fn maintain(&mut self) -> Result<()> {
        if self.base.is_none() || self.recent.len() < MERGE_AT {
            return Ok(());
        }
        let mut new: Vec<_> = self.recent.iter().map(|(k, v)| (*k, *v)).collect();
        new.sort_unstable_by_key(|e| e.0);
        let old = self.base.take();
        let len = self.len;
        let map = old.as_ref().expect("checked above");
        // SAFETY: same layout as inos()/sizes().
        let (inos, sizes) = unsafe {
            (
                std::slice::from_raw_parts(map.as_ptr().cast::<u64>(), len),
                std::slice::from_raw_parts(map.as_ptr().add(len * 8).cast::<u32>(), len),
            )
        };
        let merged = || Merge { inos, sizes, new: &new }.filter(|e| e.1 != GONE);
        let count = merged().count();
        if let Err(e) = self.write_base(count, merged) {
            self.base = old;
            self.len = len;
            return Err(e);
        }
        self.recent = FxHashMap::default();
        Ok(())
    }

    fn write_base<I: Iterator<Item = (u64, u32)>>(&mut self, len: usize, it: impl Fn() -> I) -> Result<()> {
        let tmp = self.file.with_extension("tmp");
        let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
        for (ino, _) in it() {
            w.write_all(&ino.to_ne_bytes())?;
        }
        for (_, size) in it() {
            w.write_all(&size.to_ne_bytes())?;
        }
        w.into_inner().map_err(|e| e.into_error())?;
        std::fs::rename(&tmp, &self.file)?;
        // SAFETY: the file is private to the recorder and only ever replaced by rename.
        self.base = if len == 0 { None } else { Some(unsafe { Mmap::map(&File::open(&self.file)?)? }) };
        self.len = len;
        Ok(())
    }
}

struct Merge<'a> {
    inos: &'a [u64],
    sizes: &'a [u32],
    new: &'a [(u64, u32)],
}

impl Iterator for Merge<'_> {
    type Item = (u64, u32);
    fn next(&mut self) -> Option<(u64, u32)> {
        let old = self.inos.first().copied();
        if let Some(&n) = self.new.first()
            && old.is_none_or(|o| n.0 <= o)
        {
            self.new = &self.new[1..];
            if old == Some(n.0) {
                self.inos = &self.inos[1..];
                self.sizes = &self.sizes[1..];
            }
            return Some(n);
        }
        let e = (old?, self.sizes[0]);
        self.inos = &self.inos[1..];
        self.sizes = &self.sizes[1..];
        Some(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(bytes: u64) -> Size {
        Size { bytes, cloned: false }
    }

    #[test]
    fn scan_recent_and_merge_agree() {
        let dir = std::env::temp_dir().join(format!("culprit-index-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut ix = SizeIndex::new(dir.join("sizes"));
        // Seen while the scan was still running: must win over scan results.
        ix.set(5, size(8192));
        ix.remove(6);
        ix.install_scan((1..=1000).rev().map(|i| (i, 1)).chain([(3, 1)]).collect()).unwrap();
        assert_eq!(ix.len(), 1000);
        assert_eq!(ix.get(5), Some(size(8192)));
        assert_eq!(ix.get(6), None);
        assert_eq!(ix.get(7), Some(size(4096)));
        assert_eq!(ix.get(5000), None);

        for i in 0..MERGE_AT as u64 {
            ix.set(10_000 + i * 2, size(i * 4096));
        }
        ix.set(9, Size { bytes: 4096, cloned: true });
        ix.maintain().unwrap();
        assert!(ix.recent.is_empty());
        assert_eq!(ix.len(), 999 + MERGE_AT);
        assert_eq!(ix.get(5), Some(size(8192)));
        assert_eq!(ix.get(6), None);
        assert_eq!(ix.get(9), Some(Size { bytes: 4096, cloned: true }));
        assert_eq!(ix.get(10_002), Some(size(4096)));
        assert_eq!(ix.get(10_003), None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
