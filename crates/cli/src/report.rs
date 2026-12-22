//! Terminal and JSON output.

use crate::Window;
use anyhow::{Context, Result, bail};
use culprit_core::{
    query::Snapshot,
    store::Reader,
    time::{self, Range, now, parse_duration},
    units::{bytes, signed},
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn load(db: &Path, w: &Window) -> Result<Snapshot> {
    let to = now() - w.until.as_deref().map(parse_duration).transpose()?.unwrap_or(0);
    let range = Range { from: now() - parse_duration(&w.since)?, to };
    if range.is_empty() {
        bail!("--until must be more recent than --since");
    }
    let s = open(db)?.snapshot(range)?;
    if !s.status.recording() {
        eprintln!("Warning: the recorder is not running. Start it with: sudo culprit install");
    }
    Ok(s)
}

fn open(db: &Path) -> Result<Reader> {
    Reader::open(db).context("no history to read (start recording with: sudo culprit install)")
}

fn home_short(p: &str) -> String {
    match std::env::var("HOME") {
        Ok(h) if h.len() > 1 && culprit_core::query::within(p, &h) => format!("~{}", &p[h.len()..]),
        _ => p.into(),
    }
}

/// Right-aligns every column but the last, which is printed as is.
fn table(head: &[&str], rows: &[Vec<String>]) {
    let last = head.len() - 1;
    let width = |i: usize| rows.iter().map(|r| r[i].chars().count()).chain([head[i].len()]).max().unwrap_or(0);
    let widths: Vec<_> = (0..last).map(width).collect();
    let line = |r: &[&str]| {
        let mut s = String::new();
        for (i, w) in widths.iter().enumerate() {
            s += &format!("{:>w$}  ", r[i]);
        }
        println!("{s}{}", r[last]);
    };
    line(head);
    for r in rows {
        line(&r.iter().map(String::as_str).collect::<Vec<_>>());
    }
}

fn proc_rows(s: &Snapshot, grew: bool, folder: Option<&str>, limit: usize) -> Vec<culprit_core::query::ProcRow> {
    let mut rows = s.processes(folder);
    if grew {
        rows.sort_by_key(|r| std::cmp::Reverse((r.delta.net(), r.written)));
    } else {
        rows.sort_by_key(|r| std::cmp::Reverse((r.written, r.delta.net())));
        rows.retain(|r| r.written > 0);
    }
    rows.truncate(limit);
    rows
}

fn proc_json(s: &Snapshot, rows: &[culprit_core::query::ProcRow]) -> Value {
    rows.iter()
        .map(|r| {
            let p = &s.procs[r.proc as usize];
            json!({"name": p.name, "path": p.path, "last_pid": p.pid, "written": r.written,
                   "grew": r.delta.net(), "file_changes": r.delta.changes})
        })
        .collect()
}

fn folder_json(nodes: &[&culprit_core::tree::Node]) -> Value {
    nodes
        .iter()
        .map(|n| json!({"path": n.path, "grew": n.total.net(), "file_changes": n.total.changes}))
        .collect()
}

fn envelope(s: &Snapshot, body: Value) -> Result<()> {
    let mut v = json!({"from": s.range.from, "to": s.range.to, "free": s.free, "total": s.total,
                       "free_change": s.free_change, "written": s.written(),
                       "written_unattributed": s.unattributed, "grew": s.grew(),
                       "recording_since": s.status.since});
    if let (Some(v), Value::Object(b)) = (v.as_object_mut(), body) {
        v.extend(b);
    }
    println!("{}", serde_json::to_string_pretty(&v)?);
    Ok(())
}

pub fn summary(db: &Path, w: &Window) -> Result<()> {
    let s = load(db, w)?;
    let procs = proc_rows(&s, false, None, w.limit);
    let tree = s.tree(None);
    let hot = tree.hotspots(w.limit);
    if w.json {
        return envelope(&s, json!({"processes": proc_json(&s, &procs), "folders": folder_json(&hot)}));
    }
    println!("{}", time::span(s.range));
    println!("Free space  {} of {} ({})", bytes(s.free), bytes(s.total), signed(s.free_change));
    println!("Files grew  {}", signed(s.grew()));
    println!("Written     {}\n", bytes(s.written()));
    print_procs(&s, &procs);
    println!();
    print_folders(&hot);
    Ok(())
}

fn print_procs(s: &Snapshot, rows: &[culprit_core::query::ProcRow]) {
    if rows.is_empty() {
        return println!("No process activity in this period.");
    }
    let rows: Vec<_> = rows
        .iter()
        .map(|r| vec![bytes(r.written), signed(r.delta.net()), s.procs[r.proc as usize].name.clone()])
        .collect();
    table(&["WRITTEN", "GREW", "PROCESS"], &rows);
}

fn print_folders(nodes: &[&culprit_core::tree::Node]) {
    if nodes.is_empty() {
        return println!("No folder grew or shrank noticeably in this period.");
    }
    let rows: Vec<_> = nodes.iter().map(|n| vec![signed(n.total.net()), home_short(&n.path)]).collect();
    table(&["GREW", "FOLDER"], &rows);
}

pub fn top(db: &Path, w: &Window, grew: bool, folder: Option<PathBuf>) -> Result<()> {
    let folder = folder.map(std::path::absolute).transpose()?;
    let folder = folder.as_ref().map(|f| f.to_string_lossy().trim_end_matches('/').to_string());
    let folder = folder.map(|f| if f.is_empty() { "/".into() } else { f });
    let s = load(db, w)?;
    if folder.is_none() {
        let rows = proc_rows(&s, grew, None, w.limit);
        if w.json {
            return envelope(&s, json!({"processes": proc_json(&s, &rows)}));
        }
        print_procs(&s, &rows);
        if s.unattributed > 0 {
            println!("\nThe disk also received {} that macOS does not attribute to a process.", bytes(s.unattributed));
        }
        return Ok(());
    }
    let rows = proc_rows(&s, true, folder.as_deref(), w.limit);
    if w.json {
        return envelope(&s, json!({"folder": folder, "processes": proc_json(&s, &rows)}));
    }
    if rows.is_empty() {
        println!("No recorded changes in that folder in this period.");
        return Ok(());
    }
    // Written bytes are not known per folder, so they are left out here.
    let rows: Vec<_> = rows
        .iter()
        .map(|r| vec![signed(r.delta.net()), r.delta.changes.to_string(), s.procs[r.proc as usize].name.clone()])
        .collect();
    table(&["GREW", "FILE CHANGES", "PROCESS"], &rows);
    Ok(())
}

pub fn folders(db: &Path, w: &Window, by: Option<&str>) -> Result<()> {
    let s = load(db, w)?;
    let needle = by.map(str::to_lowercase);
    let hit: Vec<bool> =
        s.procs.iter().map(|p| needle.as_ref().is_none_or(|n| p.name.to_lowercase().contains(n))).collect();
    if !hit.contains(&true)
        && let Some(by) = by
    {
        bail!("no recorded process has a name containing \"{by}\"");
    }
    let rows = s.growth.iter().filter(|g| hit[g.proc as usize]);
    let tree = culprit_core::tree::Tree::build(rows.map(|g| (s.paths[g.path as usize].as_str(), g.delta)));
    let hot = tree.hotspots(w.limit);
    if w.json {
        return envelope(&s, json!({"folders": folder_json(&hot)}));
    }
    print_folders(&hot);
    Ok(())
}

pub fn status(db: &Path) -> Result<()> {
    let s = open(db)?.status()?;
    match s.updated {
        Some(t) if s.recording() => println!("Recording, last saved {}", time::ago(now() - t)),
        Some(t) => println!("Not running, last saved {}. Start it with: sudo culprit install", time::ago(now() - t)),
        None => println!("Starting"),
    }
    if let Some(t) = s.since {
        println!("History since {}", time::date_clock(t));
    }
    if s.scan_done {
        println!("Tracking the size of {} files", s.indexed_files);
    } else {
        println!("Still measuring existing files; growth is incomplete until that finishes");
    }
    if s.unreadable_folders > 0 {
        println!("{} folders could not be read; see Full Disk Access in the README", s.unreadable_folders);
    }
    if s.dropped > 0 {
        println!("macOS dropped file events {} times since the recorder started", s.dropped);
    }
    Ok(())
}
