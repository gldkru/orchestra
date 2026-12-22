//! The fake environment: answers effects with seeded, delayed signals.

use super::{Behavior, Rng, Scenario};
use crate::event::{Effect, Event, Outgoing, Rejection, Report, Resolution, Verdict};
use crate::model::*;
use crate::State;
use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap};

/// A scheduled delivery. `guard` drops it if its session was stopped or
/// re-planned meanwhile (unless the stale-delivery fault fires).
struct Item {
    t: Ts,
    seq: u64,
    guard: Option<(SessionId, u32)>,
    what: What,
}

enum What {
    Event(Event),
    Tick,
    Report { session: SessionId, dirty: bool, over_budget: bool },
    Land { branch: String, head: String, generation: u32 },
    Decide { decision: DecisionId, kind: DecisionKind, task: Option<String> },
}

impl PartialEq for Item {
    fn eq(&self, o: &Self) -> bool {
        (self.t, self.seq) == (o.t, o.seq)
    }
}
impl Eq for Item {}
impl PartialOrd for Item {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Item {
    fn cmp(&self, o: &Self) -> Ordering {
        (self.t, self.seq).cmp(&(o.t, o.seq))
    }
}

struct Sess {
    epoch: u32,
    alive: bool,
    stalled: bool,
}

pub(super) struct World<'a> {
    b: &'a Behavior,
    cfg: &'a crate::Config,
    rng: Rng,
    heap: BinaryHeap<Reverse<Item>>,
    seq: u64,
    sessions: HashMap<SessionId, Sess>,
    queue_gen: HashMap<String, u32>,
    heads: u64,
    retries: HashMap<String, u32>,
    /// Only grows, so each report is above the task's last grant.
    cents: u32,
}

impl<'a> World<'a> {
    pub fn new(sc: &'a Scenario) -> Self {
        World {
            b: &sc.behavior,
            cfg: &sc.config,
            rng: Rng::new(sc.seed),
            heap: BinaryHeap::new(),
            seq: 0,
            sessions: HashMap::new(),
            queue_gen: HashMap::new(),
            heads: 0,
            retries: HashMap::new(),
            cents: 0,
        }
    }

    fn push(&mut self, t: Ts, guard: Option<(SessionId, u32)>, what: What) {
        self.seq += 1;
        self.heap.push(Reverse(Item { t, seq: self.seq, guard, what }));
    }

    pub fn push_event(&mut self, t: Ts, ev: Event) {
        self.push(t, None, What::Event(ev));
    }

    pub fn push_tick(&mut self, t: Ts) {
        self.push(t, None, What::Tick);
    }

    pub fn peek_t(&self) -> Option<Ts> {
        self.heap.peek().map(|Reverse(i)| i.t)
    }

    /// Next deliverable event, resolving world-side items on the way.
    pub fn next(&mut self, s: &State) -> Option<(Ts, Event)> {
        while let Some(Reverse(item)) = self.heap.pop() {
            let t = item.t;
            if let Some((id, epoch)) = item.guard {
                let current = self.sessions.get(&id).is_some_and(|x| x.alive && x.epoch == epoch);
                if !current && !self.rng.chance(self.b.p_stale) {
                    continue;
                }
            }
            let ev = match item.what {
                What::Event(ev) => ev,
                What::Tick => {
                    self.push_tick(t + self.b.tick_secs);
                    Event::Tick
                }
                What::Report { session, dirty, over_budget } => {
                    // No draw without the fault: other streams stay as they are.
                    let new_patch = self.b.p_new_patch > 0 && self.rng.chance(self.b.p_new_patch);
                    report(s, session, dirty, over_budget, new_patch, &mut self.heads)
                }
                What::Land { branch, head, generation } => match self.land(s, t, branch, head, generation) {
                    Some(ev) => ev,
                    None => continue,
                },
                What::Decide { decision, kind, task } => match self.decide(s, decision, kind, task) {
                    Some(ev) => ev,
                    None => continue,
                },
            };
            if is_signal(&ev) && self.rng.chance(self.b.p_duplicate) {
                self.push(t, None, What::Event(ev.clone()));
            }
            return Some((t, ev));
        }
        None
    }

    pub fn apply(&mut self, t: Ts, o: &Outgoing) {
        let b = self.b;
        let at = t + b.latency_secs;
        let ok = |handle: Option<String>| Event::EffectOk { effect: o.id, handle };
        let failed = || Event::EffectFailed { effect: o.id, error: "injected".into() };
        match &o.effect {
            Effect::CreateWorkspace { .. } => {
                let ev = if self.rng.chance(b.p_effect_fail) { failed() } else { ok(Some(format!("ws{}", o.id))) };
                self.push_event(at, ev);
            }
            Effect::StartSession { session, role, profile, message, .. } => {
                let provider = self.cfg.profile(profile).map(|p| p.provider.clone()).unwrap_or_default();
                if self.rng.chance(b.p_rate_limit) {
                    self.push_event(at, Event::RateLimited { provider, until: at + 600 });
                    self.push_event(at, failed());
                    return;
                }
                if self.rng.chance(b.p_effect_fail) {
                    self.push_event(at, failed());
                    return;
                }
                self.push_event(at, ok(Some(format!("s{session}"))));
                self.sessions.insert(*session, Sess { epoch: 0, alive: true, stalled: false });
                match role {
                    Role::Worker => self.plan_worker(*session, at, message.as_ref()),
                    Role::Reviewer => self.plan_reviewer(*session, at),
                }
            }
            Effect::SendMessage { session, message, .. } => {
                self.push_event(at, ok(None));
                let Some(x) = self.sessions.get(session).filter(|x| x.alive) else { return };
                let (stalled, epoch) = (x.stalled, x.epoch);
                match message {
                    Message::Nudge if stalled => {
                        if self.rng.chance(b.p_revive) {
                            self.push(at, Some((*session, epoch)), What::Event(Event::Heartbeat { session: *session }));
                            self.plan_worker(*session, at, Some(&Message::Nudge));
                        }
                    }
                    Message::Nudge => self.push(at, Some((*session, epoch)), What::Event(Event::Heartbeat { session: *session })),
                    m => self.plan_worker(*session, at, Some(m)),
                }
            }
            Effect::StopSession { session, .. } => {
                if let Some(x) = self.sessions.get_mut(session) {
                    x.alive = false;
                }
                self.push_event(at, ok(None));
            }
            Effect::RemoveWorkspace { .. } => self.push_event(at, ok(None)),
            Effect::Enqueue { branch, head, .. } => {
                self.push_event(at, ok(None));
                let generation = self.queue_gen.entry(branch.clone()).or_default();
                *generation += 1;
                let generation = *generation;
                self.push(at + b.queue_secs, None, What::Land { branch: branch.clone(), head: head.clone(), generation });
            }
            Effect::Dequeue { branch, .. } => *self.queue_gen.entry(branch.clone()).or_default() += 1,
            Effect::Notify { decision, kind, task, .. } => {
                let what = What::Decide { decision: *decision, kind: *kind, task: task.clone() };
                self.push(t + b.coordinator_secs, None, what);
            }
        }
    }

    fn plan_worker(&mut self, session: SessionId, t: Ts, message: Option<&Message>) {
        let b = self.b;
        let fresh = matches!(message, None | Some(Message::Resume { .. }));
        let dur = if fresh { b.work_secs + self.rng.below(b.work_jitter_secs + 1) } else { b.rework_secs };
        let x = self.sessions.get_mut(&session).expect("planned session");
        x.epoch += 1;
        x.stalled = false;
        let guard = Some((session, x.epoch));
        let answered = matches!(message, Some(Message::Answer { .. }));
        // Draw every fault so the stream does not depend on which fires.
        let (exit, stall, ask) = (self.rng.chance(b.p_exit), self.rng.chance(b.p_stall), self.rng.chance(b.p_ask));
        let (dirty, over_budget) = (self.rng.chance(b.p_dirty), self.rng.chance(b.p_over_budget));
        if b.p_over_cost > 0 && self.rng.chance(b.p_over_cost) {
            self.cents += 1000;
            self.push(t + dur / 4, guard, What::Event(Event::Usage { session, cents: self.cents }));
        }
        if exit {
            self.push(t + dur / 2, guard, What::Event(Event::Exited { session, reason: "injected".into() }));
        } else if stall {
            self.sessions.get_mut(&session).expect("planned").stalled = true;
        } else if ask && !answered {
            self.push(t + dur / 2, guard, What::Event(Event::Ask { session, question: "which way?".into() }));
        } else {
            self.push(t + dur, guard, What::Report { session, dirty, over_budget });
            if self.rng.chance(b.p_idle_exit) {
                let guard_after = Some((session, x_epoch(&self.sessions, session)));
                self.push(t + dur + 1, guard_after, What::Event(Event::Exited { session, reason: "finished".into() }));
            }
        }
    }

    fn plan_reviewer(&mut self, session: SessionId, t: Ts) {
        let b = self.b;
        let epoch = self.sessions[&session].epoch;
        let (exit, block, ret) = (self.rng.chance(b.p_exit), self.rng.chance(b.p_block), self.rng.chance(b.p_return));
        let ev = if exit {
            Event::Exited { session, reason: "injected".into() }
        } else {
            let verdict = if block {
                Verdict::Block { reason: "risk".into() }
            } else if ret {
                Verdict::Return { findings: "fix".into() }
            } else {
                Verdict::Pass
            };
            Event::Verdict { session, head: None, verdict }
        };
        self.push(t + b.review_secs, Some((session, epoch)), What::Event(ev));
    }

    fn land(&mut self, s: &State, t: Ts, branch: String, head: String, generation: u32) -> Option<Event> {
        if self.queue_gen.get(&branch) != Some(&generation) {
            return None;
        }
        let ix = s.branch_ix(&branch)?;
        // A stacked branch carries its parent's commits: it lands with or
        // after the parent, never before.
        if let Some(p) = s.task(ix).stacked_on
            && s.task(p).phase != Phase::Landed
        {
            self.push(t + (self.b.queue_secs / 4).max(1), None, What::Land { branch, head, generation });
            return None;
        }
        let (conflict, checks, flake) = (self.rng.chance(self.b.p_conflict), self.rng.chance(self.b.p_checks), self.rng.chance(self.b.p_main_flake));
        if flake {
            self.push_event(t, Event::MainFlake { test: format!("flaky::{}", t % 7) });
        }
        Some(if conflict {
            Event::Rejected { branch, head, reason: Rejection::Conflict { files: vec!["Cargo.lock".into()] } }
        } else if checks {
            Event::Rejected { branch, head, reason: Rejection::Checks { log: "test failed".into() } }
        } else {
            Event::Landed { branch, head, main: Some(format!("m{t}")) }
        })
    }

    /// The simulated coordinator: answers, accepts, approves, retries a
    /// bounded number of times, then cancels.
    fn decide(&mut self, s: &State, id: DecisionId, kind: DecisionKind, task: Option<String>) -> Option<Event> {
        if !s.decisions.get(id as usize - 1)?.open {
            return None;
        }
        let resolve = |resolution| Some(Event::Resolve { decision: id, resolution });
        if let Some(ix) = task.as_deref().and_then(|k| s.task_ix(k)) {
            let t = s.task(ix);
            if t.phase == Phase::Escalated && t.after.iter().chain(&t.stacked_on).any(|d| s.task(*d).phase == Phase::Cancelled) {
                return resolve(Resolution::Cancel);
            }
        }
        match kind {
            DecisionKind::Question => Some(Event::Answer { task: task?, text: "do the simple thing".into() }),
            DecisionKind::BudgetExceeded | DecisionKind::CostExceeded | DecisionKind::LandedOther => resolve(Resolution::Accept),
            DecisionKind::HumanGate => Some(Event::Approve { task: task? }),
            DecisionKind::Escalation => {
                let n = self.retries.entry(task?).or_default();
                *n += 1;
                if *n <= self.b.retry_escalations {
                    resolve(Resolution::Retry { profile: None })
                } else {
                    resolve(Resolution::Cancel)
                }
            }
            DecisionKind::MainFlake | DecisionKind::Leak | DecisionKind::QueueSilent => resolve(Resolution::Dismiss),
        }
    }
}

fn x_epoch(sessions: &HashMap<SessionId, Sess>, id: SessionId) -> u32 {
    sessions[&id].epoch
}

fn is_signal(ev: &Event) -> bool {
    matches!(
        ev,
        Event::Done { .. } | Event::Ask { .. } | Event::Heartbeat { .. } | Event::Exited { .. } | Event::Verdict { .. } | Event::Usage { .. } | Event::Landed { .. } | Event::Rejected { .. }
    )
}

/// Build the worker's report from what a real worker would observe.
fn report(s: &State, session: SessionId, dirty: bool, over_budget: bool, new_patch: bool, heads: &mut u64) -> Event {
    *heads += 1;
    let Some(x) = s.sessions.get(&session) else {
        // Stale delivery for a session the engine already dropped.
        return Event::Done { session, report: Report { branch: "gone".into(), head: format!("h{heads}"), ..Default::default() } };
    };
    let t = s.task(x.task);
    let base = t.stacked_on.and_then(|p| s.task(p).head.clone());
    let ordinals = t.spec.lanes.iter().filter_map(|l| s.lane_next.get(l).map(|n| (l.clone(), *n))).collect();
    let budget = t.spec.budget_lines;
    let report = Report {
        branch: t.branch.clone(),
        head: format!("{}#{heads}", t.spec.key),
        base,
        diff_lines: if over_budget { budget * 2 + 1 } else { budget / 2 },
        evidence: vec!["scenarios.log".into()],
        ordinals,
        dirty,
        summary: String::new(),
        files: vec![],
        same_patch: !new_patch && matches!(t.resume, Some(Message::Rebase { .. } | Message::Renumber { .. })),
    };
    Event::Done { session, report }
}
