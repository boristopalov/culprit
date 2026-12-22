//! Synthetic history, for trying the app without installing the recorder.

use crate::{
    fold::{Delta, Growth},
    store::{Batch, ProcInfo, Writer},
    time::now,
};
use anyhow::Result;
use std::path::Path;

struct Rng(u64);
impl Rng {
    fn unit(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// name, path, MB per active minute, chance of being active, share that stays on disk
const PROCS: [(&str, &str, f64, f64, f64); 12] = [
    ("Docker", "/Applications/Docker.app", 260.0, 0.22, 0.05),
    ("Xcode", "/Applications/Xcode.app", 420.0, 0.10, 0.06),
    ("rustc", "/Users/sam/.rustup/toolchains/stable-aarch64-apple-darwin/bin/rustc", 380.0, 0.12, 0.09),
    ("Google Chrome", "/Applications/Google Chrome.app", 18.0, 0.8, 0.02),
    ("Slack", "/Applications/Slack.app", 6.0, 0.6, 0.03),
    ("postgres", "/opt/homebrew/opt/postgresql@17/bin/postgres", 95.0, 0.5, 0.0),
    ("Spotify", "/Applications/Spotify.app", 22.0, 0.3, 0.04),
    ("mds_stores", "/System/Library/Frameworks/CoreServices.framework/Support/mds_stores", 40.0, 0.35, 0.0),
    ("kernel_task", "kernel_task", 30.0, 0.7, 0.0),
    ("node", "/opt/homebrew/bin/node", 55.0, 0.15, 0.2),
    ("photoanalysisd", "/System/Library/PrivateFrameworks/PhotoAnalysis.framework/photoanalysisd", 25.0, 0.1, 0.05),
    ("zsh", "/bin/zsh", 0.4, 0.2, 0.1),
];

const PATHS: [(usize, &[&str]); 12] = [
    (0, &["/Users/sam/Library/Containers/com.docker.docker/Data/vms/0/data/Docker.raw"]),
    (1, &["/Users/sam/Library/Developer/Xcode/DerivedData/Atlas-bqzk/Build", "/Users/sam/Library/Developer/Xcode/DerivedData/Atlas-bqzk/Index.noindex", "/Users/sam/Library/Developer/CoreSimulator/Devices"]),
    (2, &["/Users/sam/src/engine/target/debug/deps", "/Users/sam/src/engine/target/debug/incremental", "/Users/sam/src/engine/target/release/deps"]),
    (3, &["/Users/sam/Library/Caches/Google/Chrome/Default/Cache", "/Users/sam/Downloads", "/Users/sam/Library/Application Support/Google/Chrome/Default"]),
    (4, &["/Users/sam/Library/Application Support/Slack/Cache", "/Users/sam/Library/Application Support/Slack/logs"]),
    (5, &["/opt/homebrew/var/postgresql@17/base", "/opt/homebrew/var/postgresql@17/pg_wal"]),
    (6, &["/Users/sam/Library/Caches/com.spotify.client/Data"]),
    (7, &["/System/Volumes/Data/.Spotlight-V100"]),
    (8, &["/System/Volumes/VM"]),
    (9, &["/Users/sam/src/dashboard/node_modules", "/Users/sam/.npm/_cacache"]),
    (10, &["/Users/sam/Pictures/Photos Library.photoslibrary/private"]),
    (11, &["/Users/sam/.zsh_history"]),
];

pub fn write(file: &Path) -> Result<()> {
    if file.exists() {
        std::fs::remove_file(file)?;
    }
    let mut w = Writer::open(file)?;
    let procs: Vec<ProcInfo> = PROCS
        .iter()
        .enumerate()
        .map(|(i, p)| ProcInfo { path: p.1.into(), name: p.0.into(), pid: 400 + 137 * i as i32 })
        .collect();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let end = now().div_euclid(60) * 60;
    let mut free = 178e9;
    let mut ts = end - 29 * 86400;
    let mut on = [false; PROCS.len()];
    while ts <= end {
        // Hours before the last two days, minutes after: what rollup leaves.
        let step = if ts < end - 47 * 3600 { 3600 } else { 60 };
        let mins = step as f64 / 60.0;
        let hour = crate::time::local(ts).hour;
        let awake = if (9..23).contains(&hour) { 1.0 } else { 0.06 };
        let mut writes = rustc_hash::FxHashMap::default();
        let mut growth = Growth::default();
        for (i, p) in PROCS.iter().enumerate() {
            // Activity comes in stretches, not as minute-by-minute noise.
            if rng.unit() < if step == 60 { 0.08 } else { 0.7 } {
                on[i] = rng.unit() < p.3 * awake;
            }
            if !on[i] {
                continue;
            }
            let mb = p.2 * mins * (0.3 + 1.4 * rng.unit()) * if step == 60 { 1.0 } else { 0.35 };
            writes.insert(i as u32, (mb * 1e6) as u64);
            let paths = PATHS[i].1;
            for (k, path) in paths.iter().enumerate() {
                let share = 1.0 / (k + 1) as f64 / 1.8;
                let d = growth.entry((i as u32, crate::fsevents::strip_data_volume(path).into())).or_default();
                d.record((mb * 1e6 * p.4 * share) as i64);
                d.changes += 1 + (mb * 0.4) as i64;
            }
        }
        // Someone cleans up every eight days or so.
        if ts.rem_euclid(8 * 86400) < step {
            growth.insert(
                (11, "/Users/sam/src/engine/target/debug/incremental".into()),
                Delta { grew: 0, shrunk: 31_000_000_000, changes: 0 },
            );
        }
        if end - ts == 5 * 3600 {
            growth.insert(
                (0, "/Users/sam/Library/Containers/com.docker.docker/Data/vms/0/data/Docker.raw".into()),
                Delta { grew: 19_400_000_000, shrunk: 0, changes: 40 },
            );
            *writes.entry(0).or_default() += 21_000_000_000;
        }
        free -= growth.values().map(|d| d.net() as f64).sum::<f64>();
        free = free.clamp(9e9, 400e9);
        let device = (writes.values().sum::<u64>() as f64 * 1.07) as u64;
        let b = Batch { ts, procs: &procs, writes, growth, free: free as u64, total: 494_384_795_648, device: Some(device) };
        w.commit(&b, &[])?;
        ts += step;
    }
    for (k, v) in [("updated", now()), ("indexed_files", 2_184_332), ("scan_done", 1), ("unreadable_folders", 0)] {
        w.set_meta(k, v)?;
    }
    Ok(())
}
