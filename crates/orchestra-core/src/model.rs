//! Domain records: tasks, sessions, decisions. Plain data, no behavior beyond
//! classification helpers; transitions live in `flow` and `schedule`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Seconds since an arbitrary epoch. The engine never reads a clock: every
/// event carries `now`, which keeps the reducer deterministic and replayable.
pub type Ts = u64;
pub type TaskIx = u32;
pub type SessionId = u32;
pub type EffectId = u64;
pub type DecisionId = u32;

/// Risk tier by blast radius. Selects review depth and evidence rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Tier {
    S,
    M,
    L,
}

/// What the coordinator submits. Everything the engine needs to supervise the
/// task without re-reading prose: claims, ordering, lanes, gates.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskSpec {
    pub key: String,
    #[serde(default)]
    pub title: String,
    /// Brief documents handed to the worker; config `brief.include` is added.
    #[serde(default)]
    pub brief: Vec<String>,
    pub tier: Tier,
    /// Routing class (e.g. `core`, `infra`, `ui`, `docs`).
    #[serde(default)]
    pub kind: String,
    /// One of `engine.priorities`; forwarded to the merge queue.
    #[serde(default)]
    pub priority: Option<String>,
    /// Product-line budget; 0 = unbounded.
    #[serde(default)]
    pub budget_lines: u32,
    /// Cost budget in cents; 0 = `engine.budget_cents`.
    #[serde(default)]
    pub budget_cents: u32,
    /// Exclusive path/module claims. Overlap = equal or path-prefix.
    #[serde(default)]
    pub claims: Vec<String>,
    /// Serialized lanes (e.g. `migration`) this task carries an ordinal in.
    #[serde(default)]
    pub lanes: Vec<String>,
    /// Keys that must land before this task starts.
    #[serde(default)]
    pub after: Vec<String>,
    /// Parent branch this task is stacked on.
    #[serde(default)]
    pub stacked_on: Option<String>,
    /// Requires an explicit human `Approve` before the merge queue.
    #[serde(default)]
    pub human_gate: bool,
    /// Profile override; otherwise `routing` decides.
    #[serde(default)]
    pub profile: Option<String>,
    /// Branch name; default `engine.branch_prefix + key`.
    #[serde(default)]
    pub branch: Option<String>,
    /// Capabilities the worker's and reviewer's pools must offer
    /// (e.g. `docker`, `display`, `postgres`).
    #[serde(default)]
    pub requires: Vec<String>,
}

/// Lifecycle. Exactly one phase at a time; see RFC 0002 for the graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Phase {
    /// Waiting for admission (fresh, or restarting with `resume`).
    Queued,
    /// Workspace creation in flight.
    Provisioning,
    /// Worker session start in flight.
    Starting,
    Running,
    WaitingAnswer,
    /// Reported done; waiting for reviewer admission.
    ReviewQueued,
    InReview,
    /// Reviewed (or exempt); waiting for merge-queue admission.
    Approved,
    AwaitingHuman,
    Enqueued,
    Landed,
    /// Needs a coordinator decision; holds claims and workspace.
    Escalated,
    Cancelled,
}

impl Phase {
    pub fn is_terminal(self) -> bool {
        matches!(self, Phase::Landed | Phase::Cancelled)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    Worker,
    Reviewer,
}

/// Why a worker is (re)started or messaged. Structured so adapters render
/// wording and simulators react without parsing prose.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "snake_case")]
pub enum Message {
    /// Status request after silence.
    Nudge,
    Answer { text: String },
    /// Review findings to fix; re-review follows.
    Return { findings: String },
    /// Report is incomplete: uncommitted work, wrong branch, missing evidence.
    FixReport { problem: String },
    Rebase { onto: String, reason: String },
    Renumber { lane: String, to: u32 },
    /// Merge-queue rejection to fix.
    Rejected { reason: String },
    /// Fresh session continuing earlier work in the same workspace.
    Resume { reason: String },
    /// The brief changed: read it again. `also` is the other instruction the
    /// worker has not reported on yet.
    Revised { changes: String, also: Option<Box<Message>> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub spec: TaskSpec,
    pub after: Vec<TaskIx>,
    pub stacked_on: Option<TaskIx>,
    pub branch: String,
    pub rank: u8,
    /// Longest chain of tasks waiting on this one, itself included. Higher
    /// levels start first (Hu's highest-level-first list scheduling).
    pub level: u32,
    pub phase: Phase,
    pub created: Ts,
    pub since: Ts,
    /// Worker sessions lost so far (start failure, exit, stall).
    pub attempt: u32,
    pub returns: u32,
    pub rejections: u32,
    pub review_attempt: u32,
    /// Done reports refused as incomplete (dirty, wrong branch, no evidence).
    pub report_fixes: u32,
    pub profile: String,
    pub worker: Option<SessionId>,
    pub reviewer: Option<SessionId>,
    pub workspace: Option<String>,
    pub review_workspace: Option<String>,
    pub pending: Option<EffectId>,
    pub head: Option<String>,
    pub base: Option<String>,
    pub enqueued_head: Option<String>,
    pub ordinals: BTreeMap<String, u32>,
    /// Message for the next session start or the current session.
    pub resume: Option<Message>,
    /// Texts of the revisions that no accepted report covers yet. Kept apart
    /// from `resume`, so that neither replaces the other.
    #[serde(default)]
    pub revision: Option<String>,
    /// Both hold for the patch at `head`; a different patch clears them.
    pub review_passed: bool,
    pub human_approved: bool,
    /// Changed files outside `spec.claims`.
    #[serde(default)]
    pub outside_claims: Vec<String>,
    pub budget_accepted: bool,
    /// Cents spent per workspace.
    #[serde(default)]
    pub spent: BTreeMap<String, u32>,
    /// `cost()` at the last decision: the budget counts from here.
    #[serde(default)]
    pub cost_granted: u32,
    /// Seconds in each phase left so far.
    #[serde(default)]
    pub time_in: BTreeMap<Phase, Ts>,
    /// `enqueue` that nobody has confirmed yet; only while `Enqueued`.
    #[serde(default)]
    pub handover: Option<EffectId>,
    /// Seconds in `Enqueued` before `enqueue` was confirmed.
    #[serde(default)]
    pub handover_secs: Ts,
    pub escalated_from: Option<Phase>,
    pub landed_at: Option<Ts>,
}

impl Task {
    /// A task holds its claims while it owns a workspace or is in flight.
    pub fn holds_claims(&self) -> bool {
        !self.phase.is_terminal() && (self.phase != Phase::Queued || self.workspace.is_some())
    }

    /// What the worker is told at its next start or wake: `resume`, inside the
    /// revision while there is one.
    pub(crate) fn instruction(&self) -> Option<Message> {
        match &self.revision {
            Some(changes) => Some(Message::Revised { changes: changes.clone(), also: self.resume.clone().map(Box::new) }),
            None => self.resume.clone(),
        }
    }

    /// The wait for `enqueue` is over: confirmed, or the task moved on.
    pub(crate) fn end_handover(&mut self, now: Ts) {
        if self.handover.take().is_some() {
            self.handover_secs += now - self.since;
        }
    }

    pub fn cost(&self) -> u32 {
        self.spent.values().sum()
    }

    /// Where `role` works.
    pub fn workspace_of(&self, role: Role) -> Option<&String> {
        match role {
            Role::Worker => self.workspace.as_ref(),
            Role::Reviewer => self.review_workspace.as_ref(),
        }
    }
}

/// What came of the work given to one profile.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tally {
    pub sessions: u32,
    /// Sessions that failed to start, exited or stalled.
    pub lost: u32,
    /// Review returns and queue rejections of its work.
    pub returned: u32,
    pub rejected: u32,
    pub landed: u32,
    pub cents: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionState {
    Starting,
    Busy,
    Idle,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: SessionId,
    pub task: TaskIx,
    pub role: Role,
    pub profile: String,
    pub pool: String,
    pub provider: String,
    pub ext: Option<String>,
    pub state: SessionState,
    /// Last state change or sign of life.
    pub since: Ts,
    pub nudged: bool,
}

impl Session {
    pub fn is_active(&self) -> bool {
        self.state != SessionState::Idle
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    Question,
    Escalation,
    BudgetExceeded,
    CostExceeded,
    /// The queue landed a commit other than the approved one.
    LandedOther,
    HumanGate,
    MainFlake,
    Leak,
    QueueSilent,
}

/// An operator hold: stops admission in one pool (or all) and optionally
/// stops merge-queue admission. Every transition checks the same predicate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    pub name: String,
    pub pool: Option<String>,
    pub enqueue: bool,
    pub reason: String,
    pub since: Ts,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub id: DecisionId,
    pub task: Option<TaskIx>,
    pub kind: DecisionKind,
    pub text: String,
    pub created: Ts,
    pub open: bool,
}
