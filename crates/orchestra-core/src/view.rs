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
    pub created: Ts,
    pub since: Ts,
    pub cents: u32,
    pub profile: &'a str,
    pub branch: &'a str,
    pub head: Option<&'a str>,
    pub attempt: u32,
    pub returns: u32,
    pub rejections: u32,
    pub worker: Option<SessionId>,
    pub reviewer: Option<SessionId>,
    pub waiting_on: String,
    pub outside_claims: &'a [String],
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
    pub provider: &'a str,
    pub workspace: Option<&'a str>,
    /// Known spending in the workspace.
    pub cents: u32,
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
    /// Provider -> end of its rate limit.
    pub cooldown: &'a std::collections::BTreeMap<String, Ts>,
    /// Pools under host pressure.
    pub pressure: &'a std::collections::BTreeSet<String>,
    pub pending_effects: usize,
}

pub fn status(s: &State) -> StatusView<'_> {
    StatusView {
        now: s.now,
        tasks: s.tasks.iter().map(|t| task_view(s, t)).collect(),
        sessions: s
            .sessions
            .values()
            .map(|x| {
                let t = s.task(x.task);
                let workspace = t.workspace_of(x.role);
                SessionView {
                    id: x.id,
                    task: &t.spec.key,
                    role: x.role,
                    profile: &x.profile,
                    pool: &x.pool,
                    state: x.state,
                    since: x.since,
                    handle: x.ext.as_deref(),
                    provider: &x.provider,
                    workspace: workspace.map(String::as_str),
                    cents: workspace.and_then(|w| t.spent.get(w)).copied().unwrap_or(0),
                }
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
        cooldown: &s.cooldown,
        pressure: &s.pressure,
        pending_effects: s.pending.len(),
    }
}

fn task_view<'a>(s: &'a State, t: &'a Task) -> TaskView<'a> {
    TaskView {
        key: &t.spec.key,
        title: &t.spec.title,
        tier: t.spec.tier,
        phase: t.phase,
        created: t.created,
        since: t.since,
        cents: t.cost(),
        profile: &t.profile,
        branch: &t.branch,
        head: t.head.as_deref(),
        attempt: t.attempt,
        returns: t.returns,
        rejections: t.rejections,
        worker: t.worker,
        reviewer: t.reviewer,
        waiting_on: waiting_on(s, t),
        outside_claims: &t.outside_claims,
    }
}

#[derive(Debug, Serialize)]
pub struct StatsView<'a> {
    pub tasks: usize,
    pub landed: usize,
    /// Median time from `add` to landing.
    pub lead_p50: Option<Ts>,
    pub cents: u32,
    /// Seconds all tasks together spent in each phase.
    pub phases: std::collections::BTreeMap<Phase, Ts>,
    /// Of these, waiting for an answer, an approval, a decision or, where
    /// `enqueue` is done by hand, the merge.
    pub waiting_for_person: Ts,
    /// Of `Enqueued`, the wait until `enqueue` was confirmed: with a merge by
    /// hand, the wait for the person.
    pub handover_secs: Ts,
    pub profiles: &'a std::collections::BTreeMap<String, Tally>,
}

/// Where time and money went, up to `now`.
pub fn stats(s: &State, now: Ts) -> StatsView<'_> {
    let mut phases = std::collections::BTreeMap::new();
    let mut leads = Vec::new();
    let mut handover = 0;
    for t in &s.tasks {
        for (phase, secs) in &t.time_in {
            *phases.entry(*phase).or_default() += secs;
        }
        if !t.phase.is_terminal() {
            *phases.entry(t.phase).or_default() += now.saturating_sub(t.since);
        }
        handover += t.handover_secs + t.handover.map_or(0, |_| now.saturating_sub(t.since));
        leads.extend(t.landed_at.map(|at| at - t.created));
    }
    leads.sort_unstable();
    StatsView {
        tasks: s.tasks.len(),
        landed: leads.len(),
        lead_p50: (!leads.is_empty()).then(|| leads[(leads.len() - 1) / 2]),
        cents: s.tasks.iter().map(Task::cost).sum(),
        waiting_for_person: handover + [Phase::WaitingAnswer, Phase::AwaitingHuman, Phase::Escalated].iter().filter_map(|p| phases.get(p)).sum::<Ts>(),
        handover_secs: handover,
        phases,
        profiles: &s.tally,
    }
}

pub fn stats_text(v: &StatsView) -> String {
    let hours = |secs: Ts| format!("{}h{:02}m", secs / 3600, secs % 3600 / 60);
    let dollars = |cents: u32| format!("${}.{:02}", cents / 100, cents % 100);
    let mut out = String::new();
    let lead = v.lead_p50.map_or("-".into(), hours);
    let _ = writeln!(out, "tasks {}  landed {}  median lead {lead}  spent {}", v.tasks, v.landed, dollars(v.cents));
    let total = v.phases.values().sum::<Ts>().max(1);
    let _ = writeln!(out, "waiting for a person {} ({}%)\n", hours(v.waiting_for_person), v.waiting_for_person * 100 / total);
    let _ = writeln!(out, "{:<14}{:>10}{:>7}", "phase", "time", "share");
    for (phase, secs) in &v.phases {
        let _ = writeln!(out, "{:<14}{:>10}{:>6}%", format!("{phase:?}"), hours(*secs), secs * 100 / total);
    }
    let _ = writeln!(out, "\n{:<20}{:>9}{:>6}{:>10}{:>10}{:>8}{:>10}", "profile", "sessions", "lost", "returned", "rejected", "landed", "spent");
    for (name, p) in v.profiles {
        let _ = writeln!(out, "{name:<20}{:>9}{:>6}{:>10}{:>10}{:>8}{:>10}", p.sessions, p.lost, p.returned, p.rejected, p.landed, dollars(p.cents));
    }
    out
}

/// No session works, nothing is in the merge queue, no cooldown runs out and
/// no work waits for a loaded host: with no effect under way either, nothing
/// moves until someone calls. The polls of `run` are what sees the host
/// recover, so `run` has to go on until then.
pub fn at_rest(s: &State) -> bool {
    let waits = |phase| s.in_phase(phase).next().is_some();
    let pressed = !s.pressure.is_empty() && (waits(Phase::Queued) || waits(Phase::ReviewQueued));
    s.cooldown.is_empty() && !pressed && !s.sessions.values().any(Session::is_active) && !waits(Phase::Enqueued)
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
        Phase::Enqueued if t.handover.is_some() => "hand-over to the merge queue".into(),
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
    let strayed: Vec<&Task> = s.tasks.iter().filter(|t| !t.phase.is_terminal() && !t.outside_claims.is_empty()).collect();
    if !strayed.is_empty() {
        let _ = writeln!(out, "\n## Changes outside claims\n");
        for t in strayed {
            let shown = t.outside_claims.iter().take(5).map(|f| format!("`{f}`")).collect::<Vec<_>>().join(", ");
            let more = t.outside_claims.len().saturating_sub(5);
            let _ = writeln!(out, "- `{}`: {shown}{}", t.spec.key, if more > 0 { format!(" and {more} more") } else { String::new() });
        }
    }
    out
}
