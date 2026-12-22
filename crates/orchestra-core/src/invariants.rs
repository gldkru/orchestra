//! Safety invariants over a reachable state. The simulator checks every one
//! after every step; RFC 0003 states and justifies each.

use crate::model::*;
use crate::schedule::related;
use crate::state::{State, claims_overlap};
use crate::Config;
use std::collections::BTreeMap;

pub fn check(s: &State, cfg: &Config) -> Result<(), String> {
    claims(s)?;
    capacity(s, cfg)?;
    for (i, t) in s.tasks.iter().enumerate() {
        task(s, cfg, i as TaskIx, t).map_err(|e| format!("{} ({:?}): {e}", t.spec.key, t.phase))?;
    }
    sessions(s)?;
    lanes(s, cfg)?;
    Ok(())
}

/// I1 Claim exclusivity.
fn claims(s: &State) -> Result<(), String> {
    let holders: Vec<TaskIx> = (0..s.tasks.len() as TaskIx).filter(|ix| s.task(*ix).holds_claims()).collect();
    for (n, &a) in holders.iter().enumerate() {
        for &b in &holders[n + 1..] {
            let (ta, tb) = (s.task(a), s.task(b));
            let clash = ta.spec.claims.iter().any(|x| tb.spec.claims.iter().any(|y| claims_overlap(x, y)));
            if clash && !related(s, a, b) {
                return Err(format!("I1 claims overlap: {} and {}", ta.spec.key, tb.spec.key));
            }
        }
    }
    Ok(())
}

/// I2 Capacity: sessions and active sessions per pool, active per provider.
fn capacity(s: &State, cfg: &Config) -> Result<(), String> {
    let mut total: BTreeMap<&str, u32> = BTreeMap::new();
    let mut active: BTreeMap<&str, u32> = BTreeMap::new();
    let mut provider: BTreeMap<&str, u32> = BTreeMap::new();
    for x in s.sessions.values() {
        *total.entry(&x.pool).or_default() += 1;
        if x.is_active() {
            *active.entry(&x.pool).or_default() += 1;
            *provider.entry(&x.provider).or_default() += 1;
        }
    }
    for p in &cfg.pools {
        let (t, a) = (total.get(p.name.as_str()).copied().unwrap_or(0), active.get(p.name.as_str()).copied().unwrap_or(0));
        if t > p.max_sessions || a > p.max_active {
            return Err(format!("I2 pool {}: {t}/{} sessions, {a}/{} active", p.name, p.max_sessions, p.max_active));
        }
    }
    for p in &cfg.providers {
        let a = provider.get(p.name.as_str()).copied().unwrap_or(0);
        if a > p.max_active {
            return Err(format!("I2 provider {}: {a}/{} active", p.name, p.max_active));
        }
    }
    Ok(())
}

fn task(s: &State, cfg: &Config, ix: TaskIx, t: &Task) -> Result<(), String> {
    use Phase::*;
    let past_review = matches!(t.phase, Approved | AwaitingHuman | Enqueued | Landed);
    // I3 Review gate.
    if past_review && cfg.review.profile(t.spec.tier).is_some() && !t.review_passed {
        return Err("I3 past review without a pass".into());
    }
    if t.phase == Enqueued && t.enqueued_head != t.head {
        return Err("I3 enqueued head is not the reviewed one".into());
    }
    // I4 Ordering.
    if matches!(t.phase, Running | Starting | Provisioning | Enqueued | Landed) && t.after.iter().any(|d| s.task(*d).phase != Landed) {
        return Err("I4 started before dependencies landed".into());
    }
    if let Some(p) = t.stacked_on {
        let pp = s.task(p).phase;
        if t.phase == Enqueued && !matches!(pp, Enqueued | Landed) {
            return Err(format!("I4 enqueued while parent is {pp:?}"));
        }
        if t.phase == Landed && pp != Landed {
            return Err(format!("I4 landed while parent is {pp:?}"));
        }
    }
    // I6 Bounded effort.
    let e = &cfg.engine;
    if t.attempt > e.max_attempts || t.returns > e.max_returns + 1 || t.rejections > e.max_rejections + 1 || t.report_fixes > e.max_report_fixes + 1 {
        return Err(format!("I6 unbounded effort a{} r{} q{} f{}", t.attempt, t.returns, t.rejections, t.report_fixes));
    }
    // I8 Phase-local shape.
    let ok = match t.phase {
        Provisioning | Starting | Running => t.worker.is_some(),
        InReview => t.reviewer.is_some(),
        Enqueued => t.enqueued_head.is_some() && t.head.is_some(),
        Approved | AwaitingHuman | ReviewQueued => t.head.is_some(),
        Landed | Cancelled => t.worker.is_none() && t.reviewer.is_none() && t.workspace.is_none() && t.review_workspace.is_none(),
        Queued | WaitingAnswer | Escalated => true,
    };
    if !ok {
        return Err("I8 phase shape".into());
    }
    if t.reviewer.is_some() && t.phase != InReview {
        return Err("I8 reviewer outside review".into());
    }
    // I9 Human gate.
    if t.spec.human_gate && matches!(t.phase, Enqueued | Landed) && !t.human_approved {
        return Err("I9 human gate bypassed".into());
    }
    // I10 Every wait on a person is visible as an open decision.
    let open = |k: DecisionKind| s.decisions.iter().any(|d| d.open && d.task == Some(ix) && d.kind == k);
    let visible = match t.phase {
        Escalated => crate::flow::PARKING.into_iter().any(open),
        WaitingAnswer => open(DecisionKind::Question),
        AwaitingHuman => open(DecisionKind::HumanGate),
        _ => true,
    };
    if !visible {
        return Err("I10 waiting on a person without an open decision".into());
    }
    Ok(())
}

/// I7 Sessions belong to exactly the task slot that references them.
fn sessions(s: &State) -> Result<(), String> {
    for x in s.sessions.values() {
        let t = s.task(x.task);
        let slot = match x.role {
            Role::Worker => t.worker,
            Role::Reviewer => t.reviewer,
        };
        if slot != Some(x.id) || t.phase.is_terminal() {
            return Err(format!("I7 orphan session {} of {}", x.id, t.spec.key));
        }
        if x.role == Role::Worker && x.state == SessionState::Busy && t.phase != Phase::Running {
            return Err(format!("I7 busy worker {} while {:?}", x.id, t.phase));
        }
    }
    for t in &s.tasks {
        for id in [t.worker, t.reviewer].into_iter().flatten() {
            if !s.sessions.contains_key(&id) {
                return Err(format!("I7 {} points at missing session {id}", t.spec.key));
            }
        }
    }
    Ok(())
}

/// I5 Lanes: queue occupancy and the single holder.
fn lanes(s: &State, cfg: &Config) -> Result<(), String> {
    for lane in &cfg.lanes {
        let n = s.in_phase(Phase::Enqueued).filter(|ix| s.task(*ix).spec.lanes.contains(&lane.name)).count() as u32;
        if n > lane.max_enqueued {
            return Err(format!("I5 lane {}: {n} enqueued", lane.name));
        }
        if lane.next.is_some() {
            for ix in s.in_phase(Phase::Enqueued).filter(|ix| s.task(*ix).spec.lanes.contains(&lane.name)) {
                let t = s.task(ix);
                if s.lane_holder.get(&lane.name) != Some(&ix) || t.ordinals.get(&lane.name) != s.lane_next.get(&lane.name) {
                    return Err(format!("I5 lane {}: {} enqueued without holding the next ordinal", lane.name, t.spec.key));
                }
            }
        }
    }
    Ok(())
}
