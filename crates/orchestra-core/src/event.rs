//! The two wire vocabularies: `Event` (everything that enters the engine) and
//! `Effect` (every side effect it asks an adapter to perform).

use crate::model::{DecisionId, DecisionKind, EffectId, Message, Role, SessionId, TaskSpec, Ts};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Worker completion report. The engine validates it instead of trusting it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub branch: String,
    pub head: String,
    /// Commit the branch is based on (checked for stacked tasks).
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub diff_lines: u32,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub ordinals: BTreeMap<String, u32>,
    /// Uncommitted changes remain in the workspace.
    #[serde(default)]
    pub dirty: bool,
    #[serde(default)]
    pub summary: String,
    /// Paths the branch changes against its base.
    #[serde(default)]
    pub files: Vec<String>,
    /// Git found the patch equal to the one this task reported before.
    #[serde(default)]
    pub same_patch: bool,
}

/// A task in flight under another process, with what exists of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Adoption {
    pub task: TaskSpec,
    pub phase: crate::adopt::AdoptPhase,
    #[serde(default)]
    pub workspace: Option<String>,
    /// Handle of the live worker session, if any.
    #[serde(default)]
    pub worker: Option<String>,
    #[serde(default)]
    pub reviewer: Option<String>,
    #[serde(default)]
    pub review_workspace: Option<String>,
    #[serde(default)]
    pub head: Option<String>,
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub ordinals: std::collections::BTreeMap<String, u32>,
    /// The open question, for `waiting_answer`.
    #[serde(default)]
    pub question: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case", rename_all_fields = "snake_case")]
pub enum Verdict {
    Pass,
    Return { findings: String },
    Block { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "snake_case")]
pub enum Rejection {
    Conflict { files: Vec<String> },
    Checks { log: String },
    Other { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", rename_all_fields = "snake_case")]
pub enum Resolution {
    /// Restart the task's current stage, optionally with another profile.
    Retry { profile: Option<String> },
    /// Proceed past the gate that escalated (budget, review block).
    Accept,
    /// Send findings back to the worker: rework, then review again;
    /// optionally on another profile (and so possibly another pool).
    Return { findings: String, profile: Option<String> },
    Cancel,
    /// Acknowledge an informational decision.
    Dismiss,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "snake_case", deny_unknown_fields)]
pub enum Event {
    // Coordinator / human commands.
    AddTasks { tasks: Vec<TaskSpec> },
    /// Take over tasks already in flight elsewhere (see `adopt.rs`).
    Adopt { tasks: Vec<Adoption> },
    Cancel { task: String },
    /// The brief of a task changed; `text` says what.
    Revise { task: String, text: String },
    Answer { task: String, text: String },
    Approve { task: String },
    Resolve { decision: DecisionId, resolution: Resolution },
    /// Stop admission in `pool` (all pools when `None`); with `enqueue`,
    /// also stop merge-queue admission.
    Hold { name: String, #[serde(default)] pool: Option<String>, #[serde(default)] enqueue: bool, reason: String },
    Release { name: String },
    // Adapter results for an `Effect`.
    EffectOk { effect: EffectId, #[serde(default)] handle: Option<String> },
    EffectFailed { effect: EffectId, error: String },
    // Agent runtime signals, addressed by engine session id.
    Done { session: SessionId, report: Report },
    Ask { session: SessionId, question: String },
    Heartbeat { session: SessionId },
    Exited { session: SessionId, reason: String },
    /// `head` binds the verdict to the commit reviewed; a verdict for an
    /// older head is stale.
    Verdict { session: SessionId, #[serde(default)] head: Option<String>, verdict: Verdict },
    RateLimited { provider: String, until: Ts },
    /// Spent so far in the session's workspace, by every session in it.
    Usage { session: SessionId, cents: u32 },
    Pressure { pool: String, high: bool },
    // Merge queue signals, addressed by branch.
    Landed { branch: String, head: String, #[serde(default)] main: Option<String> },
    Rejected { branch: String, head: String, reason: Rejection },
    MainFlake { test: String },
    /// Clock advance; drives watchdogs.
    Tick,
}

impl Event {
    /// Commands come from a person or LLM and are validated with an error
    /// reply. Signals from adapters are never refused: stale ones are noted.
    pub fn is_command(&self) -> bool {
        matches!(
            self,
            Event::AddTasks { .. }
                | Event::Adopt { .. }
                | Event::Cancel { .. }
                | Event::Revise { .. }
                | Event::Answer { .. }
                | Event::Approve { .. }
                | Event::Resolve { .. }
                | Event::Hold { .. }
                | Event::Release { .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", rename_all_fields = "snake_case")]
pub enum Effect {
    CreateWorkspace { task: String, role: Role, branch: String, base: String },
    RemoveWorkspace { task: String, workspace: String },
    StartSession {
        session: SessionId,
        task: String,
        role: Role,
        profile: String,
        pool: String,
        workspace: String,
        branch: String,
        brief: Vec<String>,
        message: Option<Message>,
    },
    SendMessage { session: SessionId, handle: String, task: String, message: Message },
    /// `checkpoint`: the task continues later, so the adapter must save
    /// uncommitted work (e.g. a WIP commit on a private ref) before stopping.
    StopSession { session: SessionId, handle: String, task: String, checkpoint: bool },
    Enqueue { task: String, branch: String, head: String, priority: String },
    Dequeue { task: String, branch: String },
    Notify { decision: DecisionId, task: Option<String>, kind: DecisionKind, text: String },
}

impl Effect {
    pub fn handle_name(&self) -> &'static str {
        match self {
            Effect::CreateWorkspace { .. } => "create_workspace",
            Effect::RemoveWorkspace { .. } => "remove_workspace",
            Effect::StartSession { .. } => "start_session",
            Effect::SendMessage { .. } => "send_message",
            Effect::StopSession { .. } => "stop_session",
            Effect::Enqueue { .. } => "enqueue",
            Effect::Dequeue { .. } => "dequeue",
            Effect::Notify { .. } => "notify",
        }
    }
}

/// An effect with its id. The id doubles as the adapter's idempotency key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outgoing {
    pub id: EffectId,
    #[serde(flatten)]
    pub effect: Effect,
}

/// Result of one reducer step.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub effects: Vec<Outgoing>,
    /// Ignored or stale signals, for the audit log.
    pub notes: Vec<String>,
}
