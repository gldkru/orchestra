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
}

impl Message {
    /// Mechanical rework skips re-review; findings rework does not.
    pub fn is_mechanical(&self) -> bool {
        !matches!(self, Message::Return { .. })
    }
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
    /// The rework in progress skips review when mechanical.
    pub mechanical: bool,
    pub review_passed: bool,
    pub human_approved: bool,
    pub budget_accepted: bool,
    pub escalated_from: Option<Phase>,
    pub landed_at: Option<Ts>,
}

impl Task {
    /// A task holds its claims while it owns a workspace or is in flight.
    pub fn holds_claims(&self) -> bool {
        !self.phase.is_terminal() && (self.phase != Phase::Queued || self.workspace.is_some())
    }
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
