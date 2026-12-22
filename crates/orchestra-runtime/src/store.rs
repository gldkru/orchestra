//! SQLite (WAL) store: the state, an event log for audit and a transactional
//! effect outbox. One `BEGIN IMMEDIATE` per batch: events, resulting effects,
//! the state and the compaction of the log commit together or not at all.

use crate::{VERSION, driver};
use anyhow::{Context, Result, bail};
use orchestra_core::{Config, EffectId, Event, Outcome, Outgoing, State, Ts, admit, apply};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::fs::{File, TryLockError};
use std::io::{ErrorKind, Read, Seek, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The format of what is stored here (RFC 0004 §6). A binary never writes to
/// a database with a higher number.
///
/// Raise it with every change after which an older binary would lose or
/// misread something: a field or variant in the serialized `State`, `Config`
/// or `Effect`, a table or column, but also a new meaning or a wider number
/// behind the same JSON. `tests/format.rs` fails when the shape changes and
/// this does not; the last two it cannot see.
pub const FORMAT: u32 = 1;

/// The database belongs to a newer orchestra; nothing was written.
#[derive(Debug)]
pub struct NewerFormat {
    pub format: u32,
    /// The build that raised the format, as its `VERSION`.
    pub version: String,
    /// Effects this process carried out and could not record any more.
    pub unrecorded: Vec<(EffectId, driver::Outcome)>,
}

impl std::fmt::Display for NewerFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the state here needs orchestra {} or newer (format {}); this one, {VERSION}, writes format {FORMAT} and would lose data",
            self.version, self.format
        )
    }
}

impl std::error::Error for NewerFormat {}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS events (
  seq INTEGER PRIMARY KEY,
  at INTEGER NOT NULL,
  admit INTEGER NOT NULL,
  json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS snapshot (id INTEGER PRIMARY KEY CHECK (id = 1), seq INTEGER NOT NULL, json TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS outbox (
  id INTEGER PRIMARY KEY,
  op TEXT NOT NULL,
  task TEXT,
  json TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'pending',
  attempts INTEGER NOT NULL DEFAULT 0,
  next_at INTEGER NOT NULL DEFAULT 0,
  lease_until INTEGER NOT NULL DEFAULT 0,
  error TEXT,
  settled INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS outbox_ready ON outbox (status, next_at);
CREATE INDEX IF NOT EXISTS outbox_task ON outbox (task, id);
";

/// Result of one submitted batch: per-event outcome, effects of the batch.
pub struct Submitted {
    pub results: Vec<Result<Vec<String>, String>>,
    pub effects: Vec<Outgoing>,
}

pub struct Store {
    conn: Connection,
    /// This process's policy. It decides unless another process's `run` is
    /// active (RFC 0004 §1.3).
    cfg: Config,
    state: State,
    /// Last event the cached state covers; -1 = nothing loaded.
    seq: i64,
    /// The file `run` locks, beside the database.
    run_lock: PathBuf,
    /// This process holds that lock.
    running: bool,
    /// `(old, new)` fingerprints when this store switched the recorded policy.
    pub policy_change: Option<(String, String)>,
    /// Events the log is compacted to; 0 = keep all (RFC 0004 §1.4).
    pub keep_events: u64,
}

impl Store {
    pub fn open(path: &Path, cfg: Config, keep_events: u64) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        let mut store = Self::over(conn, path, cfg, keep_events)?;
        // Before anything that could change the file.
        store.check_format()?;
        store.conn.pragma_update(None, "journal_mode", "WAL")?;
        store.conn.pragma_update(None, "synchronous", "NORMAL")?;
        store.migrate()?;
        store.refresh()?;
        Ok(store)
    }

    /// Could this version go on with the database at `path`? Changes nothing.
    pub fn accept(path: &Path, cfg: Config) -> Result<()> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).with_context(|| format!("open {}", path.display()))?;
        let mut store = Self::over(conn, path, cfg, 0)?;
        store.check_format()?;
        store.refresh()
    }

    fn over(conn: Connection, path: &Path, cfg: Config, keep_events: u64) -> Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(30))?;
        let state = State::new(&cfg);
        Ok(Store { conn, cfg, state, seq: -1, run_lock: path.with_extension("run"), running: false, policy_change: None, keep_events })
    }

    /// Create the tables, or bring those of an older version up to date.
    /// Tables that are current already are not touched, so a read by a newer
    /// version does not raise the number under an older `run`.
    fn migrate(&mut self) -> Result<()> {
        // The newest change of the tables. A database of 0.2.0 lacks it; its
        // settled rows get 0: older than any event.
        let current = |conn: &Connection| {
            conn.query_row("SELECT EXISTS (SELECT 1 FROM pragma_table_info('outbox') WHERE name = 'settled')", [], |r| r.get::<_, bool>(0))
        };
        if current(&self.conn)? {
            return Ok(());
        }
        let began = self.begin()?;
        let result = (|| {
            self.conn.execute_batch(SCHEMA)?;
            self.refresh()?;
            if !current(&self.conn)? {
                self.conn.execute_batch("ALTER TABLE outbox ADD COLUMN settled INTEGER NOT NULL DEFAULT 0")?;
            }
            self.record_format()
        })();
        self.end(began, result)
    }

    /// The recorded format, 0 before there was one. An error if it is higher
    /// than this binary's.
    fn check_format(&self) -> Result<u32> {
        let known: bool = self.conn.prepare_cached("SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'meta')")?.query_row([], |r| r.get(0))?;
        let Some(format) = (if known { self.meta("format")? } else { None }) else { return Ok(0) };
        let format: u32 = format.parse().context("meta.format is not a number")?;
        if format > FORMAT {
            let version = self.meta("format_version")?.unwrap_or_else(|| "?".into());
            return Err(NewerFormat { format, version, unrecorded: Vec::new() }.into());
        }
        Ok(format)
    }

    fn record_format(&self) -> Result<()> {
        self.put_meta("format", &FORMAT.to_string())?;
        self.put_meta("format_version", VERSION)
    }

    /// Start a write transaction, unless the database belongs to a newer
    /// version. Every write goes through here. Returns what `end` needs.
    fn begin(&self) -> Result<(u32, u64)> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        match self.check_format() {
            Ok(format) => Ok((format, self.conn.total_changes())),
            Err(e) => {
                self.conn.execute_batch("ROLLBACK")?;
                Err(e)
            }
        }
    }

    /// Commit, or roll back on error. The first transaction of this version
    /// that wrote something also records the format.
    fn end<T>(&self, (format, changes): (u32, u64), result: Result<T>) -> Result<T> {
        let result = result.and_then(|value| {
            if format < FORMAT && self.conn.total_changes() != changes {
                self.record_format()?;
            }
            Ok(value)
        });
        self.conn.execute_batch(if result.is_ok() { "COMMIT" } else { "ROLLBACK" })?;
        result
    }

    /// Become the project's `run`: take its lock, which lasts as long as the
    /// returned file, and record this policy. Fails if another one is active.
    /// `inherited` is the locked file of the version this process ran before.
    pub fn start_run(&mut self, inherited: Option<File>) -> Result<File> {
        self.locked(|s| {
            let path = &s.run_lock;
            let mut f = File::options().create(true).truncate(false).read(true).write(true).open(path).with_context(|| format!("open {}", path.display()))?;
            let id = |f: &File| f.metadata().map(|m| (m.dev(), m.ino()));
            let here = id(&f)?;
            if let Some(held) = inherited.filter(|held| id(held).is_ok_and(|held| held == here)) {
                f = held;
            } else {
                match f.try_lock() {
                    Ok(()) => {}
                    Err(TryLockError::WouldBlock) => {
                        let mut pid = String::new();
                        f.read_to_string(&mut pid)?;
                        bail!("`orchestra run` is already active here (pid {}); it returns when someone is needed", pid.trim());
                    }
                    Err(TryLockError::Error(e)) => return Err(e.into()),
                }
            }
            f.set_len(0)?;
            f.rewind()?;
            write!(f, "{}", std::process::id())?;
            s.record_policy()?;
            s.running = true;
            Ok(f)
        })
    }

    /// The active `run` reloaded its config.
    pub fn switch_policy(&mut self, cfg: Config) -> Result<()> {
        self.cfg = cfg;
        self.locked(Self::record_policy)
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    /// The policy a command of this process is decided under. Records nothing.
    pub fn policy(&mut self) -> Result<Config> {
        self.locked(|s| Ok(s.other_run()?.flatten().unwrap_or_else(|| s.cfg.clone())))
    }

    /// `Some` while another process's `run` is active, holding the recorded
    /// policy if this one has to follow it. Call inside `locked`: `start_run`
    /// takes the lock there too, so the test cannot make it fail.
    fn other_run(&self) -> Result<Option<Option<Config>>> {
        if self.running {
            return Ok(None);
        }
        let file = match File::open(&self.run_lock) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("open {}", self.run_lock.display())),
        };
        match file.try_lock_shared() {
            Ok(()) => return Ok(None),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
        if self.meta("policy")? == Some(fingerprint(&serde_json::to_string(&self.cfg)?)) {
            return Ok(Some(None));
        }
        Ok(Some(match self.meta("policy_json")?.map(|json| serde_json::from_str(&json)) {
            Some(Ok(recorded)) => Some(recorded),
            Some(Err(e)) => {
                eprintln!("the policy of the active `run` is from another orchestra version ({e}); using this one's");
                None
            }
            // A `run` of a version that recorded the fingerprint only.
            None => None,
        }))
    }

    fn record_policy(&mut self) -> Result<()> {
        let json = serde_json::to_string(&self.cfg)?;
        let new = fingerprint(&json);
        let old = self.meta("policy")?;
        if old.as_deref() != Some(new.as_str()) || self.meta("policy_json")?.is_none() {
            self.put_meta("policy", &new)?;
            self.put_meta("policy_json", &json)?;
        }
        if let Some(old) = old.filter(|old| *old != new) {
            self.policy_change = Some((old, new));
        }
        Ok(())
    }

    fn last_seq(&self) -> Result<i64> {
        Ok(self.conn.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?)
    }

    /// Load the state again if another process has changed it. Events are
    /// never replayed: another engine version would decide them differently.
    fn refresh(&mut self) -> Result<()> {
        if self.last_seq()? == self.seq {
            return Ok(());
        }
        // One statement: both numbers are of the same moment.
        let sql = "SELECT (SELECT COALESCE(MAX(seq), 0) FROM events), s.seq, s.json FROM (SELECT 1) LEFT JOIN snapshot AS s ON s.id = 1";
        let (last, seq, json): (i64, Option<i64>, Option<String>) = self.conn.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        if last != seq.unwrap_or(0) {
            bail!(
                "the state is older than the event log: an orchestra before 0.2 wrote here. \
                 Edit any value of the policy, run `orchestra status` once with that version, then use this one"
            );
        }
        self.state = match json {
            Some(json) => {
                let mut s: State = serde_json::from_str(&json).context("decode state")?;
                s.rebuild();
                s
            }
            None => State::new(&self.cfg),
        };
        self.seq = last;
        Ok(())
    }

    /// Run `f` inside a write transaction on an up-to-date state. On error it
    /// rolls back and the cache is dropped (it may be ahead).
    fn locked<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let began = self.begin()?;
        let result = self.refresh().and_then(|_| f(self));
        let result = self.end(began, result);
        if result.is_err() {
            self.seq = -1;
        }
        result
    }

    /// Apply a batch at `now`, admit once, persist atomically. Refused
    /// commands are reported and not logged.
    pub fn submit(&mut self, now: Ts, events: &[Event]) -> Result<Submitted> {
        self.locked(|s| s.submit_locked(now, events))
    }

    fn submit_locked(&mut self, now: Ts, events: &[Event]) -> Result<Submitted> {
        let recorded = match self.other_run()? {
            Some(recorded) => recorded,
            None => {
                if !self.running {
                    self.record_policy()?;
                }
                None
            }
        };
        let cfg = recorded.as_ref().unwrap_or(&self.cfg);
        let mut results = Vec::with_capacity(events.len());
        let mut effects = Vec::new();
        let mut logged = Vec::new();
        for ev in events {
            match apply(&mut self.state, cfg, now, ev) {
                Ok(Outcome { effects: e, notes }) => {
                    effects.extend(e);
                    logged.push(ev);
                    results.push(Ok(notes));
                }
                Err(e) => results.push(Err(e)),
            }
        }
        // With nothing accepted the state is not written, so admission must
        // not move it, not even under a policy that just changed.
        let n = logged.len();
        if n > 0 {
            effects.extend(admit(&mut self.state, cfg).effects);
        }
        for (i, ev) in logged.into_iter().enumerate() {
            // The admission ran after the last event of the batch.
            let do_admit = i + 1 == n;
            self.conn.prepare_cached("INSERT INTO events (at, admit, json) VALUES (?1, ?2, ?3)")?.execute(params![
                now as i64,
                do_admit,
                serde_json::to_string(ev)?
            ])?;
            self.seq = self.conn.last_insert_rowid();
        }
        for o in &effects {
            let task = task_of(&o.effect);
            self.conn
                .prepare_cached("INSERT INTO outbox (id, op, task, json) VALUES (?1, ?2, ?3, ?4)")?
                .execute(params![o.id as i64, o.effect.handle_name(), task, serde_json::to_string(o)?])?;
        }
        if n > 0 {
            self.conn
                .prepare_cached("INSERT INTO snapshot (id, seq, json) VALUES (1, ?1, ?2) ON CONFLICT(id) DO UPDATE SET seq = ?1, json = ?2")?
                .execute(params![self.seq, serde_json::to_string(&self.state)?])?;
            self.compact()?;
        }
        Ok(Submitted { results, effects })
    }

    /// Once the log is more than a tenth over `keep_events`, cut it back to
    /// that, with the outbox rows settled before the deleted events. The
    /// newest event stays, so `seq` is never reused.
    fn compact(&self) -> Result<()> {
        let keep = self.keep_events;
        if keep == 0 {
            return Ok(());
        }
        // Only the oldest events are ever deleted, so the log has no gaps.
        let first: i64 = self.conn.prepare_cached("SELECT MIN(seq) FROM events")?.query_row([], |r| r.get(0))?;
        if (self.seq - first + 1) as u64 <= keep.saturating_add(keep / 10) {
            return Ok(());
        }
        let cut = self.seq - keep as i64;
        self.conn.prepare_cached("DELETE FROM events WHERE seq <= ?1")?.execute([cut])?;
        // A row that an unsettled one of its task comes after stays.
        self.conn
            .prepare_cached(
                "DELETE FROM outbox AS o
                 WHERE status IN ('done', 'failed') AND settled < ?1
                   AND NOT EXISTS (SELECT 1 FROM outbox AS u WHERE u.task = o.task AND u.id > o.id
                                   AND u.status IN ('pending', 'inflight', 'manual'))",
            )?
            .execute([cut])?;
        Ok(())
    }

    /// Lease up to `limit` runnable effects (pending and due, or in flight
    /// with an expired lease after an executor crash).
    pub fn lease(&mut self, now: Ts, lease_secs: u64, limit: usize) -> Result<Vec<Leased>> {
        let now = now as i64;
        self.locked(|s| {
            let mut out = Vec::new();
            {
                let mut stmt = s.conn.prepare_cached(
                    // Effects of one task run strictly in id order: an
                    // earlier unsettled one (backing off, manual) blocks the
                    // rest, so e.g. a workspace is never removed before its
                    // session stopped.
                    "SELECT task, json, attempts FROM outbox AS o
                     WHERE ((status = 'pending' AND next_at <= ?1) OR (status = 'inflight' AND lease_until < ?1))
                       AND NOT EXISTS (SELECT 1 FROM outbox AS e WHERE e.task = o.task AND e.id < o.id
                                       AND e.status IN ('pending', 'inflight', 'manual'))
                     ORDER BY id LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![now, limit as i64], |r| {
                    Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?, r.get::<_, u32>(2)?))
                })?;
                for row in rows {
                    let (task, json, attempts) = row?;
                    out.push(Leased { outgoing: serde_json::from_str(&json)?, task, attempts });
                }
            }
            for l in &out {
                s.conn
                    .prepare_cached("UPDATE outbox SET status = 'inflight', lease_until = ?2 WHERE id = ?1")?
                    .execute(params![l.outgoing.id as i64, now + lease_secs as i64])?;
            }
            Ok(out)
        })
    }

    /// Record an adapter result and feed it to the engine, atomically: a
    /// crash leaves either both or neither, so a result is never lost and
    /// an effect is re-run at most until its result commits.
    pub fn settle(&mut self, now: Ts, id: u64, status: &str, error: Option<&str>, event: Option<Event>) -> Result<Option<Submitted>> {
        self.locked(|s| {
            s.conn
                .prepare_cached("UPDATE outbox SET status = ?2, error = ?3, settled = ?4 WHERE id = ?1")?
                .execute(params![id as i64, status, error, s.seq])?;
            // Untracked effects (notifications, nudges) report nothing.
            match event.filter(|_| s.state.pending.contains_key(&id)) {
                Some(ev) => Ok(Some(s.submit_locked(now, &[ev])?)),
                None => Ok(None),
            }
        })
    }

    pub fn mark(&mut self, id: u64, status: &str) -> Result<()> {
        self.locked(|s| {
            s.conn.prepare_cached("UPDATE outbox SET status = ?2 WHERE id = ?1")?.execute(params![id as i64, status])?;
            Ok(())
        })
    }

    pub fn retry_later(&mut self, id: u64, attempts: u32, next_at: Ts, error: &str) -> Result<()> {
        self.locked(|s| {
            s.conn
                .prepare_cached("UPDATE outbox SET status = 'pending', attempts = ?2, next_at = ?3, error = ?4 WHERE id = ?1")?
                .execute(params![id as i64, attempts, next_at as i64, error])?;
            Ok(())
        })
    }

    /// Effects the executor will still run by itself.
    pub fn in_flight(&self) -> Result<bool> {
        Ok(self.conn.query_row("SELECT EXISTS (SELECT 1 FROM outbox WHERE status IN ('pending', 'inflight'))", [], |r| r.get(0))?)
    }

    pub fn outbox(&self, all: bool) -> Result<Vec<OutboxRow>> {
        let sql = if all {
            "SELECT id, op, status, attempts, error, json FROM outbox ORDER BY id"
        } else {
            "SELECT id, op, status, attempts, error, json FROM outbox WHERE status NOT IN ('done', 'failed') ORDER BY id"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map([], |r| {
            Ok(OutboxRow { id: r.get(0)?, op: r.get(1)?, status: r.get(2)?, attempts: r.get(3)?, error: r.get(4)?, json: r.get(5)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0)).optional()?)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        let began = self.begin()?;
        self.end(began, self.put_meta(key, value))
    }

    /// Inside a transaction.
    fn put_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute("INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2", params![key, value])?;
        Ok(())
    }
}

/// FNV-1a over the canonical JSON of the policy.
fn fingerprint(json: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in json.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

pub struct Leased {
    pub outgoing: Outgoing,
    pub task: Option<String>,
    pub attempts: u32,
}

#[derive(Debug, serde::Serialize)]
pub struct OutboxRow {
    pub id: i64,
    pub op: String,
    pub status: String,
    pub attempts: u32,
    pub error: Option<String>,
    pub json: String,
}

fn task_of(e: &orchestra_core::Effect) -> Option<&str> {
    use orchestra_core::Effect::*;
    match e {
        CreateWorkspace { task, .. }
        | RemoveWorkspace { task, .. }
        | StartSession { task, .. }
        | SendMessage { task, .. }
        | Enqueue { task, .. }
        | Dequeue { task, .. }
        | StopSession { task, .. } => Some(task),
        // Notifications are informational: never ordered, never blocking.
        Notify { .. } => None,
    }
}
