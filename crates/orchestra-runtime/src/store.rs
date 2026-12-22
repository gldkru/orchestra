//! SQLite (WAL) store: the state, an append-only event log for audit and a
//! transactional effect outbox. One `BEGIN IMMEDIATE` per batch: events,
//! resulting effects and the state commit together or not at all.

use anyhow::{Context, Result, bail};
use orchestra_core::{Config, Event, Outcome, Outgoing, State, Ts, admit, apply};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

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
  error TEXT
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
    cfg: Config,
    state: State,
    /// Last event the cached state covers; -1 = nothing loaded.
    seq: i64,
    /// `(old, new)` policy fingerprints when this open switched policy.
    pub policy_change: Option<(String, String)>,
}

impl Store {
    pub fn open(path: &Path, cfg: Config) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(30))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(SCHEMA)?;
        let state = State::new(&cfg);
        let mut store = Store { conn, cfg, state, seq: -1, policy_change: None };
        store.refresh()?;
        let new = fingerprint(&serde_json::to_string(&store.cfg)?);
        let old = store.meta("policy")?;
        if old.as_deref() != Some(new.as_str()) {
            store.set_meta("policy", &new)?;
            store.policy_change = old.map(|old| (old, new));
        }
        Ok(store)
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn config(&self) -> &Config {
        &self.cfg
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

    /// Run `f` inside `BEGIN IMMEDIATE` on an up-to-date state. On error the
    /// transaction rolls back and the cache is dropped (it may be ahead).
    fn locked<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let result = self.refresh().and_then(|_| f(self));
        match &result {
            Ok(_) => self.conn.execute_batch("COMMIT")?,
            Err(_) => {
                self.conn.execute_batch("ROLLBACK")?;
                self.seq = -1;
            }
        }
        result
    }

    /// Apply a batch at `now`, admit once, persist atomically. Refused
    /// commands are reported and not logged.
    pub fn submit(&mut self, now: Ts, events: &[Event]) -> Result<Submitted> {
        self.locked(|s| s.submit_locked(now, events))
    }

    fn submit_locked(&mut self, now: Ts, events: &[Event]) -> Result<Submitted> {
        let mut results = Vec::with_capacity(events.len());
        let mut effects = Vec::new();
        let mut logged = Vec::new();
        for ev in events {
            match apply(&mut self.state, &self.cfg, now, ev) {
                Ok(Outcome { effects: e, notes }) => {
                    effects.extend(e);
                    logged.push(ev);
                    results.push(Ok(notes));
                }
                Err(e) => results.push(Err(e)),
            }
        }
        // Admission is a function of state and clock; with nothing accepted
        // neither moved, so it yields nothing and needs no log entry.
        effects.extend(admit(&mut self.state, &self.cfg).effects);
        let n = logged.len();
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
        }
        Ok(Submitted { results, effects })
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
                .prepare_cached("UPDATE outbox SET status = ?2, error = ?3 WHERE id = ?1")?
                .execute(params![id as i64, status, error])?;
            // Untracked effects (notifications, nudges) report nothing.
            match event.filter(|_| s.state.pending.contains_key(&id)) {
                Some(ev) => Ok(Some(s.submit_locked(now, &[ev])?)),
                None => Ok(None),
            }
        })
    }

    pub fn mark(&mut self, id: u64, status: &str) -> Result<()> {
        self.conn.prepare_cached("UPDATE outbox SET status = ?2 WHERE id = ?1")?.execute(params![id as i64, status])?;
        Ok(())
    }

    pub fn retry_later(&mut self, id: u64, attempts: u32, next_at: Ts, error: &str) -> Result<()> {
        self.conn
            .prepare_cached("UPDATE outbox SET status = 'pending', attempts = ?2, next_at = ?3, error = ?4 WHERE id = ?1")?
            .execute(params![id as i64, attempts, next_at as i64, error])?;
        Ok(())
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
