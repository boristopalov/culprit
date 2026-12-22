//! Checks each macOS interface against something it can verify independently.

use super::sys;
use anyhow::{Context, Result, bail, ensure};
use culprit_core::{fsevents as fse, units::bytes};
use std::{
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
    time::{Duration, Instant},
};

const MB: usize = 1 << 20;

fn write_file(path: &Path) -> Result<()> {
    let mut f = File::create(path)?;
    let block: Vec<u8> = (0..MB).map(|i| (i as u32).wrapping_mul(2654435761).to_le_bytes()[3]).collect();
    for _ in 0..16 {
        f.write_all(&block)?;
    }
    f.sync_all()?;
    Ok(())
}

pub fn run() -> Result<()> {
    super::require_root("doctor")?;
    let dir = Path::new("/private/var/tmp").join(format!("culprit-doctor-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let me = std::process::id() as i32;
    let mut failed = 0;
    let mut check = |name: &str, r: Result<String>| match r {
        Ok(d) => println!("  ok    {name}: {d}"),
        Err(e) => {
            failed += 1;
            println!("  FAIL  {name}: {e:#}");
        }
    };

    check("process write counters", (|| {
        let before = sys::usage(me).context("no usage for this process")?.written;
        write_file(&dir.join("a"))?;
        let wrote = sys::usage(me).context("no usage for this process")?.written - before;
        ensure!(wrote >= 16 * MB as u64, "wrote 16 MB but the counter moved by {}", bytes(wrote));
        Ok(format!("wrote {}, counted {}", bytes(16 * MB as u64), bytes(wrote)))
    })());

    check("process list", (|| {
        let mut pids = Vec::new();
        sys::pids(&mut pids);
        ensure!(pids.contains(&me), "this process is missing from {} listed", pids.len());
        ensure!(!sys::exe_path(me).is_empty(), "no path for this process");
        let t = Instant::now();
        let n = pids.iter().filter(|p| sys::usage(**p).is_some()).count();
        Ok(format!("{n} of {} readable in {:.1} ms", pids.len(), t.elapsed().as_secs_f64() * 1e3))
    })());

    check("file events", (|| {
        let mut stream = sys::open_events().context("opening /dev/fsevents")?;
        let file = dir.join("b");
        write_file(&file)?;
        let want = file.to_string_lossy().into_owned();
        let ino = fs::metadata(&file)?.ino();
        let mut buf = vec![0; 512 * 1024];
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(8) {
            if !sys::readable_within(&stream, 500) {
                continue;
            }
            let n = stream.read(&mut buf)?;
            for ev in fse::decode(&buf[..n]) {
                if ev.kind == fse::CONTENT_MODIFIED && ev.path == want {
                    ensure!(ev.pid == me, "event blames pid {} instead of {me}", ev.pid);
                    ensure!(ev.info.ino == ino, "event has the wrong inode");
                    ensure!(ev.info.dev == sys::device_of(sys::DATA_VOLUME)?, "event has the wrong volume");
                    return Ok(format!("arrived after {} ms with the right process", start.elapsed().as_millis()));
                }
            }
        }
        bail!("no event for a file written just now")
    })());

    check("folder scan", (|| {
        fs::create_dir(dir.join("sub"))?;
        write_file(&dir.join("sub/c"))?;
        let mut got = vec![];
        sys::walk(&dir, |ino, n| {
            got.push((ino, n));
            true
        })?;
        let mut want = vec![];
        for f in ["a", "b", "sub/c"] {
            if let Ok(m) = fs::metadata(dir.join(f)) {
                want.push((m.ino(), m.blocks() * 512));
            }
        }
        got.sort();
        want.sort();
        ensure!(got == want, "scan and stat disagree: {got:?} vs {want:?}");
        Ok(format!("{} files match stat", got.len()))
    })());

    check("open files", (|| {
        let f = File::options().append(true).open(dir.join("a"))?;
        let ino = f.metadata()?.ino();
        let mut hit = None;
        sys::writable_files(me, |_, i, path, n| {
            if i == ino {
                hit = Some((path.to_string(), n));
            }
        });
        let (path, n) = hit.context("a file held open for writing was not listed")?;
        Ok(format!("{path} at {}", bytes(n)))
    })());

    check("disk counters", (|| {
        let before = sys::device_bytes_written().context("no internal disk found")?;
        write_file(&dir.join("d"))?;
        let mut moved = 0;
        for _ in 0..20 {
            moved = sys::device_bytes_written().unwrap_or(before).saturating_sub(before);
            if moved >= 16 * MB as u64 {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        ensure!(moved >= 16 * MB as u64, "wrote 16 MB but the disk counted {}", bytes(moved));
        Ok(format!("counted {}", bytes(moved)))
    })());

    check("free space", sys::space(sys::DATA_VOLUME).map_err(Into::into).map(|(f, t)| format!("{} of {}", bytes(f), bytes(t))));

    fs::remove_dir_all(&dir)?;
    if failed > 0 {
        bail!("{failed} checks failed");
    }
    println!("\nAll checks passed.");
    Ok(())
}
