//! The background recorder. One thread blocks on file events, one scans sizes
//! once at startup, and the main thread does everything else.

use super::sys;
use crate::ident::identify;
use anyhow::{Context, Result};
use culprit_core::{
    fold::{Growth, fold},
    fsevents as fse,
    index::SizeIndex,
    store::{Batch, ProcInfo, Writer},
    time::now,
    tracker::Tracker,
};
use rustc_hash::FxHashMap;
use std::{
    io::Read,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel},
    },
    time::{Duration, Instant},
};

const SAMPLE_EVERY: Duration = Duration::from_secs(2);
const SETTLE_EVERY: Duration = Duration::from_secs(6);
const OPEN_FILES_EVERY: Duration = Duration::from_secs(30);
/// Processes writing less than this between checks are not worth inspecting.
const OPEN_FILES_MIN: u64 = 1_000_000;
/// Per minute, smaller changes are summed into their folder.
const MIN_BYTES: i64 = 256_000;
const MIN_CHANGES: i64 = 20;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_term(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

enum Msg {
    Events(Vec<u8>),
    EventsFailed(std::io::Error),
    Scanned(std::io::Result<(Vec<(u64, u32)>, u64)>),
}

struct Proc {
    started: u64,
    written: u64,
    id: u32,
    seen: u32,
    since_check: u64,
}

struct Processes {
    all: FxHashMap<i32, Proc>,
    infos: Vec<ProcInfo>,
    by_path: FxHashMap<String, u32>,
    writes: FxHashMap<u32, u64>,
    boot: u64,
    round: u32,
}

impl Processes {
    fn intern(&mut self, info: ProcInfo) -> u32 {
        if let Some(id) = self.by_path.get(&info.path) {
            self.infos[*id as usize].pid = info.pid;
            return *id;
        }
        let id = self.infos.len() as u32;
        self.by_path.insert(info.path.clone(), id);
        self.infos.push(info);
        id
    }

    fn lookup(&mut self, pid: i32) -> u32 {
        self.intern(identify(&sys::exe_path(pid), &sys::comm(pid), pid))
    }

    /// Accounts for what a process wrote since we last looked at it.
    fn sample(&mut self, pid: i32) -> Option<u32> {
        let Some(u) = sys::usage(pid) else {
            return self.all.get(&pid).map(|p| p.id); // Just exited.
        };
        let round = self.round;
        let known = self.all.get(&pid).filter(|p| p.started == u.started).map(|p| (p.id, p.written));
        let (mut id, before) = match known {
            Some(k) => k,
            // Bytes written before the recorder started are not ours to report.
            None => (self.lookup(pid), if u.started > self.boot { 0 } else { u.written }),
        };
        let wrote = u.written.saturating_sub(before);
        if wrote > 0 && known.is_some() {
            id = self.lookup(pid); // It may have exec'd another program.
        }
        let p = self.all.entry(pid).or_insert(Proc { started: 0, written: 0, id, seen: 0, since_check: 0 });
        *p = Proc { started: u.started, written: u.written, id, seen: round, since_check: p.since_check + wrote };
        if wrote > 0 {
            *self.writes.entry(id).or_default() += wrote;
        }
        Some(id)
    }

    fn sample_all(&mut self, pids: &mut Vec<i32>) {
        self.round = self.round.wrapping_add(1);
        sys::pids(pids);
        for pid in pids.iter() {
            self.sample(*pid);
        }
        // Keep the dead briefly: their last file events may still be queued.
        let round = self.round;
        self.all.retain(|_, p| round.wrapping_sub(p.seen) < 5);
    }
}

fn read_events(tx: SyncSender<Msg>) {
    let run = || -> std::io::Result<()> {
        let mut stream = sys::open_events()?;
        let mut buf = vec![0; 512 * 1024];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => return Err(std::io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => {
                    if tx.send(Msg::Events(buf[..n].to_vec())).is_err() {
                        return Ok(());
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    };
    if let Err(e) = run() {
        let _ = tx.send(Msg::EventsFailed(e));
    }
}

fn scan(tx: SyncSender<Msg>) {
    sys::throttle_this_thread();
    let mut files = Vec::with_capacity(1 << 20);
    let r = sys::walk(Path::new(sys::DATA_VOLUME), |ino, bytes| {
        files.push((ino, SizeIndex::pack(bytes)));
        !STOP.load(Ordering::Relaxed)
    });
    let _ = tx.send(Msg::Scanned(r.map(|unreadable| (files, unreadable))));
}

fn due(at: &mut Instant, every: Duration) -> bool {
    let is = at.elapsed() >= every;
    if is {
        *at = Instant::now();
    }
    is
}

struct Recorder {
    procs: Processes,
    tracker: Tracker,
    db: Writer,
    dev: i32,
    growth: Growth,
    device: Option<u64>,
    swap: u64,
    scan_done: bool,
    unreadable: u64,
}

pub fn run(dir: &Path) -> Result<()> {
    super::require_root("record")?;
    // SAFETY: the handler only stores to an atomic. History holds file names,
    // so nothing here may be readable outside root and the admin group.
    unsafe {
        libc::umask(0o027);
        libc::signal(libc::SIGTERM, on_term as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_term as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
    let db = Writer::open(&dir.join(culprit_core::DB_FILE))?;
    let dev = sys::device_of(sys::DATA_VOLUME)?;
    let (tx, rx) = sync_channel(256);
    // Events first, so changes made while scanning are not missed.
    std::thread::Builder::new().name("events".into()).spawn({
        let tx = tx.clone();
        move || read_events(tx)
    })?;
    std::thread::Builder::new().name("scan".into()).spawn(move || scan(tx))?;

    let mut r = Recorder {
        procs: Processes {
            all: Default::default(),
            infos: vec![],
            by_path: Default::default(),
            writes: Default::default(),
            boot: sys::uptime_ticks(),
            round: 0,
        },
        tracker: Tracker::new(dev, SizeIndex::new(dir.join("sizes"))),
        db,
        dev,
        growth: Default::default(),
        device: sys::device_bytes_written(),
        swap: sys::swap_bytes(),
        scan_done: false,
        unreadable: 0,
    };
    r.main_loop(rx)
}

impl Recorder {
    fn main_loop(&mut self, rx: Receiver<Msg>) -> Result<()> {
        let minute = || now().div_euclid(60) * 60;
        let mut pids = Vec::with_capacity(4096);
        let mut current = minute();
        let (mut sampled, mut settled, mut opened) = (Instant::now(), Instant::now(), Instant::now());
        let mut maintained: Option<Instant> = None;
        self.procs.sample_all(&mut pids);
        while !STOP.load(Ordering::Relaxed) {
            match rx.recv_timeout(SAMPLE_EVERY.saturating_sub(sampled.elapsed())) {
                Ok(Msg::Events(buf)) => self.events(&buf),
                Ok(Msg::EventsFailed(e)) => return Err(e).context("reading /dev/fsevents"),
                Ok(Msg::Scanned(found)) => {
                    let (files, unreadable) = found.context("scanning file sizes")?;
                    self.tracker.index.install_scan(files)?;
                    self.unreadable = unreadable;
                    self.scan_done = true;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => anyhow::bail!("event reader stopped"),
            }
            if due(&mut sampled, SAMPLE_EVERY) {
                self.procs.sample_all(&mut pids);
            }
            if due(&mut settled, SETTLE_EVERY) || self.tracker.pending() > 50_000 {
                self.tracker.settle(&sys::Disk);
            }
            if due(&mut opened, OPEN_FILES_EVERY) {
                self.open_files();
            }
            if minute() != current {
                // A full disk is exactly when this tool matters: keep the data
                // in memory and try again next minute.
                match self.commit(current) {
                    Ok(()) => current = minute(),
                    Err(e) => {
                        eprintln!("{}: could not save history: {e:#}", now());
                        current = minute();
                        continue;
                    }
                }
                if let Err(e) = self.tracker.index.maintain() {
                    eprintln!("{}: could not save the size index: {e:#}", now());
                }
                if maintained.is_none_or(|t| t.elapsed() > Duration::from_secs(3600)) {
                    maintained = Some(Instant::now());
                    if let Err(e) = self.db.maintain(now()) {
                        eprintln!("{}: could not tidy history: {e:#}", now());
                    }
                }
            }
        }
        self.procs.sample_all(&mut pids);
        self.tracker.settle(&sys::Disk);
        self.commit(current)
    }

    fn events(&mut self, buf: &[u8]) {
        let mut ids: FxHashMap<i32, u32> = Default::default();
        for ev in fse::decode(buf) {
            if ev.kind != fse::DROPPED && ev.info.dev != self.dev {
                continue;
            }
            let procs = &mut self.procs;
            let id = *ids.entry(ev.pid).or_insert_with(|| {
                procs.sample(ev.pid).unwrap_or_else(|| {
                    procs.intern(ProcInfo {
                        path: "exited before it could be identified".into(),
                        name: "Short-lived processes".into(),
                        pid: 0,
                    })
                })
            });
            self.tracker.on_event(&ev, id, &sys::Disk);
        }
    }

    /// Measures files that busy processes keep open and so never report closed.
    fn open_files(&mut self) {
        let (dev, tracker) = (self.dev, &mut self.tracker);
        for (pid, p) in &mut self.procs.all {
            if std::mem::take(&mut p.since_check) >= OPEN_FILES_MIN {
                sys::writable_files(*pid, |d, ino, path, bytes| {
                    if d == dev {
                        tracker.observe(ino, fse::strip_data_volume(path), bytes, p.id);
                    }
                });
            }
        }
    }

    fn commit(&mut self, ts: i64) -> Result<()> {
        let swap = sys::swap_bytes();
        if swap != self.swap {
            let kernel = self.procs.lookup(0);
            self.tracker.add(kernel, sys::VM_VOLUME, swap as i64 - self.swap as i64);
            self.swap = swap;
        }
        for (k, d) in fold(self.tracker.take(), MIN_BYTES, MIN_CHANGES) {
            self.growth.entry(k).or_default().add(d);
        }
        if self.growth.len() > 20_000 {
            // Only after many failed saves: trade detail for bounded memory.
            self.growth = fold(std::mem::take(&mut self.growth), 50_000_000, i64::MAX);
        }
        let device = sys::device_bytes_written();
        let (free, total) = sys::space(sys::DATA_VOLUME)?;
        let mut batch = Batch {
            ts,
            procs: &self.procs.infos,
            writes: std::mem::take(&mut self.procs.writes),
            growth: std::mem::take(&mut self.growth),
            free,
            total,
            device: device.zip(self.device).map(|(now, before)| now.saturating_sub(before)),
        };
        let saved = self.db.commit(
            &batch,
            &[
                ("updated", now()),
                ("indexed_files", self.tracker.index.len() as i64),
                ("scan_done", self.scan_done as i64),
                ("unreadable_folders", self.unreadable as i64),
                ("dropped", self.tracker.dropped as i64),
            ],
        );
        match saved {
            Ok(()) => self.device = device.or(self.device),
            Err(_) => {
                self.growth = std::mem::take(&mut batch.growth);
                self.procs.writes = std::mem::take(&mut batch.writes);
            }
        }
        saved
    }
}
