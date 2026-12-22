//! Hot-path timings: `cargo run --release -p culprit-core --example bench`
use culprit_core::{fsevents as fse, index::{Size, SizeIndex}, store::Reader, time::Range, tracker::{Fs, Tracker}};
use std::{hint::black_box, time::Instant};

struct Instantly;
impl Fs for Instantly {
    fn stat(&self, _: &str) -> Option<(u64, u64)> {
        Some((1, 4096))
    }
    fn tree_size(&self, _: &str) -> Option<u64> {
        Some(0)
    }
}

fn time<R>(what: &str, n: usize, f: impl FnOnce() -> R) -> R {
    let t = Instant::now();
    let r = black_box(f());
    let d = t.elapsed();
    println!("{what:<44} {:>9.2} ms  {:>7.0} ns/op", d.as_secs_f64() * 1e3, d.as_nanos() as f64 / n as f64);
    r
}

fn main() -> anyhow::Result<()> {
    let dir = std::env::temp_dir().join("culprit-bench");
    std::fs::create_dir_all(&dir)?;
    const N: usize = 3_000_000;
    let mut ix = SizeIndex::new(dir.join("sizes"));
    let scan: Vec<_> = (0..N as u64).map(|i| (i.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 20, 7)).collect();
    let probe: Vec<_> = scan.iter().step_by(3).map(|e| e.0).collect();
    time("index: install 3M scanned files", N, || ix.install_scan(scan))?;
    time("index: 1M lookups", probe.len(), || probe.iter().filter(|i| ix.get(**i).is_some()).count());
    time("index: 262k updates and merge", 1 << 18, || {
        for i in 0..1 << 18 {
            ix.set(i, Size { bytes: 4096, cloned: false });
        }
        ix.maintain()
    })?;

    let mut buf = Vec::new();
    let names: Vec<_> = (0..100_000).map(|i| format!("/Users/me/src/project/target/debug/deps/unit-{i}.o")).collect();
    for (i, n) in names.iter().enumerate() {
        fse::encode(&mut buf, fse::CONTENT_MODIFIED, 9, &[(n, Some(fse::Info { ino: i as u64, dev: 1, mode: 0o100644 }))]);
    }
    let mut t = Tracker::new(1, ix);
    time("events: decode and track 100k", names.len(), || fse::decode(&buf).for_each(|e| t.on_event(&e, 0, &Instantly)));

    let db = dir.join("demo.db");
    culprit_core::demo::write(&db)?;
    let r = Reader::open(&db)?;
    let s = time("query: load 30 days", 1, || r.snapshot(Range::last(30 * 86400)))?;
    time("query: build folder tree", 1, || s.tree(None));
    println!("history file: {} KB", std::fs::metadata(&db)?.len() / 1000);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
