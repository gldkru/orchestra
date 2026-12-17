//! Adoption: take over tasks that are already in flight under another
//! process (a hand-run coordinator, an earlier engine). The task enters at
//! the phase it has reached, with its live sessions and workspaces, and
//! from then on follows the engine like any other task.
//!
//! Every adopted state satisfies the invariants (RFC 0003 §2) or the whole
//! batch is refused; nothing is emitted except what the state implies
//! (e.g. an approved task that may enter the merge queue).

use crate::event::Adoption;
use crate::model::*;
use crate::schedule::related;
use crate::state::{State, claims_overlap};
use crate::{Config, reducer};

/// Where an adopted task stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdoptPhase {
    /// A worker is on it.
    Running,
    /// The worker asked a question nobody answered yet.
    WaitingAnswer,
    /// Reported done; review pending (`reviewer` set: review running).
    Review,
    /// Review passed (or not needed); waiting for the merge queue.
    Approved,
    /// In the merge queue at `head`.
    Enqueued,
}

pub(crate) fn adopt(s: &mut State, cfg: &Config, batch: &[Adoption]) -> Result<(), String> {
    for a in batch {
        check(cfg, a)?;
    }
    let base = s.tasks.len() as TaskIx;
    let specs: Vec<TaskSpec> = batch.iter().map(|a| a.task.clone()).collect();
    // Probe on a copy: dependency, claim and lane checks need the resolved
    // tasks; a refusal must leave `s` untouched.
    let mut probe = s.clone();
    reducer::add_tasks(&mut probe, cfg, &specs)?;
    for (i, a) in batch.iter().enumerate() {
        place(&mut probe, cfg, base + i as TaskIx, a);
    }
    for i in 0..batch.len() {
        consistent(&probe, cfg, base + i as TaskIx)?;
    }
    *s = probe;
    Ok(())
}

/// Shape checks that need only the adoption record.
fn check(cfg: &Config, a: &Adoption) -> Result<(), String> {
    let key = &a.task.key;
    let need = |ok: bool, what: &str| if ok { Ok(()) } else { Err(format!("{key}: adopting as {:?} needs {what}", a.phase)) };
    match a.phase {
        AdoptPhase::Running => need(a.workspace.is_some() && a.worker.is_some(), "workspace and worker")?,
        AdoptPhase::WaitingAnswer => need(a.workspace.is_some() && a.question.is_some(), "workspace and question")?,
        AdoptPhase::Review => {
            need(a.head.is_some(), "head")?;
            need(cfg.review.profile(a.task.tier).is_some(), "a tier with review")?;
        }
        AdoptPhase::Approved | AdoptPhase::Enqueued => need(a.head.is_some(), "head")?,
    }
    if a.reviewer.is_some() && a.phase != AdoptPhase::Review {
        return Err(format!("{key}: a reviewer only exists in review"));
    }
    if a.phase == AdoptPhase::Enqueued && a.task.lanes.iter().any(|l| cfg.lane(l).is_some_and(|c| c.next.is_some())) {
        return Err(format!("{key}: an enqueued task keeps its hand-assigned ordinal; adopt it without ordinal lanes"));
    }
    Ok(())
}

fn session(s: &mut State, cfg: &Config, ix: TaskIx, role: Role, profile: &str, handle: &str, state: SessionState) -> SessionId {
    let p = cfg.profile(profile).expect("validated profile");
    let id = s.next_session;
    s.next_session += 1;
    let now = s.now;
    let x = Session {
        id,
        task: ix,
        role,
        profile: profile.to_string(),
        pool: p.pool.clone(),
        provider: p.provider.clone(),
        ext: Some(handle.to_string()),
        state,
        since: now,
        nudged: false,
    };
    s.sessions.insert(id, x);
    id
}

fn place(s: &mut State, cfg: &Config, ix: TaskIx, a: &Adoption) {
    let profile = s.task(ix).profile.clone();
    let worker_state = if a.phase == AdoptPhase::Running { SessionState::Busy } else { SessionState::Idle };
    let worker = a.worker.as_deref().map(|h| session(s, cfg, ix, Role::Worker, &profile, h, worker_state));
    let reviewer = a.reviewer.as_deref().map(|h| {
        let p = cfg.review.profile(a.task.tier).expect("checked").to_string();
        session(s, cfg, ix, Role::Reviewer, &p, h, SessionState::Busy)
    });
    let t = s.task_mut(ix);
    t.worker = worker;
    t.reviewer = reviewer;
    t.workspace = a.workspace.clone();
    t.review_workspace = a.review_workspace.clone();
    t.head = a.head.clone();
    t.base = a.base.clone();
    t.ordinals = a.ordinals.clone();
    let passed = matches!(a.phase, AdoptPhase::Approved | AdoptPhase::Enqueued);
    t.review_passed = passed;
    t.human_approved = passed && a.task.human_gate;
    let phase = match a.phase {
        AdoptPhase::Running => Phase::Running,
        AdoptPhase::WaitingAnswer => Phase::WaitingAnswer,
        AdoptPhase::Review if reviewer.is_some() => Phase::InReview,
        AdoptPhase::Review => Phase::ReviewQueued,
        AdoptPhase::Approved => Phase::Approved,
        AdoptPhase::Enqueued => {
            t.enqueued_head = a.head.clone();
            Phase::Enqueued
        }
    };
    s.set_phase(ix, phase);
    if let Some(q) = &a.question {
        s.decide(Some(ix), DecisionKind::Question, q.clone());
    }
}

/// Invariants the adopted task must satisfy against everything else.
fn consistent(s: &State, cfg: &Config, ix: TaskIx) -> Result<(), String> {
    let t = s.task(ix);
    let key = &t.spec.key;
    let started = t.phase != Phase::Queued;
    if started && t.after.iter().any(|d| s.task(*d).phase != Phase::Landed) {
        return Err(format!("{key}: in flight before its `after` dependencies landed; adopt it without them"));
    }
    if let Some(p) = t.stacked_on
        && t.phase == Phase::Enqueued
        && !matches!(s.task(p).phase, Phase::Enqueued | Phase::Landed)
    {
        return Err(format!("{key}: enqueued while its parent {} is not", s.task(p).spec.key));
    }
    if t.holds_claims() {
        for other in (0..s.tasks.len() as TaskIx).filter(|o| *o != ix) {
            let o = s.task(other);
            if o.holds_claims()
                && !related(s, ix, other)
                && t.spec.claims.iter().any(|a| o.spec.claims.iter().any(|b| claims_overlap(a, b)))
            {
                return Err(format!("{key}: claims overlap {}", o.spec.key));
            }
        }
    }
    for lane in t.spec.lanes.iter().filter(|_| t.phase == Phase::Enqueued) {
        let max = cfg.lane(lane).expect("validated lane").max_enqueued as usize;
        if s.in_phase(Phase::Enqueued).filter(|o| s.task(*o).spec.lanes.contains(lane)).count() > max {
            return Err(format!("{key}: lane {lane} already has {max} enqueued"));
        }
    }
    Ok(())
}
