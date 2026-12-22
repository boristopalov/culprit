//! History on disk. The recorder is the only writer; the app and CLI read.
//!
//! Rows are per minute for two days, then per hour until they expire. Both
//! live in the same tables: rolling up an hour replaces its minutes.

use crate::{
    fold::{Delta, Growth, fold},
    time::now,
};
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use rustc_hash::FxHashMap;
use std::{path::Path, time::Duration};

pub const KEEP_SECS: i64 = 30 * 86400;
pub const MINUTES_FOR: i64 = 48 * 3600;

const SCHEMA_VERSION: i64 = 1;
const SCHEMA: &str = "
CREATE TABLE meta(k TEXT PRIMARY KEY, v ANY) WITHOUT ROWID;
CREATE TABLE proc(id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL, name TEXT NOT NULL, pid INTEGER NOT NULL);
CREATE TABLE path(id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL);
CREATE TABLE writes(ts INTEGER, proc INTEGER, bytes INTEGER NOT NULL, PRIMARY KEY(ts, proc)) WITHOUT ROWID;
CREATE TABLE growth(ts INTEGER, proc INTEGER, path INTEGER, grew INTEGER NOT NULL, shrunk INTEGER NOT NULL,
  changes INTEGER NOT NULL, PRIMARY KEY(ts, proc, path)) WITHOUT ROWID;
CREATE TABLE disk(ts INTEGER PRIMARY KEY, free INTEGER NOT NULL, total INTEGER NOT NULL, device INTEGER);
";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcInfo {
    /// The executable, or the outermost .app bundle containing it.
    pub path: String,
    pub name: String,
    pub pid: i32,
}

/// One interval of recording. Process numbers index into `procs`.
pub struct Batch<'a> {
    pub ts: i64,
    pub procs: &'a [ProcInfo],
    pub writes: FxHashMap<u32, u64>,
    pub growth: Growth,
    pub free: u64,
    pub total: u64,
    /// Bytes that reached the internal disk, whoever caused them.
    pub device: Option<u64>,
}

pub struct Writer {
    db: Connection,
    proc_ids: FxHashMap<u32, (i64, i32)>,
}

fn version(db: &Connection) -> rusqlite::Result<i64> {
    db.pragma_query_value(None, "user_version", |r| r.get(0))
}

impl Writer {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        db.busy_timeout(Duration::from_secs(20))?;
        // A rollback journal, not WAL: readers without write access to the
        // folder cannot open a WAL database. TRUNCATE avoids directory churn.
        db.pragma_update(None, "journal_mode", "TRUNCATE")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        match version(&db)? {
            0 => {
                db.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
                db.execute_batch(&format!("BEGIN; {SCHEMA} PRAGMA user_version={SCHEMA_VERSION}; COMMIT;"))?;
            }
            SCHEMA_VERSION => {}
            v => bail!("{} was written by a different version of Culprit (schema {v})", path.display()),
        }
        Ok(Self { db, proc_ids: Default::default() })
    }

    pub fn set_meta(&self, k: &str, v: impl rusqlite::ToSql) -> Result<()> {
        self.db.prepare_cached("INSERT OR REPLACE INTO meta VALUES(?,?)")?.execute(params![k, v])?;
        Ok(())
    }

    pub fn commit(&mut self, b: &Batch, meta: &[(&str, i64)]) -> Result<()> {
        let tx = self.db.transaction()?;
        let ids = &mut self.proc_ids;
        // Ids resolved here only become cached once the transaction is durable.
        let mut fresh: FxHashMap<u32, (i64, i32)> = Default::default();
        {
            let mut up = tx.prepare_cached(
                "INSERT INTO proc(path,name,pid) VALUES(?,?,?)
                 ON CONFLICT(path) DO UPDATE SET name=excluded.name, pid=excluded.pid RETURNING id",
            )?;
            let mut proc_id = |p: u32| -> Result<i64> {
                let info = &b.procs[p as usize];
                match ids.get(&p).or(fresh.get(&p)) {
                    Some((id, pid)) if *pid == info.pid => Ok(*id),
                    _ => {
                        let id = up.query_row(params![info.path, info.name, info.pid], |r| r.get(0))?;
                        fresh.insert(p, (id, info.pid));
                        Ok(id)
                    }
                }
            };
            let mut w = tx.prepare_cached(
                "INSERT INTO writes VALUES(?,?,?) ON CONFLICT DO UPDATE SET bytes=bytes+excluded.bytes",
            )?;
            for (p, n) in b.writes.iter().filter(|e| *e.1 > 0) {
                w.execute(params![b.ts, proc_id(*p)?, *n as i64])?;
            }
            for ((p, path), d) in &b.growth {
                insert_growth(&tx, b.ts, proc_id(*p)?, path, d)?;
            }
            tx.prepare_cached(
                "INSERT INTO disk VALUES(?,?,?,?) ON CONFLICT DO UPDATE SET free=excluded.free,
                 total=excluded.total, device=coalesce(device+excluded.device, device, excluded.device)",
            )?
            .execute(params![b.ts, b.free as i64, b.total as i64, b.device.map(|d| d as i64)])?;
            let mut m = tx.prepare_cached("INSERT OR REPLACE INTO meta VALUES(?,?)")?;
            for (k, v) in meta {
                m.execute(params![k, v])?;
            }
        }
        tx.commit()?;
        ids.extend(fresh);
        Ok(())
    }

    /// Rolls old minutes into hours and drops expired rows. Cheap when there is
    /// nothing to do; call it now and then.
    pub fn maintain(&mut self, now: i64) -> Result<()> {
        let cutoff = (now - MINUTES_FOR).div_euclid(3600) * 3600;
        let rolled: Option<i64> =
            self.db.query_row("SELECT v FROM meta WHERE k='rolled_to'", [], |r| r.get(0)).optional()?;
        let mut from = match rolled {
            Some(t) => t,
            None => cutoff - KEEP_SECS,
        };
        while from < cutoff {
            // Jump straight to the next hour that has data.
            let next: Option<i64> = self.db.query_row(
                "SELECT min(t) FROM (SELECT min(ts) t FROM disk WHERE ts>=?1 UNION ALL
                 SELECT min(ts) FROM growth WHERE ts>=?1 UNION ALL SELECT min(ts) FROM writes WHERE ts>=?1)",
                [from],
                |r| r.get(0),
            )?;
            let hour = next.map_or(cutoff, |t| t.div_euclid(3600) * 3600);
            if hour >= cutoff {
                break;
            }
            self.roll_hour(hour)?;
            from = hour + 3600;
        }
        if rolled != Some(cutoff) {
            let old = now - KEEP_SECS;
            let tx = self.db.transaction()?;
            for t in ["writes", "growth", "disk"] {
                tx.execute(&format!("DELETE FROM {t} WHERE ts<?"), [old])?;
            }
            tx.execute("DELETE FROM path WHERE id NOT IN (SELECT path FROM growth)", [])?;
            tx.execute("INSERT OR REPLACE INTO meta VALUES('rolled_to',?)", [cutoff])?;
            tx.commit()?;
            self.db.execute_batch("PRAGMA incremental_vacuum;")?;
        }
        Ok(())
    }

    fn roll_hour(&mut self, ts: i64) -> Result<()> {
        let end = ts + 3600;
        let tx = self.db.transaction()?;
        let mut rows = Growth::default();
        {
            let mut q = tx.prepare_cached(
                "SELECT g.proc, p.path, sum(grew), sum(shrunk), sum(changes) FROM growth g JOIN path p ON p.id=g.path
                 WHERE ts>=? AND ts<? GROUP BY 1,2",
            )?;
            let mut it = q.query([ts, end])?;
            while let Some(r) = it.next()? {
                let d = Delta { grew: r.get(2)?, shrunk: r.get(3)?, changes: r.get(4)? };
                rows.insert((r.get::<_, i64>(0)? as u32, r.get::<_, String>(1)?.into()), d);
            }
        }
        tx.execute("DELETE FROM growth WHERE ts>=? AND ts<?", [ts, end])?;
        for ((proc, path), d) in fold(rows, 4_000_000, 500) {
            insert_growth(&tx, ts, proc as i64, &path, &d)?;
        }
        tx.execute_batch(&format!(
            "CREATE TEMP TABLE w AS SELECT proc, sum(bytes) b FROM writes WHERE ts>={ts} AND ts<{end} GROUP BY 1;
             DELETE FROM writes WHERE ts>={ts} AND ts<{end};
             INSERT INTO writes SELECT {ts}, proc, b FROM w; DROP TABLE w;
             CREATE TEMP TABLE d AS SELECT max(ts), free, total, (SELECT sum(device) FROM disk WHERE ts>={ts} AND ts<{end}) dev
               FROM disk WHERE ts>={ts} AND ts<{end};
             DELETE FROM disk WHERE ts>={ts} AND ts<{end};
             INSERT INTO disk SELECT {ts}, free, total, dev FROM d WHERE free IS NOT NULL; DROP TABLE d;"
        ))?;
        tx.commit()?;
        Ok(())
    }
}

fn insert_growth(db: &Connection, ts: i64, proc: i64, path: &str, d: &Delta) -> Result<()> {
    let known = db
        .prepare_cached("SELECT id FROM path WHERE path=?")?
        .query_row([path], |r| r.get::<_, i64>(0))
        .optional()?;
    let id = match known {
        Some(id) => id,
        None => {
            db.prepare_cached("INSERT INTO path(path) VALUES(?)")?.execute([path])?;
            db.last_insert_rowid()
        }
    };
    db.prepare_cached(
        "INSERT INTO growth VALUES(?,?,?,?,?,?) ON CONFLICT DO UPDATE SET grew=grew+excluded.grew,
         shrunk=shrunk+excluded.shrunk, changes=changes+excluded.changes",
    )?
    .execute(params![ts, proc, id, d.grew, d.shrunk, d.changes])?;
    Ok(())
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Status {
    /// Unix time of the last commit.
    pub updated: Option<i64>,
    /// Start of the oldest history still kept.
    pub since: Option<i64>,
    pub indexed_files: i64,
    /// False while the initial size scan is still running.
    pub scan_done: bool,
    pub unreadable_folders: i64,
    pub dropped: i64,
}

impl Status {
    /// The recorder commits every minute, so silence means it is not running.
    pub fn recording(&self) -> bool {
        self.updated.is_some_and(|t| now() - t < 180)
    }
}

pub struct Reader {
    pub(crate) db: Connection,
}

impl Reader {
    pub fn open(path: &Path) -> Result<Self> {
        if !path.try_exists().with_context(|| format!("cannot access {}", path.display()))? {
            bail!("nothing recorded yet: {} does not exist", path.display());
        }
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
            .with_context(|| format!("opening {}", path.display()))?;
        db.busy_timeout(Duration::from_secs(5))?;
        match version(&db)? {
            SCHEMA_VERSION => Ok(Self { db }),
            0 => bail!("the recorder has not finished starting"),
            v => bail!("history was written by a different version of Culprit (schema {v})"),
        }
    }

    pub fn status(&self) -> Result<Status> {
        let meta = |k: &str| -> Result<Option<i64>> {
            Ok(self.db.prepare_cached("SELECT v FROM meta WHERE k=?")?.query_row([k], |r| r.get(0)).optional()?)
        };
        Ok(Status {
            updated: meta("updated")?,
            since: self.db.query_row("SELECT min(ts) FROM disk", [], |r| r.get(0))?,
            indexed_files: meta("indexed_files")?.unwrap_or(0),
            scan_done: meta("scan_done")? == Some(1),
            unreadable_folders: meta("unreadable_folders")?.unwrap_or(0),
            dropped: meta("dropped")?.unwrap_or(0),
        })
    }
}
