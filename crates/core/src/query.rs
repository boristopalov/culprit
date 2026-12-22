//! Reads one time range into memory. Everything the app shows is derived from
//! a [`Snapshot`], so filtering by process or folder needs no further queries.

use crate::{
    fold::Delta,
    store::{MINUTES_FOR, ProcInfo, Reader, Status},
    time::{Range, local, now},
    tree::Tree,
};
use anyhow::Result;
use rustc_hash::FxHashMap;

#[derive(Clone, Copy, Debug)]
pub struct GrowthRow {
    pub proc: u32,
    pub path: u32,
    pub delta: Delta,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Bucket {
    pub ts: i64,
    /// Free space at the end of the bucket; None where nothing was recorded.
    pub free: Option<u64>,
}

pub struct Snapshot {
    pub range: Range,
    pub step: i64,
    pub buckets: Vec<Bucket>,
    pub procs: Vec<ProcInfo>,
    pub paths: Vec<String>,
    /// (bucket, process, bytes)
    pub writes: Vec<(u32, u32, u64)>,
    pub growth: Vec<GrowthRow>,
    pub total: u64,
    pub free: u64,
    /// Free space change across the range.
    pub free_change: i64,
    /// Bytes the internal disk received beyond what processes account for.
    pub unattributed: u64,
    pub status: Status,
}

#[derive(Clone, Copy, Debug)]
pub struct ProcRow {
    pub proc: u32,
    pub written: u64,
    pub delta: Delta,
}

const STEPS: [i64; 12] = [60, 120, 300, 600, 900, 1800, 3600, 7200, 14400, 28800, 43200, 86400];

fn step_for(range: Range) -> i64 {
    let min = if range.from < now() - MINUTES_FOR { 3600 } else { 60 };
    *STEPS.iter().find(|s| **s >= min && range.len() / **s <= 100).unwrap_or(&86400)
}

pub fn within(path: &str, folder: &str) -> bool {
    folder == "/" || path.strip_prefix(folder).is_some_and(|r| r.is_empty() || r.starts_with('/'))
}

impl Reader {
    pub fn snapshot(&self, range: Range) -> Result<Snapshot> {
        let step = step_for(range);
        // Align to local time so bars start at :00, or at local midnight.
        let off = local(range.to).offset;
        let align = |t: i64| (t + off).div_euclid(step) * step - off;
        let range = Range { from: align(range.from), to: align(range.to - 1) + step };
        let status = self.status()?;
        let tx = self.db.unchecked_transaction()?; // one consistent view
        let bounds = [range.from, range.to];

        let mut procs = Vec::new();
        let mut proc_ix: FxHashMap<i64, u32> = Default::default();
        let mut q = tx.prepare_cached("SELECT id, path, name, pid FROM proc")?;
        let mut it = q.query([])?;
        while let Some(r) = it.next()? {
            proc_ix.insert(r.get(0)?, procs.len() as u32);
            procs.push(ProcInfo { path: r.get(1)?, name: r.get(2)?, pid: r.get(3)? });
        }

        let mut buckets: Vec<Bucket> = (0..(range.len() / step))
            .map(|i| Bucket { ts: range.from + i * step, free: None })
            .collect();
        let mut writes = Vec::new();
        let mut q = tx.prepare_cached(
            "SELECT (ts-?1)/?3, proc, sum(bytes) FROM writes WHERE ts>=?1 AND ts<?2 GROUP BY 1,2",
        )?;
        let mut it = q.query([range.from, range.to, step])?;
        while let Some(r) = it.next()? {
            if let Some(p) = proc_ix.get(&r.get(1)?) {
                writes.push((r.get::<_, i64>(0)? as u32, *p, r.get::<_, i64>(2)? as u64));
            }
        }

        let (mut total, mut free, mut device) = (0, 0, None::<u64>);
        let mut first = tx
            .prepare_cached("SELECT free FROM disk WHERE ts<? ORDER BY ts DESC LIMIT 1")?
            .query_row([range.from], |r| r.get::<_, i64>(0))
            .ok();
        let mut q = tx.prepare_cached("SELECT ts, free, total, device FROM disk WHERE ts>=? AND ts<? ORDER BY ts")?;
        let mut it = q.query(bounds)?;
        while let Some(r) = it.next()? {
            let f: i64 = r.get(1)?;
            first.get_or_insert(f);
            free = f as u64;
            total = r.get::<_, i64>(2)? as u64;
            if let Some(d) = r.get::<_, Option<i64>>(3)? {
                device = Some(device.unwrap_or(0) + d as u64);
            }
            buckets[((r.get::<_, i64>(0)? - range.from) / step) as usize].free = Some(free);
        }
        let written: u64 = writes.iter().map(|w| w.2).sum();

        let mut paths = Vec::new();
        let mut path_ix: FxHashMap<i64, u32> = Default::default();
        let mut growth = Vec::new();
        let mut name = tx.prepare_cached("SELECT path FROM path WHERE id=?")?;
        let mut q = tx.prepare_cached(
            "SELECT proc, path, sum(grew), sum(shrunk), sum(changes) FROM growth WHERE ts>=? AND ts<? GROUP BY 1,2",
        )?;
        let mut it = q.query(bounds)?;
        while let Some(r) = it.next()? {
            let id: i64 = r.get(1)?;
            let path = match path_ix.get(&id) {
                Some(p) => *p,
                None => {
                    paths.push(name.query_row([id], |r| r.get(0))?);
                    path_ix.insert(id, paths.len() as u32 - 1);
                    paths.len() as u32 - 1
                }
            };
            if let Some(proc) = proc_ix.get(&r.get(0)?) {
                let delta = Delta { grew: r.get(2)?, shrunk: r.get(3)?, changes: r.get(4)? };
                growth.push(GrowthRow { proc: *proc, path, delta });
            }
        }

        Ok(Snapshot {
            range,
            step,
            buckets,
            procs,
            paths,
            writes,
            growth,
            total,
            free,
            free_change: first.map_or(0, |f| free as i64 - f),
            unattributed: device.map_or(0, |d| d.saturating_sub(written)),
            status,
        })
    }
}

impl Snapshot {
    pub fn written(&self) -> u64 {
        self.writes.iter().map(|w| w.2).sum()
    }

    /// Net growth of every tracked file.
    pub fn grew(&self) -> i64 {
        self.growth.iter().map(|g| g.delta.net()).sum()
    }

    /// Per-process totals. With a folder, only processes that touched it, with
    /// growth limited to that folder. Written bytes always cover the whole disk.
    pub fn processes(&self, folder: Option<&str>) -> Vec<ProcRow> {
        let mut rows: Vec<ProcRow> = (0..self.procs.len() as u32)
            .map(|proc| ProcRow { proc, written: 0, delta: Delta::default() })
            .collect();
        for (_, p, n) in &self.writes {
            rows[*p as usize].written += n;
        }
        let inside: Option<Vec<bool>> = folder.map(|f| self.paths.iter().map(|p| within(p, f)).collect());
        for g in &self.growth {
            if inside.as_ref().is_none_or(|i| i[g.path as usize]) {
                rows[g.proc as usize].delta.add(g.delta);
            }
        }
        rows.retain(|r| r.delta != Delta::default() || (folder.is_none() && r.written > 0));
        rows
    }

    pub fn tree(&self, proc: Option<u32>) -> Tree {
        Tree::build(
            self.growth
                .iter()
                .filter(|g| proc.is_none_or(|p| p == g.proc))
                .map(|g| (self.paths[g.path as usize].as_str(), g.delta)),
        )
    }

    /// Bytes written per bucket.
    pub fn timeline(&self, proc: Option<u32>) -> Vec<u64> {
        let mut out = vec![0; self.buckets.len()];
        for (b, p, n) in &self.writes {
            if proc.is_none_or(|x| x == *p) {
                out[*b as usize] += n;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Batch, Writer};

    #[test]
    fn totals_survive_rollup_and_expire() {
        let dir = std::env::temp_dir().join(format!("culprit-store-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("h.db");
        let _ = std::fs::remove_file(&file);
        let mut w = Writer::open(&file).unwrap();
        let procs = [
            ProcInfo { path: "/bin/a".into(), name: "a".into(), pid: 1 },
            ProcInfo { path: "/bin/b".into(), name: "b".into(), pid: 2 },
        ];
        let end = now().div_euclid(3600) * 3600;
        let start = end - 4 * 86400;
        let mut n = 0;
        for ts in (start..end).step_by(600) {
            let mut growth = crate::fold::Growth::default();
            growth.insert((0, "/u/me/big".into()), Delta { grew: 1_000_000, shrunk: 0, changes: 1 });
            growth.insert((1, "/u/me/x/small".into()), Delta { grew: 10, shrunk: 5, changes: 1 });
            let b = Batch {
                ts,
                procs: &procs,
                writes: [(0, 100), (1, 50)].into_iter().collect(),
                growth,
                free: (1_000_000_000 - n * 1000) as u64,
                total: 2_000_000_000,
                device: Some(200),
            };
            w.commit(&b, &[("updated", ts)]).unwrap();
            n += 1;
        }
        let check = |r: &Reader| {
            let s = r.snapshot(Range { from: start, to: end }).unwrap();
            assert_eq!(s.written(), 150 * n as u64);
            assert_eq!(s.grew(), 1_000_005 * n);
            assert_eq!(s.unattributed, 50 * n as u64);
            assert_eq!(s.free, (1_000_000_000 - (n - 1) * 1000) as u64);
            assert_eq!(s.timeline(None).iter().sum::<u64>(), s.written());
            assert_eq!(s.timeline(Some(1)).iter().sum::<u64>(), 50 * n as u64);
            let only = s.processes(Some("/u/me/x"));
            assert_eq!(only.len(), 1);
            assert_eq!(only[0].delta.net(), 5 * n);
            assert!(s.processes(Some("/u/m")).is_empty());
        };
        let r = Reader::open(&file).unwrap();
        check(&r);
        w.maintain(end).unwrap();
        // The small file folded into /u/me on rollup, so re-check totals only.
        let s = r.snapshot(Range { from: start, to: end }).unwrap();
        assert_eq!((s.written(), s.grew()), (150 * n as u64, 1_000_005 * n));
        assert_eq!(s.unattributed, 50 * n as u64);
        let rows = |sql: &str| r.db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(rows("SELECT count(*) FROM disk"), 48 + 48 * 6);
        w.maintain(end + 31 * 86400).unwrap();
        assert_eq!(rows("SELECT count(*) FROM growth"), 0);
        assert_eq!(rows("SELECT count(*) FROM path"), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
