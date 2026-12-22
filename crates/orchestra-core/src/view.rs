//! Read-only projections: the JSON status and the Markdown board that
//! replaces a hand-kept state file.

use crate::model::*;
use crate::state::State;
use serde::Serialize;
use std::fmt::Write;

#[derive(Debug, Serialize)]
pub struct TaskView<'a> {
    pub key: &'a str,
    pub title: &'a str,
    pub tier: Tier,
    pub phase: Phase,
    pub since: Ts,
    pub profile: &'a str,
    pub branch: &'a str,
    pub head: Option<&'a str>,
    pub attempt: u32,
    pub returns: u32,
    pub rejections: u32,
    pub worker: Option<SessionId>,
    pub reviewer: Option<SessionId>,
    pub waiting_on: String,
}

/// Records as the outside sees them: tasks by key, never by index.
#[derive(Debug, Serialize)]
pub struct SessionView<'a> {
    pub id: SessionId,
    pub task: &'a str,
    pub role: Role,
    pub profile: &'a str,
    pub pool: &'a str,
    pub state: SessionState,
    pub since: Ts,
    pub handle: Option<&'a str>,
}

#[derive(Debug, Serialize)]
pub struct DecisionView<'a> {
    pub id: DecisionId,
    pub task: Option<&'a str>,
    pub kind: DecisionKind,
    pub text: &'a str,
    pub created: Ts,
}

#[derive(Debug, Serialize)]
pub struct StatusView<'a> {
    pub now: Ts,
    pub tasks: Vec<TaskView<'a>>,
    pub sessions: Vec<SessionView<'a>>,
    pub decisions: Vec<DecisionView<'a>>,
    pub lane_next: &'a std::collections::BTreeMap<String, u32>,
    pub holds: Vec<&'a Hold>,
    pub pending_effects: usize,
}

pub fn status(s: &State) -> StatusView<'_> {
    StatusView {
        now: s.now,
        tasks: s.tasks.iter().map(|t| task_view(s, t)).collect(),
        sessions: s
            .sessions
            .values()
            .map(|x| SessionView {
                id: x.id,
                task: &s.task(x.task).spec.key,
                role: x.role,
                profile: &x.profile,
                pool: &x.pool,
                state: x.state,
                since: x.since,
                handle: x.ext.as_deref(),
            })
            .collect(),
        decisions: s
            .decisions
            .iter()
            .filter(|d| d.open)
            .map(|d| DecisionView { id: d.id, task: d.task.map(|t| s.task(t).spec.key.as_str()), kind: d.kind, text: &d.text, created: d.created })
            .collect(),
        lane_next: &s.lane_next,
        holds: s.holds.values().collect(),
        pending_effects: s.pending.len(),
    }
}

fn task_view<'a>(s: &'a State, t: &'a Task) -> TaskView<'a> {
    TaskView {
        key: &t.spec.key,
        title: &t.spec.title,
        tier: t.spec.tier,
        phase: t.phase,
        since: t.since,
        profile: &t.profile,
        branch: &t.branch,
        head: t.head.as_deref(),
        attempt: t.attempt,
        returns: t.returns,
        rejections: t.rejections,
        worker: t.worker,
        reviewer: t.reviewer,
        waiting_on: waiting_on(s, t),
    }
}

/// No session works, nothing is in the merge queue, no cooldown runs out:
/// with no effect under way either, nothing moves until someone calls.
pub fn at_rest(s: &State) -> bool {
    s.cooldown.is_empty() && !s.sessions.values().any(Session::is_active) && s.in_phase(Phase::Enqueued).next().is_none()
}

/// One phrase naming who must act next. Every non-terminal task has one.
pub fn waiting_on(s: &State, t: &Task) -> String {
    let unlanded: Vec<&str> = t.after.iter().map(|d| s.task(*d)).filter(|d| d.phase != Phase::Landed).map(|d| d.spec.key.as_str()).collect();
    match t.phase {
        Phase::Queued if !unlanded.is_empty() => format!("dependencies: {}", unlanded.join(", ")),
        Phase::Queued => "capacity or claims".into(),
        Phase::Provisioning => "workspace".into(),
        Phase::Starting => "session start".into(),
        Phase::Running => "worker".into(),
        Phase::WaitingAnswer => "coordinator: question".into(),
        Phase::ReviewQueued => "reviewer capacity".into(),
        Phase::InReview => "reviewer".into(),
        Phase::Approved => "merge-queue admission (parent, lane)".into(),
        Phase::AwaitingHuman => "human approval".into(),
        Phase::Enqueued => "merge queue".into(),
        Phase::Escalated => "coordinator: decision".into(),
        Phase::Landed | Phase::Cancelled => String::new(),
    }
}

/// Markdown board: open decisions first, then active tasks, then landed.
pub fn markdown(s: &State) -> String {
    let mut out = String::new();
    let open: Vec<&Decision> = s.decisions.iter().filter(|d| d.open).collect();
    let _ = writeln!(out, "# Orchestra board (t={})\n", s.now);
    for h in s.holds.values() {
        let scope = h.pool.as_deref().unwrap_or("all pools");
        let _ = writeln!(out, "**Hold `{}`** ({scope}{}): {}\n", h.name, if h.enqueue { ", merge queue" } else { "" }, h.reason);
    }
    if !open.is_empty() {
        let _ = writeln!(out, "## Decisions\n");
        for d in open {
            let task = d.task.map_or("-", |ix| s.task(ix).spec.key.as_str());
            let _ = writeln!(out, "- #{} {:?} `{task}`: {}", d.id, d.kind, d.text.replace('\n', " "));
        }
        out.push('\n');
    }
    let _ = writeln!(out, "| Task | Tier | Phase | Waiting on | Profile | Tries |\n|---|---|---|---|---|---|");
    let mut rows: Vec<&Task> = s.tasks.iter().collect();
    rows.sort_by_key(|t| (t.phase.is_terminal(), t.phase == Phase::Cancelled, t.rank, t.created));
    for t in rows {
        let _ = writeln!(
            out,
            "| {} | {:?} | {:?} | {} | {} | a{} r{} q{} |",
            t.spec.key,
            t.spec.tier,
            t.phase,
            waiting_on(s, t),
            t.profile,
            t.attempt,
            t.returns,
            t.rejections
        );
    }
    out
}
