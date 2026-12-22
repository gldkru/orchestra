//! Deterministic discrete-event simulator. A seeded fake world (agent
//! runtime, workspaces, merge queue, coordinator) answers every effect; the
//! engine runs unmodified. Invariants are checked after every step.
//!
//! Same scenario + seed = same trace hash, so metrics are golden-testable.

mod calibrate;
pub mod presets;
mod rng;
mod world;

pub use calibrate::{Calibration, Finding, MIN_SAMPLES, Stats, calibrate};
pub use rng::Rng;

use crate::model::*;
use crate::{Config, Event, Outgoing, State, admit, apply, invariants};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Fake-world behavior. Probabilities are in permille (exact integers).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Behavior {
    pub tick_secs: u64,
    /// Adapter latency for every effect result.
    pub latency_secs: u64,
    pub work_secs: u64,
    pub work_jitter_secs: u64,
    /// Any rework after a message (answer, return, rebase, renumber).
    pub rework_secs: u64,
    pub review_secs: u64,
    pub queue_secs: u64,
    pub coordinator_secs: u64,
    pub p_exit: u32,
    pub p_stall: u32,
    pub p_revive: u32,
    pub p_ask: u32,
    pub p_dirty: u32,
    pub p_over_budget: u32,
    pub p_return: u32,
    pub p_block: u32,
    pub p_conflict: u32,
    pub p_checks: u32,
    /// A rebase or renumber that changes the patch.
    pub p_new_patch: u32,
    /// A worker that spends more than any budget.
    pub p_over_cost: u32,
    pub p_effect_fail: u32,
    pub p_rate_limit: u32,
    pub p_idle_exit: u32,
    pub p_main_flake: u32,
    /// Deliver a runtime signal twice.
    pub p_duplicate: u32,
    /// Deliver a signal from a stopped or superseded session anyway.
    pub p_stale: u32,
    /// Coordinator retries an escalated task this many times, then cancels.
    pub retry_escalations: u32,
    pub horizon_secs: u64,
}

impl Default for Behavior {
    fn default() -> Self {
        Behavior {
            tick_secs: 60,
            latency_secs: 0,
            work_secs: 3600,
            work_jitter_secs: 0,
            rework_secs: 600,
            review_secs: 900,
            queue_secs: 1200,
            coordinator_secs: 300,
            p_exit: 0,
            p_stall: 0,
            p_revive: 0,
            p_ask: 0,
            p_dirty: 0,
            p_over_budget: 0,
            p_return: 0,
            p_block: 0,
            p_conflict: 0,
            p_checks: 0,
            p_new_patch: 0,
            p_over_cost: 0,
            p_effect_fail: 0,
            p_rate_limit: 0,
            p_idle_exit: 0,
            p_main_flake: 0,
            p_duplicate: 0,
            p_stale: 0,
            retry_escalations: 1,
            horizon_secs: 30 * 24 * 3600,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scenario {
    pub name: String,
    pub seed: u64,
    pub config: Config,
    pub tasks: Vec<TaskSpec>,
    pub behavior: Behavior,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Metrics {
    pub tasks: u32,
    pub landed: u32,
    pub cancelled: u32,
    pub makespan: Ts,
    pub lead_mean: Ts,
    pub lead_p50: Ts,
    pub lead_p95: Ts,
    pub lead_max: Ts,
    pub events: u64,
    pub effects: u64,
    pub worker_starts: u64,
    pub review_starts: u64,
    pub restarts: u64,
    pub nudges: u64,
    pub returns: u64,
    pub rejections: u64,
    pub renumbers: u64,
    pub decisions: BTreeMap<String, u32>,
    pub peak_active: BTreeMap<String, u32>,
    pub peak_sessions: BTreeMap<String, u32>,
    /// Integral of active / idle sessions over time (session-seconds).
    pub active_secs: u64,
    pub idle_secs: u64,
    /// Landing order per ordinal lane.
    pub lane_ordinals: BTreeMap<String, Vec<u32>>,
    pub notes: u64,
    pub trace: String,
}

/// Run to quiescence (every task landed or cancelled).
///
/// Errors on an invariant violation (safety) or on reaching the horizon
/// with live tasks (liveness), with the offending step in the message.
pub fn run(sc: &Scenario) -> Result<(State, Metrics), String> {
    run_with(sc, true)
}

/// `check = false` skips the per-step invariant checks (benchmarking).
pub fn run_with(sc: &Scenario, check: bool) -> Result<(State, Metrics), String> {
    run_checked(sc, |s, cfg| if check { invariants::check(s, cfg) } else { Ok(()) })
}

/// Run with `check` called after every applied event and every admission.
pub fn run_checked(sc: &Scenario, mut check: impl FnMut(&State, &Config) -> Result<(), String>) -> Result<(State, Metrics), String> {
    sc.config.validate()?;
    let mut w = world::World::new(sc);
    let mut s = State::new(&sc.config);
    let mut m = Metrics { tasks: sc.tasks.len() as u32, ..Default::default() };
    let mut hash = Fnv::default();
    let mut last_t = 0;
    w.push_event(0, Event::AddTasks { tasks: sc.tasks.clone() });
    w.push_tick(0);
    // Apply every event of an instant, then admit once: the scheduler sees
    // all completions and landings that happened at that instant.
    let mut dirty = false;
    loop {
        if dirty && w.peek_t().is_none_or(|t| t > last_t) {
            dirty = false;
            let out = admit(&mut s, &sc.config);
            check(&s, &sc.config).map_err(|e| format!("safety at t={last_t} after admission: {e}"))?;
            observe(&s, &mut m);
            emit(&mut w, &mut m, &mut hash, last_t, &out.effects);
            continue;
        }
        let Some((t, ev)) = w.next(&s) else { break };
        if t > sc.behavior.horizon_secs {
            return Err(format!("liveness: horizon {} reached; open tasks: {}", sc.behavior.horizon_secs, open_tasks(&s)));
        }
        integrate(&s, &mut m, t - last_t);
        last_t = t;
        let out = match apply(&mut s, &sc.config, t, &ev) {
            Ok(o) => o,
            Err(e) if !ev.is_command() => return Err(format!("signal refused at t={t}: {e}: {ev:?}")),
            Err(_) => continue, // a raced command (decision already closed)
        };
        dirty = true;
        m.events += 1;
        m.notes += out.notes.len() as u64;
        check(&s, &sc.config).map_err(|e| format!("safety at t={t} after {ev:?}: {e}"))?;
        emit(&mut w, &mut m, &mut hash, t, &out.effects);
        if s.count_phase(Phase::Landed) + s.count_phase(Phase::Cancelled) == s.tasks.len() {
            m.makespan = t;
            break;
        }
    }
    finish(&s, &mut m);
    m.trace = format!("{:016x}", hash.0);
    Ok((s, m))
}

fn emit(w: &mut world::World<'_>, m: &mut Metrics, hash: &mut Fnv, t: Ts, effects: &[Outgoing]) {
    for o in effects {
        m.effects += 1;
        hash.write(format!("{t}:{}:{:?}", o.id, o.effect).as_bytes());
        count(m, &o.effect);
        w.apply(t, o);
    }
}

/// Stuck tasks with what each waits on, its parent and lane holders.
fn open_tasks(s: &State) -> String {
    let parent = |t: &Task| t.stacked_on.map(|p| format!(" parent {}:{:?}", s.task(p).spec.key, s.task(p).phase)).unwrap_or_default();
    let open: Vec<String> = s
        .tasks
        .iter()
        .filter(|t| !t.phase.is_terminal())
        .take(8)
        .map(|t| format!("{}:{:?} waits on {}{}", t.spec.key, t.phase, crate::view::waiting_on(s, t), parent(t)))
        .collect();
    let holders: Vec<String> = s.lane_holder.iter().map(|(l, ix)| format!("{l}={}:{:?}", s.task(*ix).spec.key, s.task(*ix).phase)).collect();
    format!("{}; lane holders [{}]; lane next {:?}", open.join(", "), holders.join(", "), s.lane_next)
}

fn integrate(s: &State, m: &mut Metrics, dt: Ts) {
    let active = s.sessions.values().filter(|x| x.is_active()).count() as u64;
    m.active_secs += active * dt;
    m.idle_secs += (s.sessions.len() as u64 - active) * dt;
}

fn observe(s: &State, m: &mut Metrics) {
    let mut active: BTreeMap<&str, u32> = BTreeMap::new();
    let mut total: BTreeMap<&str, u32> = BTreeMap::new();
    for x in s.sessions.values() {
        *total.entry(&x.pool).or_default() += 1;
        if x.is_active() {
            *active.entry(&x.pool).or_default() += 1;
        }
    }
    for (pool, n) in active {
        let e = m.peak_active.entry(pool.to_string()).or_default();
        *e = (*e).max(n);
    }
    for (pool, n) in total {
        let e = m.peak_sessions.entry(pool.to_string()).or_default();
        *e = (*e).max(n);
    }
}

fn count(m: &mut Metrics, e: &crate::Effect) {
    use crate::Effect;
    match e {
        Effect::StartSession { role: Role::Worker, message, .. } => {
            m.worker_starts += 1;
            if matches!(message, Some(Message::Resume { .. })) {
                m.restarts += 1;
            }
        }
        Effect::StartSession { role: Role::Reviewer, .. } => m.review_starts += 1,
        Effect::Notify { kind, .. } => *m.decisions.entry(format!("{kind:?}")).or_default() += 1,
        _ => {}
    }
    let message = match e {
        Effect::SendMessage { message, .. } => Some(message),
        Effect::StartSession { message: Some(message), .. } => Some(message),
        _ => None,
    };
    match message {
        Some(Message::Nudge) => m.nudges += 1,
        Some(Message::Return { .. }) => m.returns += 1,
        Some(Message::Renumber { .. }) => m.renumbers += 1,
        Some(Message::Rejected { .. } | Message::Rebase { .. }) => m.rejections += 1,
        _ => {}
    }
}

fn finish(s: &State, m: &mut Metrics) {
    let mut leads: Vec<Ts> = s.tasks.iter().filter_map(|t| t.landed_at.map(|l| l - t.created)).collect();
    leads.sort_unstable();
    m.landed = leads.len() as u32;
    m.cancelled = s.tasks.iter().filter(|t| t.phase == Phase::Cancelled).count() as u32;
    if !leads.is_empty() {
        m.lead_mean = leads.iter().sum::<Ts>() / leads.len() as Ts;
        m.lead_p50 = leads[(leads.len() - 1) / 2];
        m.lead_p95 = leads[(leads.len() * 95).div_ceil(100) - 1];
        m.lead_max = *leads.last().expect("non-empty");
    }
    let mut landed: Vec<&Task> = s.tasks.iter().filter(|t| t.landed_at.is_some()).collect();
    landed.sort_by_key(|t| (t.landed_at, t.since));
    for t in landed {
        for lane in &t.spec.lanes {
            if let Some(o) = t.ordinals.get(lane) {
                m.lane_ordinals.entry(lane.clone()).or_default().push(*o);
            }
        }
    }
}

/// FNV-1a, 64-bit: a stable trace fingerprint without dependencies.
struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
}

impl Fnv {
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 ^= *b as u64;
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }
}
