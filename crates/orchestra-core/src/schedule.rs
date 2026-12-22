//! Admission (who starts next), merge-queue admission, parking and
//! watchdogs. Runs after every event.

use crate::event::Effect;
use crate::flow::{lost_reviewer, lost_worker, rework};
use crate::model::*;
use crate::reducer::stop_session;
use crate::state::{Pending, State, claims_overlap};
use crate::Config;
use std::collections::HashMap;

/// Phases whose tasks may hold claims (Queued only with a workspace).
const HOLDING: [Phase; 11] = [
    Phase::Queued,
    Phase::Provisioning,
    Phase::Starting,
    Phase::Running,
    Phase::WaitingAnswer,
    Phase::ReviewQueued,
    Phase::InReview,
    Phase::Approved,
    Phase::AwaitingHuman,
    Phase::Enqueued,
    Phase::Escalated,
];

/// Move approved work into the merge queue where gates allow. Runs after
/// every applied event: it needs no capacity, only ordering rules.
pub(crate) fn progress(s: &mut State, cfg: &Config) {
    if s.enqueue_held() {
        return;
    }
    let approved: Vec<TaskIx> = s.in_phase(Phase::Approved).collect();
    for ix in approved {
        try_enqueue(s, cfg, ix);
    }
}

pub(crate) fn admit(s: &mut State, cfg: &Config) {
    let mut cap = Capacity::new(s, cfg);
    if !cap.any_free() {
        return;
    }
    // Reviews first: they unblock finished work and hold the least state.
    let reviews: Vec<TaskIx> = s.in_phase(Phase::ReviewQueued).collect();
    for ix in reviews {
        let Some(profile) = cfg.review.profile(s.task(ix).spec.tier).map(str::to_string) else { continue };
        if reserve(s, cfg, &mut cap, &profile, true) {
            start_reviewer(s, cfg, ix, &profile);
        }
    }
    // Claim holders, collected once per pass: O(T + Q*H), not O(Q*T).
    let mut holders: Vec<TaskIx> = HOLDING
        .iter()
        .filter(|p| **p != Phase::Queued)
        .flat_map(|p| s.in_phase(*p))
        .chain(s.in_phase(Phase::Queued).filter(|ix| s.task(*ix).workspace.is_some()))
        .filter(|ix| !s.task(*ix).spec.claims.is_empty())
        .collect();
    let queued: Vec<TaskIx> = s.in_phase(Phase::Queued).collect();
    for ix in queued {
        if !cap.any_free() {
            break;
        }
        // Cheap capacity test before the dependency and claim scan.
        let t = s.task(ix);
        let profile = t.worker.map_or(t.profile.as_str(), |w| s.sessions[&w].profile.as_str());
        if !cap.free(cfg, profile) || !ready(s, ix, &holders) {
            continue;
        }
        match s.task(ix).worker {
            // An idle session waits with the rework: wake it.
            Some(w) => {
                let profile = s.sessions[&w].profile.clone();
                if reserve(s, cfg, &mut cap, &profile, false) {
                    wake(s, ix, w);
                }
            }
            None => {
                let profile = s.task(ix).profile.clone();
                if reserve(s, cfg, &mut cap, &profile, true) {
                    let fresh = s.task(ix).workspace.is_none();
                    start_worker(s, cfg, ix, &profile);
                    if fresh && !s.task(ix).spec.claims.is_empty() {
                        holders.push(ix);
                    }
                }
            }
        }
    }
}

/// Deliver the pending rework to the task's idle session.
fn wake(s: &mut State, ix: TaskIx, session: SessionId) {
    let now = s.now;
    let x = s.sessions.get_mut(&session).expect("idle session");
    x.state = SessionState::Busy;
    x.since = now;
    x.nudged = false;
    let handle = x.ext.clone().expect("idle session has a handle");
    let t = s.task(ix);
    let (task, message) = (t.spec.key.clone(), t.resume.clone().expect("rework carries a message"));
    s.emit(Effect::SendMessage { session, handle, task, message }, Pending::Message { task: ix, session });
    s.set_phase(ix, Phase::Running);
}

/// Dependencies met and claims free against `holders`.
fn ready(s: &State, ix: TaskIx, holders: &[TaskIx]) -> bool {
    let t = s.task(ix);
    if !t.after.iter().all(|d| s.task(*d).phase == Phase::Landed) {
        return false;
    }
    if let Some(p) = t.stacked_on
        && s.task(p).head.is_none()
    {
        return false;
    }
    if t.holds_claims() || t.spec.claims.is_empty() {
        return true;
    }
    !holders.iter().any(|&other| {
        let o = s.task(other);
        other != ix && t.spec.claims.iter().any(|a| o.spec.claims.iter().any(|b| claims_overlap(a, b))) && !related(s, ix, other)
    })
}

/// Stacked ancestors and descendants share files by construction.
pub(crate) fn related(s: &State, a: TaskIx, b: TaskIx) -> bool {
    let chain = |mut x: TaskIx, target: TaskIx| {
        while let Some(p) = s.task(x).stacked_on {
            if p == target {
                return true;
            }
            x = p;
        }
        false
    };
    chain(a, b) || chain(b, a)
}

/// Session counts for one scheduling pass, updated as slots are reserved.
struct Capacity {
    total: HashMap<String, u32>,
    active: HashMap<String, u32>,
    max_active: HashMap<String, u32>,
    provider: HashMap<String, u32>,
}

impl Capacity {
    fn new(s: &State, cfg: &Config) -> Self {
        let mut c = Capacity { total: HashMap::new(), active: HashMap::new(), max_active: HashMap::new(), provider: HashMap::new() };
        for p in &cfg.pools {
            c.total.insert(p.name.clone(), 0);
            c.active.insert(p.name.clone(), 0);
            // A pool under host pressure or an operator hold admits nothing.
            let closed = s.pressure.contains(&p.name) || s.held(&p.name);
            c.max_active.insert(p.name.clone(), if closed { 0 } else { p.max_active });
        }
        for x in s.sessions.values() {
            *c.total.entry(x.pool.clone()).or_default() += 1;
            if x.is_active() {
                *c.active.entry(x.pool.clone()).or_default() += 1;
                *c.provider.entry(x.provider.clone()).or_default() += 1;
            }
        }
        c
    }

    fn any_free(&self) -> bool {
        self.max_active.iter().any(|(pool, max)| self.active[pool] < *max)
    }

    /// The profile's pool has an active slot (other limits checked later).
    fn free(&self, cfg: &Config, profile: &str) -> bool {
        let pool = &cfg.profile(profile).expect("validated profile").pool;
        self.active[pool] < self.max_active[pool]
    }
}

/// Reserve an active slot for `profile`; with `new_session`, also a session
/// slot, parking an idle session if only the total cap is in the way.
fn reserve(s: &mut State, cfg: &Config, cap: &mut Capacity, profile: &str, new_session: bool) -> bool {
    let p = cfg.profile(profile).expect("validated profile");
    let pool = cfg.pool(&p.pool).expect("validated pool");
    if cap.active[&pool.name] >= cap.max_active[&pool.name] {
        return false;
    }
    if s.cooldown.get(&p.provider).is_some_and(|until| *until > s.now) {
        return false;
    }
    if let Some(limit) = cfg.provider_cap(&p.provider)
        && cap.provider.get(&p.provider).copied().unwrap_or(0) >= limit
    {
        return false;
    }
    if new_session {
        let total = cap.total.get_mut(&pool.name).expect("pool counted");
        if *total >= pool.max_sessions {
            if !park(s, cfg, &pool.name) {
                return false;
            }
            *total -= 1; // the parked session was idle: active is unchanged
        }
        *total += 1;
    }
    *cap.active.get_mut(&pool.name).expect("pool counted") += 1;
    *cap.provider.entry(p.provider.clone()).or_default() += 1;
    true
}

/// Stop the longest-idle worker session in `pool` idle past the threshold.
/// Its task keeps the workspace; a later restart resumes from there.
fn park(s: &mut State, cfg: &Config, pool: &str) -> bool {
    let limit = s.now.saturating_sub(cfg.engine.park_idle_after_secs);
    let victim = s
        .sessions
        .values()
        .filter(|x| x.pool == pool && x.state == SessionState::Idle && x.role == Role::Worker && x.since <= limit)
        .min_by_key(|x| (x.since, x.id))
        .map(|x| (x.id, x.task));
    let Some((id, task)) = victim else { return false };
    s.task_mut(task).worker = None;
    stop_session(s, id);
    true
}

fn new_session(s: &mut State, cfg: &Config, ix: TaskIx, role: Role, profile: &str) -> SessionId {
    let p = cfg.profile(profile).expect("validated profile");
    let id = s.next_session;
    s.next_session += 1;
    let session = Session {
        id,
        task: ix,
        role,
        profile: profile.to_string(),
        pool: p.pool.clone(),
        provider: p.provider.clone(),
        ext: None,
        state: SessionState::Starting,
        since: s.now,
        nudged: false,
    };
    s.sessions.insert(id, session);
    s.tally(profile).sessions += 1;
    id
}

fn start_worker(s: &mut State, cfg: &Config, ix: TaskIx, profile: &str) {
    let id = new_session(s, cfg, ix, Role::Worker, profile);
    s.task_mut(ix).worker = Some(id);
    if s.task(ix).workspace.is_some() {
        s.set_phase(ix, Phase::Starting);
        start_session(s, cfg, ix, id);
        return;
    }
    let t = s.task(ix);
    let base = t.stacked_on.map_or_else(|| cfg.engine.base_ref.clone(), |p| s.task(p).branch.clone());
    let effect = Effect::CreateWorkspace { task: t.spec.key.clone(), role: Role::Worker, branch: t.branch.clone(), base };
    let e = s.emit(effect, Pending::Workspace { task: ix, role: Role::Worker });
    s.task_mut(ix).pending = Some(e);
    s.set_phase(ix, Phase::Provisioning);
}

fn start_reviewer(s: &mut State, cfg: &Config, ix: TaskIx, profile: &str) {
    let id = new_session(s, cfg, ix, Role::Reviewer, profile);
    s.task_mut(ix).reviewer = Some(id);
    s.set_phase(ix, Phase::InReview);
    if s.task(ix).review_workspace.is_some() {
        start_session(s, cfg, ix, id);
        return;
    }
    let t = s.task(ix);
    let base = t.head.clone().unwrap_or_default();
    let effect = Effect::CreateWorkspace { task: t.spec.key.clone(), role: Role::Reviewer, branch: t.branch.clone(), base };
    s.emit(effect, Pending::Workspace { task: ix, role: Role::Reviewer });
}

/// Emit `StartSession` for a reserved session whose workspace exists.
pub(crate) fn start_session(s: &mut State, cfg: &Config, ix: TaskIx, id: SessionId) {
    let sess = &s.sessions[&id];
    let t = s.task(ix);
    let (role, workspace, message) = match sess.role {
        Role::Worker => (Role::Worker, t.workspace.clone(), t.resume.clone()),
        Role::Reviewer => (Role::Reviewer, t.review_workspace.clone(), None),
    };
    // Shared rules are attached by the engine, never pasted by hand.
    let shared: Vec<&String> = match role {
        Role::Worker => cfg.brief.include.iter().chain(cfg.brief.pool_include.iter().filter(|p| p.pool == sess.pool).flat_map(|p| &p.files)).collect(),
        Role::Reviewer => cfg.brief.review_include.iter().collect(),
    };
    let brief = shared.into_iter().chain(&t.spec.brief).cloned().collect();
    let effect = Effect::StartSession {
        session: id,
        task: t.spec.key.clone(),
        role,
        profile: sess.profile.clone(),
        pool: sess.pool.clone(),
        workspace: workspace.expect("workspace before session"),
        branch: t.branch.clone(),
        brief,
        message,
    };
    let e = s.emit(effect, Pending::Session { task: ix, session: id });
    s.task_mut(ix).pending = Some(e);
}

fn try_enqueue(s: &mut State, cfg: &Config, ix: TaskIx) {
    let t = s.task(ix);
    if t.spec.human_gate && !t.human_approved {
        let text = format!("approve {} at {} for the merge queue", t.spec.key, t.head.as_deref().unwrap_or_default());
        s.set_phase(ix, Phase::AwaitingHuman);
        s.decide(Some(ix), DecisionKind::HumanGate, text);
        return;
    }
    if let Some(p) = t.stacked_on {
        let parent = s.task(p);
        if !matches!(parent.phase, Phase::Enqueued | Phase::Landed) {
            return;
        }
        if parent.head.is_some() && t.base != parent.head {
            let onto = parent.branch.clone();
            rework(s, ix, Message::Rebase { onto, reason: "parent head changed".into() });
            return;
        }
    }
    for lane in &t.spec.lanes {
        let lc = cfg.lane(lane).expect("validated lane");
        if s.lane_holder.get(lane).is_some_and(|h| *h != ix) {
            return;
        }
        let busy = s.in_phase(Phase::Enqueued).filter(|o| s.task(*o).spec.lanes.contains(lane)).count();
        if busy as u32 >= lc.max_enqueued {
            return;
        }
    }
    // All lanes free: take the ordinal lanes, renumbering if stale.
    let ordinal_lanes: Vec<(String, u32)> =
        t.spec.lanes.iter().filter_map(|l| s.lane_next.get(l).map(|n| (l.clone(), *n))).collect();
    for (lane, _) in &ordinal_lanes {
        s.lane_holder.insert(lane.clone(), ix);
    }
    let t = s.task(ix);
    if let Some((lane, next)) = ordinal_lanes.into_iter().find(|(l, n)| t.ordinals.get(l) != Some(n)) {
        rework(s, ix, Message::Renumber { lane, to: next });
        return;
    }
    let priority = t.spec.priority.clone().unwrap_or_else(|| cfg.default_priority().to_string());
    let head = t.head.clone().expect("approved task has a head");
    let effect = Effect::Enqueue { task: t.spec.key.clone(), branch: t.branch.clone(), head: head.clone(), priority };
    s.task_mut(ix).enqueued_head = Some(head);
    s.emit(effect, Pending::Enqueue { task: ix });
    s.set_phase(ix, Phase::Enqueued);
    if cfg.engine.stop_worker_on_enqueue
        && let Some(w) = s.task_mut(ix).worker.take()
    {
        stop_session(s, w);
    }
}

/// Clock-driven checks: stalled sessions, silent merge queue, cooldowns.
pub(crate) fn watchdog(s: &mut State, cfg: &Config) {
    let now = s.now;
    let stall = cfg.engine.stall_secs;
    let mut nudge = Vec::new();
    let mut lost = Vec::new();
    for x in s.sessions.values() {
        if x.state == SessionState::Idle || now.saturating_sub(x.since) < stall {
            continue;
        }
        if x.state == SessionState::Busy && !x.nudged {
            nudge.push(x.id);
        } else {
            lost.push((x.task, x.role));
        }
    }
    for id in nudge {
        let x = s.sessions.get_mut(&id).expect("listed");
        x.nudged = true;
        x.since = now;
        let (task, handle) = (x.task, x.ext.clone().expect("busy session has a handle"));
        let key = s.task(task).spec.key.clone();
        s.emit(Effect::SendMessage { session: id, handle, task: key, message: Message::Nudge }, Pending::Fire);
    }
    for (ix, role) in lost {
        match role {
            Role::Worker => lost_worker(s, cfg, ix, "stalled"),
            Role::Reviewer => lost_reviewer(s, cfg, ix, "reviewer stalled"),
        }
    }
    let silent: Vec<TaskIx> = s.in_phase(Phase::Enqueued).filter(|ix| now.saturating_sub(s.task(*ix).since) >= cfg.engine.queue_silent_secs).collect();
    for ix in silent {
        let text = format!("merge queue silent on {} since {}", s.task(ix).branch, s.task(ix).since);
        s.decide(Some(ix), DecisionKind::QueueSilent, text);
    }
    s.cooldown.retain(|_, until| *until > now);
}
