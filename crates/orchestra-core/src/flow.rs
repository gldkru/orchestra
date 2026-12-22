//! Task transitions driven by runtime and merge-queue signals.

use crate::event::{Effect, Event, Rejection, Report, Verdict};
use crate::model::*;
use crate::reducer::stop_session;
use crate::schedule::related;
use crate::state::{Pending, State, claims_overlap};
use crate::Config;

pub(crate) fn signal(s: &mut State, cfg: &Config, ev: &Event, notes: &mut Vec<String>) {
    match ev {
        Event::EffectOk { effect, handle } => effect_ok(s, cfg, *effect, handle.clone(), notes),
        Event::EffectFailed { effect, error } => effect_failed(s, cfg, *effect, error, notes),
        Event::Done { session, report } => match worker_of(s, *session, Phase::Running) {
            Some(ix) if revision_in_flight(s, ix) => notes.push(format!("done from session {session} before the revision reached it")),
            Some(ix) => on_done(s, cfg, ix, *session, report),
            None => notes.push(format!("stale done from session {session}")),
        },
        Event::Ask { session, question } => match worker_of(s, *session, Phase::Running) {
            Some(ix) if revision_in_flight(s, ix) => notes.push(format!("question from session {session} before the revision reached it")),
            Some(ix) => {
                idle(s, *session);
                s.set_phase(ix, Phase::WaitingAnswer);
                s.decide(Some(ix), DecisionKind::Question, question.clone());
            }
            None => notes.push(format!("stale question from session {session}")),
        },
        Event::Heartbeat { session } => match s.sessions.get_mut(session) {
            Some(sess) if sess.state == SessionState::Busy => {
                sess.since = s.now;
                sess.nudged = false;
            }
            _ => notes.push(format!("stale heartbeat from session {session}")),
        },
        Event::Exited { session, reason } => match s.sessions.get(session).map(|x| (x.task, x.role, x.state)) {
            // An idle worker has nothing in flight: it ended after reporting
            // or while waiting on the engine. Not a failure; a restart, if
            // ever needed, resumes from the workspace.
            Some((ix, Role::Worker, SessionState::Idle)) => {
                s.sessions.remove(session);
                s.task_mut(ix).worker = None;
            }
            Some((ix, Role::Worker, _)) => lost_worker(s, cfg, ix, &format!("session exited: {reason}")),
            Some((ix, Role::Reviewer, _)) => lost_reviewer(s, cfg, ix, &format!("reviewer exited: {reason}")),
            None => notes.push(format!("exit of unknown session {session}")),
        },
        Event::Verdict { session, head, verdict } => {
            match s.sessions.get(session).filter(|x| x.role == Role::Reviewer).map(|x| x.task) {
                Some(ix)
                    if s.task(ix).phase == Phase::InReview
                        && s.task(ix).reviewer == Some(*session)
                        && head.as_ref().is_none_or(|h| s.task(ix).head.as_ref() == Some(h)) =>
                {
                    on_verdict(s, cfg, ix, verdict)
                }
                _ => notes.push(format!("stale verdict from session {session} for {head:?}")),
            }
        }
        Event::RateLimited { provider, until } => {
            let e = s.cooldown.entry(provider.clone()).or_default();
            *e = (*e).max(*until);
        }
        Event::Usage { session, cents } => match s.sessions.get(session).map(|x| (x.task, x.role)) {
            Some((ix, role)) => on_usage(s, cfg, ix, role, *session, *cents),
            None => notes.push(format!("usage of unknown session {session}")),
        },
        Event::Pressure { pool, high } => {
            if *high {
                s.pressure.insert(pool.clone());
            } else {
                s.pressure.remove(pool);
            }
        }
        Event::Landed { branch, head, .. } => match s.branch_ix(branch).filter(|ix| s.task(*ix).phase == Phase::Enqueued) {
            Some(ix) => {
                let approved = s.task(ix).enqueued_head.clone().unwrap_or_default();
                if approved == *head {
                    land(s, ix);
                } else {
                    // Out of the queue already: nothing to dequeue.
                    s.task_mut(ix).enqueued_head = None;
                    escalate(s, ix, DecisionKind::LandedOther, format!("{branch} landed at {head}, approved was {approved}"));
                }
            }
            None => notes.push(format!("landing of unknown or idle branch {branch}")),
        },
        Event::Rejected { branch, head, reason } => match s
            .branch_ix(branch)
            .filter(|ix| s.task(*ix).phase == Phase::Enqueued && s.task(*ix).enqueued_head.as_deref() == Some(head))
        {
            Some(ix) => on_rejected(s, cfg, ix, reason),
            None => notes.push(format!("stale rejection of {branch}@{head}")),
        },
        Event::MainFlake { test } => {
            s.decide(None, DecisionKind::MainFlake, test.clone());
        }
        _ => unreachable!("commands and ticks are handled by step"),
    }
}

/// Count new spending; past the budget, work in progress stops and waits.
fn on_usage(s: &mut State, cfg: &Config, ix: TaskIx, role: Role, session: SessionId, cents: u32) {
    let t = s.task_mut(ix);
    let Some(workspace) = t.workspace_of(role).cloned() else { return };
    let known = t.spent.entry(workspace).or_default();
    let new = cents.saturating_sub(*known);
    if new == 0 {
        return;
    }
    *known = cents;
    let budget = if t.spec.budget_cents > 0 { t.spec.budget_cents } else { cfg.engine.budget_cents };
    let spent = t.cost() - t.cost_granted;
    let working = matches!(t.phase, Phase::Running | Phase::InReview);
    let profile = s.sessions[&session].profile.clone();
    s.tally(&profile).cents += new;
    if working && budget > 0 && spent > budget {
        let text = format!("spent ${}.{:02}, budget ${}.{:02}", spent / 100, spent % 100, budget / 100, budget % 100);
        escalate(s, ix, DecisionKind::CostExceeded, text);
    }
}

fn worker_of(s: &State, session: SessionId, phase: Phase) -> Option<TaskIx> {
    let ix = s.sessions.get(&session).filter(|x| x.role == Role::Worker)?.task;
    (s.task(ix).worker == Some(session) && s.task(ix).phase == phase).then_some(ix)
}

/// The last thing sent to the task's session is a message not confirmed yet.
/// Only `revise` records one in `Task::pending`: what the worker says until
/// then, it wrote without the revision.
fn revision_in_flight(s: &State, ix: TaskIx) -> bool {
    s.task(ix).pending.is_some_and(|e| matches!(s.pending.get(&e), Some(Pending::Message { .. })))
}

fn idle(s: &mut State, session: SessionId) {
    if let Some(x) = s.sessions.get_mut(&session) {
        x.state = SessionState::Idle;
        x.since = s.now;
    }
}

fn effect_ok(s: &mut State, cfg: &Config, effect: EffectId, handle: Option<String>, notes: &mut Vec<String>) {
    let Some(p) = s.pending.remove(&effect) else {
        notes.push(format!("result of unknown effect {effect}"));
        return;
    };
    let handle = handle.unwrap_or_else(|| format!("e{effect}"));
    match p {
        Pending::Workspace { task, role } => {
            let t = s.task_mut(task);
            let live = match role {
                Role::Worker => t.phase == Phase::Provisioning,
                Role::Reviewer => t.phase == Phase::InReview,
            };
            if !live {
                // Cancelled meanwhile: the workspace is ours to remove.
                let key = t.spec.key.clone();
                s.emit(Effect::RemoveWorkspace { task: key, workspace: handle }, Pending::Remove { task });
                return;
            }
            match role {
                Role::Worker => t.workspace = Some(handle),
                Role::Reviewer => t.review_workspace = Some(handle),
            }
            let session = match role {
                Role::Worker => t.worker,
                Role::Reviewer => t.reviewer,
            };
            if role == Role::Worker {
                s.set_phase(task, Phase::Starting);
            }
            if let Some(id) = session {
                crate::schedule::start_session(s, cfg, task, id);
            }
        }
        Pending::Session { task, session } => {
            let Some(sess) = s.sessions.get_mut(&session) else {
                let task = s.task(task).spec.key.clone();
                s.emit(Effect::StopSession { session, handle, task, checkpoint: false }, Pending::Stop { session });
                return;
            };
            sess.ext = Some(handle);
            sess.state = SessionState::Busy;
            sess.since = s.now;
            if sess.role == Role::Worker {
                s.set_phase(task, Phase::Running);
            }
        }
        Pending::Enqueue { task } => {
            // An older `enqueue` may be confirmed after the task came back.
            if s.task(task).handover == Some(effect) {
                let now = s.now;
                s.task_mut(task).end_handover(now);
            }
        }
        Pending::Message { .. } | Pending::Stop { .. } | Pending::Remove { .. } | Pending::Fire => {}
    }
}

fn effect_failed(s: &mut State, cfg: &Config, effect: EffectId, error: &str, notes: &mut Vec<String>) {
    let Some(p) = s.pending.remove(&effect) else {
        notes.push(format!("failure of unknown effect {effect}: {error}"));
        return;
    };
    match p {
        Pending::Workspace { task, role } => {
            let live = s.task(task).phase == Phase::Provisioning || s.task(task).phase == Phase::InReview;
            if live {
                let session = if role == Role::Worker { s.task(task).worker } else { s.task(task).reviewer };
                if let Some(id) = session {
                    stop_session(s, id);
                }
                let t = s.task_mut(task);
                t.worker = t.worker.filter(|_| role != Role::Worker);
                t.reviewer = t.reviewer.filter(|_| role != Role::Reviewer);
                escalate(s, task, DecisionKind::Escalation, format!("workspace: {error}"));
            }
        }
        Pending::Session { task, session } if s.sessions.contains_key(&session) => match s.sessions[&session].role {
            Role::Worker => lost_worker(s, cfg, task, &format!("start failed: {error}")),
            Role::Reviewer => lost_reviewer(s, cfg, task, &format!("reviewer start failed: {error}")),
        },
        Pending::Message { task, session } if s.task(task).worker == Some(session) => {
            lost_worker(s, cfg, task, &format!("message failed: {error}"));
        }
        Pending::Enqueue { task } if s.task(task).phase == Phase::Enqueued => {
            s.task_mut(task).enqueued_head = None;
            escalate(s, task, DecisionKind::Escalation, format!("enqueue failed: {error}"));
        }
        Pending::Stop { session } => {
            s.decide(None, DecisionKind::Leak, format!("session {session} did not stop: {error}"));
        }
        Pending::Remove { task } => {
            s.decide(Some(task), DecisionKind::Leak, format!("workspace not removed: {error}"));
        }
        _ => notes.push(format!("failure of settled effect {effect}: {error}")),
    }
}

fn on_done(s: &mut State, cfg: &Config, ix: TaskIx, session: SessionId, r: &Report) {
    let t = s.task(ix);
    let same = r.same_patch || t.head.as_ref() == Some(&r.head);
    let reviewed = same && t.review_passed;
    let needs_evidence = !reviewed && cfg.engine.evidence_tiers.contains(&t.spec.tier);
    let problem = if r.dirty {
        Some("workspace has uncommitted changes; commit everything".to_string())
    } else if r.head.is_empty() {
        Some("report has no head commit".to_string())
    } else if r.branch != t.branch {
        Some(format!("report names branch {}, task branch is {}", r.branch, t.branch))
    } else if needs_evidence && r.evidence.is_empty() {
        Some("attach evidence for each acceptance scenario".to_string())
    } else if reviewed {
        None
    } else {
        foreign_file(s, ix, &r.files).map(|(file, owner)| format!("{file} is claimed by task {owner}, which is in progress; undo your change to it"))
    };
    if let Some(problem) = problem {
        idle(s, session);
        let t = s.task_mut(ix);
        t.report_fixes += 1;
        let fixes = t.report_fixes;
        if fixes > cfg.engine.max_report_fixes {
            escalate(s, ix, DecisionKind::Escalation, format!("report refused {fixes} times: {problem}"));
        } else {
            rework(s, ix, Message::FixReport { problem });
        }
        return;
    }
    idle(s, session);
    let t = s.task_mut(ix);
    t.head = Some(r.head.clone());
    t.base = r.base.clone();
    t.ordinals = r.ordinals.clone();
    t.resume = None;
    t.revision = None;
    t.report_fixes = 0;
    t.review_passed &= same;
    t.human_approved &= same;
    t.outside_claims = match t.spec.claims.as_slice() {
        [] => vec![],
        claims => r.files.iter().filter(|f| !claims.iter().any(|c| claims_overlap(c, f))).cloned().collect(),
    };
    let budget = t.spec.budget_lines as u64 * cfg.engine.budget_overrun_pct as u64 / 100;
    if !reviewed && !t.budget_accepted && budget > 0 && r.diff_lines as u64 > budget {
        let text = format!("diff {} lines exceeds budget {} x{}%", r.diff_lines, t.spec.budget_lines, cfg.engine.budget_overrun_pct);
        escalate(s, ix, DecisionKind::BudgetExceeded, text);
        return;
    }
    after_done(s, cfg, ix);
}

/// A changed file that another live task claims, with that task's key.
fn foreign_file<'a>(s: &'a State, ix: TaskIx, files: &'a [String]) -> Option<(&'a str, &'a str)> {
    if files.is_empty() {
        return None;
    }
    s.tasks.iter().enumerate().filter(|(o, t)| *o as TaskIx != ix && t.holds_claims() && !t.spec.claims.is_empty()).find_map(|(o, t)| {
        let file = files.iter().find(|f| t.spec.claims.iter().any(|c| claims_overlap(c, f)))?;
        (!related(s, ix, o as TaskIx)).then_some((file.as_str(), t.spec.key.as_str()))
    })
}

fn after_done(s: &mut State, cfg: &Config, ix: TaskIx) {
    let t = s.task_mut(ix);
    if t.review_passed {
        approved(s, ix);
    } else if cfg.review.profile(t.spec.tier).is_some() {
        t.review_attempt = 0;
        s.set_phase(ix, Phase::ReviewQueued);
    } else {
        t.review_passed = true;
        approved(s, ix);
    }
}

/// The worker stays until the branch is enqueued: a stale base or lane
/// ordinal at enqueue is rework for that same (idle) session.
fn approved(s: &mut State, ix: TaskIx) {
    s.set_phase(ix, Phase::Approved);
}

fn on_verdict(s: &mut State, cfg: &Config, ix: TaskIx, v: &Verdict) {
    if let Some(r) = s.task_mut(ix).reviewer.take() {
        stop_session(s, r);
    }
    remove_review_workspace(s, ix);
    match v {
        Verdict::Pass => {
            s.task_mut(ix).review_passed = true;
            approved(s, ix);
        }
        Verdict::Return { findings } => {
            let profile = s.task(ix).profile.clone();
            s.tally(&profile).returned += 1;
            let t = s.task_mut(ix);
            t.returns += 1;
            if t.returns > cfg.engine.max_returns {
                let text = format!("review returned {} times: {findings}", t.returns);
                escalate(s, ix, DecisionKind::Escalation, text);
            } else {
                rework(s, ix, Message::Return { findings: findings.clone() });
            }
        }
        Verdict::Block { reason } => escalate(s, ix, DecisionKind::Escalation, format!("review blocked: {reason}")),
    }
}

fn remove_review_workspace(s: &mut State, ix: TaskIx) {
    if let Some(ws) = s.task_mut(ix).review_workspace.take() {
        let key = s.task(ix).spec.key.clone();
        s.emit(Effect::RemoveWorkspace { task: key, workspace: ws }, Pending::Remove { task: ix });
    }
}

fn on_rejected(s: &mut State, cfg: &Config, ix: TaskIx, reason: &Rejection) {
    dequeue_children(s, ix);
    let profile = s.task(ix).profile.clone();
    s.tally(&profile).rejected += 1;
    let t = s.task_mut(ix);
    t.rejections += 1;
    t.enqueued_head = None;
    let rejections = t.rejections;
    if rejections > cfg.engine.max_rejections {
        escalate(s, ix, DecisionKind::Escalation, format!("merge queue rejected {rejections} times: {reason:?}"));
        return;
    }
    let msg = match reason {
        Rejection::Conflict { files } => Message::Rebase { onto: cfg.engine.base_ref.clone(), reason: files.join(", ") },
        Rejection::Checks { log } => Message::Rejected { reason: log.clone() },
        Rejection::Other { reason } => Message::Rejected { reason: reason.clone() },
    };
    rework(s, ix, msg);
}

/// Take a task out of the merge queue, and with it everything stacked on it.
fn dequeue(s: &mut State, ix: TaskIx) {
    if s.task(ix).phase != Phase::Enqueued {
        return;
    }
    dequeue_children(s, ix);
    // Empty once the queue itself has let go of the branch.
    if s.task_mut(ix).enqueued_head.take().is_some() {
        let (task, branch) = (s.task(ix).spec.key.clone(), s.task(ix).branch.clone());
        s.emit(Effect::Dequeue { task, branch }, Pending::Fire);
    }
    s.set_phase(ix, Phase::Approved);
}

/// A child is enqueued only while its parent is, so an unqueued child ends
/// the walk.
fn dequeue_children(s: &mut State, ix: TaskIx) {
    for c in s.children(ix).to_vec() {
        dequeue(s, c);
    }
}

fn land(s: &mut State, ix: TaskIx) {
    s.set_phase(ix, Phase::Landed);
    let profile = s.task(ix).profile.clone();
    s.tally(&profile).landed += 1;
    let now = s.now;
    let t = s.task_mut(ix);
    t.landed_at = Some(now);
    let ordinals: Vec<_> = t.ordinals.iter().filter(|(l, _)| t.spec.lanes.contains(l)).map(|(l, o)| (l.clone(), *o)).collect();
    for (lane, ord) in ordinals {
        if let Some(next) = s.lane_next.get_mut(&lane) {
            *next = (*next).max(ord + 1);
        }
    }
    s.release_lanes(ix);
    release(s, ix);
    s.close_decisions(ix, &[DecisionKind::QueueSilent]);
    s.close_decisions(ix, &PARKING);
}

/// Stop sessions and remove workspaces of a task leaving the pipeline.
fn release(s: &mut State, ix: TaskIx) {
    let t = s.task_mut(ix);
    let sessions = [t.worker.take(), t.reviewer.take()];
    for id in sessions.into_iter().flatten() {
        stop_session(s, id);
    }
    remove_review_workspace(s, ix);
    if let Some(ws) = s.task_mut(ix).workspace.take() {
        let key = s.task(ix).spec.key.clone();
        s.emit(Effect::RemoveWorkspace { task: key, workspace: ws }, Pending::Remove { task: ix });
    }
}

pub(crate) fn cancel(s: &mut State, ix: TaskIx, why: &str) {
    dequeue(s, ix);
    s.set_phase(ix, Phase::Cancelled);
    s.release_lanes(ix);
    release(s, ix);
    for d in &mut s.decisions {
        if d.task == Some(ix) {
            d.open = false;
        }
    }
    // Dependents can never start or land: hand them to the coordinator.
    let dependents: Vec<TaskIx> = (0..s.tasks.len() as TaskIx)
        .filter(|&d| !s.task(d).phase.is_terminal() && (s.task(d).after.contains(&ix) || s.task(d).stacked_on == Some(ix)))
        .collect();
    for d in dependents {
        let key = s.task(ix).spec.key.clone();
        escalate(s, d, DecisionKind::Escalation, format!("dependency {key} {why}"));
    }
}

/// The brief changed: what was reviewed or approved no longer counts, and the
/// worker reads the brief again. The caller refuses terminal and escalated
/// tasks.
pub(crate) fn revise(s: &mut State, ix: TaskIx, text: &str) {
    let t = s.task_mut(ix);
    fresh_effort(t);
    t.review_passed = false;
    t.human_approved = false;
    t.revision = Some(match t.revision.take() {
        Some(earlier) => format!("{earlier}\n{text}"),
        None => text.to_string(),
    });
    let phase = t.phase;
    s.close_decisions(ix, &[DecisionKind::Question, DecisionKind::HumanGate, DecisionKind::QueueSilent]);
    s.release_lanes(ix);
    match phase {
        // Nothing sent yet: the start picks the message up.
        Phase::Queued | Phase::Provisioning => {}
        // The worker is mid-turn and takes the message without a restart.
        Phase::Running => steer(s, ix),
        _ => {
            if let Some(r) = s.task_mut(ix).reviewer.take() {
                stop_session(s, r);
            }
            remove_review_workspace(s, ix);
            dequeue(s, ix);
            back_to_worker(s, ix);
        }
    }
}

/// Send the revision to the busy worker of a `Running` task.
fn steer(s: &mut State, ix: TaskIx) {
    let now = s.now;
    let t = s.task(ix);
    let message = t.instruction().expect("a revised task has a message");
    let task = t.spec.key.clone();
    let session = t.worker.expect("a running task has a worker");
    let x = s.sessions.get_mut(&session).expect("worker session");
    x.since = now;
    x.nudged = false;
    let handle = x.ext.clone().expect("busy session has a handle");
    let e = s.emit(Effect::SendMessage { session, handle, task, message }, Pending::Message { task: ix, session });
    s.task_mut(ix).pending = Some(e);
}

/// Queue rework for admission.
pub(crate) fn rework(s: &mut State, ix: TaskIx, msg: Message) {
    let t = s.task_mut(ix);
    if matches!(msg, Message::Return { .. }) {
        t.review_passed = false;
    }
    t.resume = Some(msg);
    back_to_worker(s, ix);
}

/// Waking an idle worker takes an active slot like a fresh start does, so
/// delivery happens in `schedule::admit`: to the idle session if it is still
/// there, else to a restarted one.
fn back_to_worker(s: &mut State, ix: TaskIx) {
    let worker = s.task(ix).worker;
    // A session still starting cannot take a message: restart cleanly.
    if worker.is_some_and(|w| s.sessions.get(&w).is_none_or(|x| x.state != SessionState::Idle)) {
        let w = s.task_mut(ix).worker.take().expect("checked");
        stop_session(s, w);
    }
    s.set_phase(ix, Phase::Queued);
}

pub(crate) fn lost_worker(s: &mut State, cfg: &Config, ix: TaskIx, reason: &str) {
    if let Some(w) = s.task_mut(ix).worker.take() {
        count_lost(s, w);
        stop_session(s, w);
    }
    let t = s.task_mut(ix);
    t.attempt += 1;
    let attempt = t.attempt;
    if attempt >= cfg.engine.max_attempts {
        escalate(s, ix, DecisionKind::Escalation, format!("{attempt} sessions lost; last: {reason}"));
        return;
    }
    if let Some(next) = cfg.profile(&t.profile).and_then(|p| p.escalate_to.clone())
        && cfg.capable(&next, &t.spec.requires)
    {
        t.profile = next;
    }
    if t.resume.is_none() {
        t.resume = Some(Message::Resume { reason: reason.to_string() });
    }
    // A parked question stays parked; everything else restarts.
    if !matches!(t.phase, Phase::WaitingAnswer | Phase::ReviewQueued | Phase::InReview | Phase::Approved | Phase::AwaitingHuman | Phase::Enqueued) {
        s.set_phase(ix, Phase::Queued);
    }
}

fn count_lost(s: &mut State, session: SessionId) {
    let profile = s.sessions[&session].profile.clone();
    s.tally(&profile).lost += 1;
}

pub(crate) fn lost_reviewer(s: &mut State, cfg: &Config, ix: TaskIx, reason: &str) {
    if let Some(r) = s.task_mut(ix).reviewer.take() {
        count_lost(s, r);
        stop_session(s, r);
    }
    let t = s.task_mut(ix);
    t.review_attempt += 1;
    let attempts = t.review_attempt;
    if attempts >= cfg.engine.max_review_attempts {
        escalate(s, ix, DecisionKind::Escalation, format!("review lost {attempts} times; last: {reason}"));
    } else {
        s.set_phase(ix, Phase::ReviewQueued);
    }
}

/// Decisions that keep a task `Escalated`.
pub(crate) const PARKING: [DecisionKind; 4] =
    [DecisionKind::Escalation, DecisionKind::BudgetExceeded, DecisionKind::CostExceeded, DecisionKind::LandedOther];

/// Park the task for a coordinator decision. Sessions stop (they hold RAM
/// while a human thinks); the workspace and claims stay.
pub(crate) fn escalate(s: &mut State, ix: TaskIx, kind: DecisionKind, text: String) {
    let t = s.task_mut(ix);
    let sessions = [t.worker.take(), t.reviewer.take()];
    if t.phase != Phase::Escalated {
        t.escalated_from = Some(t.phase);
    }
    dequeue(s, ix);
    for id in sessions.into_iter().flatten() {
        stop_session(s, id);
    }
    // A parked decision must not hold a serialized lane hostage.
    s.release_lanes(ix);
    s.set_phase(ix, Phase::Escalated);
    s.decide(Some(ix), kind, text);
}

pub(crate) fn retry(s: &mut State, ix: TaskIx, profile: Option<String>, kind: DecisionKind) {
    let t = s.task_mut(ix);
    if let Some(p) = profile {
        t.profile = p;
    }
    let from = t.escalated_from.take().unwrap_or(Phase::Queued);
    fresh_budget(t);
    match from {
        Phase::InReview | Phase::ReviewQueued => s.set_phase(ix, Phase::ReviewQueued),
        Phase::Enqueued => s.set_phase(ix, Phase::Approved),
        _ => {
            let msg = if kind == DecisionKind::BudgetExceeded {
                Message::Return { findings: "diff exceeds the budget: trim or split".into() }
            } else {
                t.resume.take().unwrap_or(Message::Resume { reason: "retry after escalation".into() })
            };
            t.resume = Some(msg);
            s.set_phase(ix, Phase::Queued);
        }
    }
    s.close_decisions(ix, &PARKING);
}

/// A decision grants a fresh effort budget: I6 bounds effort between two
/// decisions, never in total.
fn fresh_budget(t: &mut Task) {
    fresh_effort(t);
    t.cost_granted = t.cost();
}

fn fresh_effort(t: &mut Task) {
    t.attempt = 0;
    t.report_fixes = 0;
    t.returns = 0;
    t.rejections = 0;
    t.review_attempt = 0;
}

/// The coordinator turns an escalation into findings for the worker (e.g.
/// a review block that is in fact fixable): rework, then review again.
/// With a profile on another pool the task moves hosts: the branch is
/// worked on in a new workspace there, and the old one is reported as a
/// leak to remove once its host is reachable.
pub(crate) fn send_back(s: &mut State, cfg: &Config, ix: TaskIx, findings: &str, profile: Option<&str>) {
    let pool = |p: &str| cfg.profile(p).map(|x| x.pool.clone());
    let t = s.task_mut(ix);
    t.escalated_from = None;
    fresh_budget(t);
    let mut left = None;
    if let Some(p) = profile {
        if pool(p) != pool(&t.profile) {
            left = t.workspace.take().map(|w| (w, pool(&t.profile).unwrap_or_default()));
        }
        t.profile = p.to_string();
    }
    if let Some((w, from)) = left {
        s.decide(Some(ix), DecisionKind::Leak, format!("workspace {w} left on pool {from}: remove it when its host is reachable"));
    }
    rework(s, ix, Message::Return { findings: findings.to_string() });
    s.close_decisions(ix, &PARKING);
}

pub(crate) fn accept(s: &mut State, cfg: &Config, ix: TaskIx, kind: DecisionKind) -> Result<(), String> {
    let from = s.task(ix).escalated_from;
    match (kind, from) {
        (DecisionKind::BudgetExceeded, _) => {
            s.task_mut(ix).budget_accepted = true;
            s.task_mut(ix).escalated_from = None;
            after_done(s, cfg, ix);
        }
        (DecisionKind::CostExceeded, _) => retry(s, ix, None, kind),
        (DecisionKind::LandedOther, _) => land(s, ix),
        (DecisionKind::Escalation, Some(Phase::InReview)) => {
            s.task_mut(ix).review_passed = true;
            s.task_mut(ix).escalated_from = None;
            approved(s, ix);
        }
        _ => return Err(format!("nothing to accept for {kind:?} from {from:?}")),
    }
    s.close_decisions(ix, &[kind]);
    Ok(())
}

/// Out of the queue; `progress` enqueues it again.
pub(crate) fn requeue(s: &mut State, ix: TaskIx) {
    dequeue(s, ix);
}
