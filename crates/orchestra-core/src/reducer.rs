//! `step`: the single entry point. Commands are validated before any
//! mutation; signals are applied or noted as stale, never refused.

use crate::event::{Event, Outcome, Resolution};
use crate::model::*;
use crate::state::{Pending, State};
use crate::{Config, flow, schedule};
use std::collections::{BTreeMap, HashMap};

/// Apply one event at time `now`, then admit work: `apply` + `admit`.
pub fn step(s: &mut State, cfg: &Config, now: Ts, ev: &Event) -> Result<Outcome, String> {
    let mut out = apply(s, cfg, now, ev)?;
    out.effects.extend(admit(s, cfg).effects);
    Ok(out)
}

/// Apply one event at time `now` without admitting new sessions.
///
/// Batching several `apply` calls before one `admit` lets simultaneous
/// events (a completion and the landing it triggers) all be visible to the
/// scheduler, which is what list-scheduling optimality assumes.
///
/// Deterministic: equal `(state, cfg, now, event)` give equal results.
/// Time is monotonic: a `now` older than the state clock is clamped.
pub fn apply(s: &mut State, cfg: &Config, now: Ts, ev: &Event) -> Result<Outcome, String> {
    let before = s.now;
    // A refused command leaves the state exactly as it was, clock included,
    // so an event log of accepted events replays to the same state.
    apply_inner(s, cfg, now, ev).inspect_err(|_| s.now = before)
}

fn apply_inner(s: &mut State, cfg: &Config, now: Ts, ev: &Event) -> Result<Outcome, String> {
    s.now = s.now.max(now);
    s.out.clear();
    let mut notes = Vec::new();
    match ev {
        Event::AddTasks { tasks } => add_tasks(s, cfg, tasks)?,
        Event::Adopt { tasks } => crate::adopt::adopt(s, cfg, tasks)?,
        Event::Cancel { task } => {
            let ix = live_task(s, task)?;
            flow::cancel(s, ix, "cancelled by coordinator");
        }
        Event::Revise { task, text } => revise(s, task, text)?,
        Event::Answer { task, text } => answer(s, task, text)?,
        Event::Approve { task } => approve(s, task)?,
        Event::Resolve { decision, resolution } => resolve(s, cfg, *decision, resolution)?,
        Event::Hold { name, pool, enqueue, reason } => {
            if pool.as_deref().is_some_and(|p| cfg.pool(p).is_none()) {
                return Err(format!("unknown pool {pool:?}"));
            }
            let hold = Hold { name: name.clone(), pool: pool.clone(), enqueue: *enqueue, reason: reason.clone(), since: s.now };
            s.holds.insert(name.clone(), hold);
        }
        Event::Release { name } => {
            s.holds.remove(name).ok_or_else(|| format!("no hold {name}"))?;
        }
        Event::Tick => schedule::watchdog(s, cfg),
        signal => flow::signal(s, cfg, signal, &mut notes),
    }
    schedule::progress(s, cfg);
    s.flush();
    Ok(Outcome { effects: std::mem::take(&mut s.out), notes })
}

/// Start reviewers and workers into free capacity, highest priority first.
pub fn admit(s: &mut State, cfg: &Config) -> Outcome {
    s.out.clear();
    schedule::admit(s, cfg);
    s.flush();
    Outcome { effects: std::mem::take(&mut s.out), notes: Vec::new() }
}

fn live_task(s: &State, key: &str) -> Result<TaskIx, String> {
    let ix = s.task_ix(key).ok_or_else(|| format!("unknown task {key}"))?;
    if s.task(ix).phase.is_terminal() {
        return Err(format!("task {key} is {:?}", s.task(ix).phase));
    }
    Ok(ix)
}

pub(crate) fn add_tasks(s: &mut State, cfg: &Config, specs: &[TaskSpec]) -> Result<(), String> {
    let base = s.tasks.len() as TaskIx;
    let mut batch: HashMap<&str, TaskIx> = HashMap::new();
    for (i, spec) in specs.iter().enumerate() {
        if spec.key.is_empty() || s.task_ix(&spec.key).is_some() || batch.insert(&spec.key, base + i as TaskIx).is_some() {
            return Err(format!("task key {:?} is empty or taken", spec.key));
        }
    }
    let resolve = |k: &str| s.task_ix(k).or_else(|| batch.get(k).copied()).ok_or_else(|| format!("unknown task {k}"));
    let mut resolved = Vec::with_capacity(specs.len());
    let mut branches = BTreeMap::new();
    for spec in specs {
        let after = spec.after.iter().map(|k| resolve(k)).collect::<Result<Vec<_>, _>>()?;
        let stacked = spec.stacked_on.as_deref().map(resolve).transpose()?;
        let priority = spec.priority.as_deref().unwrap_or(cfg.default_priority());
        let rank = cfg.rank(priority).ok_or_else(|| format!("{}: unknown priority {priority}", spec.key))?;
        let profile = spec.profile.clone().unwrap_or_else(|| cfg.route(spec.tier, &spec.kind).to_string());
        if cfg.profile(&profile).is_none() {
            return Err(format!("{}: unknown profile {profile}", spec.key));
        }
        let reviewer = cfg.review.profile(spec.tier);
        if !cfg.capable(&profile, &spec.requires) || reviewer.is_some_and(|r| !cfg.capable(r, &spec.requires)) {
            return Err(format!("{}: no pool offers {:?} for its worker or reviewer", spec.key, spec.requires));
        }
        if let Some(l) = spec.lanes.iter().find(|l| cfg.lane(l).is_none()) {
            return Err(format!("{}: unknown lane {l}", spec.key));
        }
        if spec.claims.iter().any(String::is_empty) {
            return Err(format!("{}: empty claim", spec.key));
        }
        let branch = spec.branch.clone().unwrap_or_else(|| format!("{}{}", cfg.engine.branch_prefix, spec.key));
        if s.branch_ix(&branch).is_some() || branches.insert(branch.clone(), ()).is_some() {
            return Err(format!("{}: branch {branch} is taken", spec.key));
        }
        if let Some(d) = after.iter().chain(&stacked).find(|d| **d < base && s.task(**d).phase == Phase::Cancelled) {
            return Err(format!("{}: dependency {} is cancelled", spec.key, s.task(*d).spec.key));
        }
        resolved.push((after, stacked, rank, profile, branch));
    }
    // Existing tasks never point at new ones, so a cycle lies inside the batch.
    let deps = |i: usize| {
        let (after, stacked, ..) = &resolved[i];
        after.iter().chain(stacked).filter(|d| **d >= base).map(|d| (*d - base) as usize).collect::<Vec<_>>()
    };
    let mut color = vec![0u8; specs.len()];
    for root in 0..specs.len() {
        let mut stack = vec![(root, false)];
        while let Some((n, done)) = stack.pop() {
            if done {
                color[n] = 2;
                continue;
            }
            match color[n] {
                1 => return Err(format!("dependency cycle through {}", specs[n].key)),
                2 => continue,
                _ => {}
            }
            color[n] = 1;
            stack.push((n, true));
            for d in deps(n) {
                if color[d] == 1 {
                    return Err(format!("dependency cycle through {}", specs[d].key));
                }
                if color[d] == 0 {
                    stack.push((d, false));
                }
            }
        }
    }
    let now = s.now;
    for (spec, (after, stacked_on, rank, profile, branch)) in specs.iter().zip(resolved) {
        s.insert_task(Task {
            spec: spec.clone(),
            after,
            stacked_on,
            branch,
            rank,
            level: 0,
            phase: Phase::Queued,
            created: now,
            since: now,
            attempt: 0,
            returns: 0,
            rejections: 0,
            review_attempt: 0,
            report_fixes: 0,
            profile,
            worker: None,
            reviewer: None,
            workspace: None,
            review_workspace: None,
            pending: None,
            head: None,
            base: None,
            enqueued_head: None,
            ordinals: BTreeMap::new(),
            resume: None,
            revision: None,
            review_passed: false,
            human_approved: false,
            outside_claims: vec![],
            budget_accepted: false,
            spent: BTreeMap::new(),
            cost_granted: 0,
            time_in: BTreeMap::new(),
            handover: None,
            handover_secs: 0,
            escalated_from: None,
            landed_at: None,
        });
    }
    s.recompute_levels();
    Ok(())
}

fn revise(s: &mut State, key: &str, text: &str) -> Result<(), String> {
    let ix = s.task_ix(key).ok_or_else(|| format!("unknown task {key}: add it with `add`"))?;
    match s.task(ix).phase {
        phase @ (Phase::Landed | Phase::Cancelled) => Err(format!("task {key} is {phase:?}: add a new task for the change")),
        Phase::Escalated => {
            let d = s.decisions.iter().find(|d| d.open && d.task == Some(ix) && flow::PARKING.contains(&d.kind));
            let id = d.expect("an escalated task has an open decision").id;
            Err(format!("task {key} is escalated: resolve decision {id} first, then revise"))
        }
        _ => {
            flow::revise(s, ix, text);
            Ok(())
        }
    }
}

fn answer(s: &mut State, key: &str, text: &str) -> Result<(), String> {
    let ix = live_task(s, key)?;
    if s.task(ix).phase != Phase::WaitingAnswer {
        return Err(format!("task {key} has no open question"));
    }
    s.close_decisions(ix, &[DecisionKind::Question]);
    flow::rework(s, ix, Message::Answer { text: text.to_string() });
    Ok(())
}

fn approve(s: &mut State, key: &str) -> Result<(), String> {
    let ix = live_task(s, key)?;
    if !s.task(ix).spec.human_gate {
        return Err(format!("task {key} has no human gate"));
    }
    let phase = s.task(ix).phase;
    if !matches!(phase, Phase::ReviewQueued | Phase::InReview | Phase::Approved | Phase::AwaitingHuman) {
        return Err(format!("task {key} is {phase:?}: there is no finished work to approve"));
    }
    s.task_mut(ix).human_approved = true;
    s.close_decisions(ix, &[DecisionKind::HumanGate]);
    if s.task(ix).phase == Phase::AwaitingHuman {
        s.set_phase(ix, Phase::Approved);
    }
    Ok(())
}

fn resolve(s: &mut State, cfg: &Config, id: DecisionId, r: &Resolution) -> Result<(), String> {
    let d = s.decisions.get((id as usize).wrapping_sub(1)).filter(|d| d.open).ok_or_else(|| format!("no open decision {id}"))?;
    let (kind, task) = (d.kind, d.task);
    let escalated = task.filter(|ix| s.task(*ix).phase == Phase::Escalated);
    // Neither a retry nor an accept can revive a cancelled dependency: the
    // task would wait forever. Only cancelling it is left.
    if let Some(ix) = escalated.filter(|_| matches!(r, Resolution::Retry { .. } | Resolution::Accept | Resolution::Return { .. })) {
        let t = s.task(ix);
        if let Some(d) = t.after.iter().chain(&t.stacked_on).find(|d| s.task(**d).phase == Phase::Cancelled) {
            return Err(format!("dependency {} is cancelled; cancel this task instead", s.task(*d).spec.key));
        }
    }
    match (r, escalated) {
        (Resolution::Dismiss, _) if matches!(kind, DecisionKind::MainFlake | DecisionKind::Leak | DecisionKind::QueueSilent) => {}
        (Resolution::Cancel, _) => {
            let ix = task.ok_or("decision has no task")?;
            live_task(s, &s.task(ix).spec.key.clone())?;
            flow::cancel(s, ix, "cancelled by decision");
        }
        (Resolution::Retry { profile }, Some(ix)) => {
            if let Some(p) = profile.as_deref().filter(|p| cfg.profile(p).is_none()) {
                return Err(format!("unknown profile {p}"));
            }
            flow::retry(s, ix, profile.clone(), kind);
        }
        (Resolution::Retry { .. }, None) if kind == DecisionKind::QueueSilent => {
            let ix = task.ok_or("decision has no task")?;
            flow::requeue(s, ix);
        }
        (Resolution::Accept, Some(ix)) => flow::accept(s, cfg, ix, kind)?,
        (Resolution::Return { findings, profile }, Some(ix)) => {
            if let Some(p) = profile.as_deref() {
                if cfg.profile(p).is_none() {
                    return Err(format!("unknown profile {p}"));
                }
                if !cfg.capable(p, &s.task(ix).spec.requires) {
                    return Err(format!("profile {p}: its pool lacks {:?}", s.task(ix).spec.requires));
                }
            }
            flow::send_back(s, cfg, ix, findings, profile.as_deref());
        }
        _ => return Err(format!("resolution {r:?} does not apply to {kind:?}")),
    }
    if let Some(d) = s.decision_mut(id) {
        d.open = false;
    }
    Ok(())
}

/// Stop a session if it was ever started. Shared by flow and schedule.
/// A worker whose task continues gets a checkpoint request.
pub(crate) fn stop_session(s: &mut State, id: SessionId) {
    if let Some(sess) = s.sessions.remove(&id)
        && let Some(handle) = sess.ext
    {
        let t = s.task(sess.task);
        // Reported and validated work is committed: no checkpoint needed.
        let committed = matches!(t.phase, Phase::Approved | Phase::AwaitingHuman | Phase::Enqueued);
        let checkpoint = sess.role == Role::Worker && !t.phase.is_terminal() && !committed;
        let task = t.spec.key.clone();
        s.emit(crate::Effect::StopSession { session: id, handle, task, checkpoint }, Pending::Stop { session: id });
    }
}
