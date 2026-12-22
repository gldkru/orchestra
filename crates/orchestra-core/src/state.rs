//! Engine state plus the derived indexes the scheduler needs to stay
//! sub-linear. Indexes are rebuilt on load, never serialized.

use crate::event::{Effect, Outgoing};
use crate::model::*;
use crate::queue::Queue;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// What an in-flight effect will settle when its result arrives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pending {
    Workspace { task: TaskIx, role: Role },
    Session { task: TaskIx, session: SessionId },
    Enqueue { task: TaskIx },
    Message { task: TaskIx, session: SessionId },
    Stop { session: SessionId },
    Remove { task: TaskIx },
    Fire,
}

/// Scheduling key: priority rank, then highest level first, then age,
/// then insertion order.
pub type Key = (u8, Reverse<u32>, Ts, TaskIx);

const PHASES: usize = Phase::Cancelled as usize + 1;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Index {
    keys: HashMap<String, TaskIx>,
    branches: HashMap<String, TaskIx>,
    by_phase: Vec<BTreeSet<Key>>,
    children: HashMap<TaskIx, Vec<TaskIx>>,
    pub(crate) queue: Queue,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub now: Ts,
    pub tasks: Vec<Task>,
    pub sessions: BTreeMap<SessionId, Session>,
    pub decisions: Vec<Decision>,
    pub pending: BTreeMap<EffectId, Pending>,
    /// Next free ordinal per lane; advanced on landing.
    pub lane_next: BTreeMap<String, u32>,
    /// Ordinal lanes: the one task allowed to renumber and enqueue. Without
    /// it every waiting task would renumber after each landing: O(M^2).
    pub lane_holder: BTreeMap<String, TaskIx>,
    /// Provider -> rate-limit cooldown end.
    pub cooldown: BTreeMap<String, Ts>,
    /// Pools reporting host pressure.
    pub pressure: BTreeSet<String>,
    pub holds: BTreeMap<String, Hold>,
    /// Per profile.
    #[serde(default)]
    pub tally: BTreeMap<String, Tally>,
    pub next_effect: EffectId,
    pub next_session: SessionId,
    #[serde(skip)]
    pub idx: Index,
    #[serde(skip)]
    pub out: Vec<Outgoing>,
}

impl State {
    pub fn new(cfg: &crate::Config) -> Self {
        let mut s = State { next_effect: 1, next_session: 1, ..Default::default() };
        for lane in &cfg.lanes {
            if let Some(n) = lane.next {
                s.lane_next.insert(lane.name.clone(), n);
            }
        }
        s.rebuild();
        s
    }

    /// Recompute derived indexes after deserialization.
    pub fn rebuild(&mut self) {
        let mut idx = Index { by_phase: vec![BTreeSet::new(); PHASES], ..Default::default() };
        for (i, t) in self.tasks.iter().enumerate() {
            let ix = i as TaskIx;
            idx.keys.insert(t.spec.key.clone(), ix);
            idx.branches.insert(t.branch.clone(), ix);
            idx.by_phase[t.phase as usize].insert(key(t, ix));
            if let Some(p) = t.stacked_on {
                idx.children.entry(p).or_default().push(ix);
            }
        }
        self.idx = idx;
        let mut queue = Queue::default();
        for ix in 0..self.tasks.len() as TaskIx {
            queue.place(self, ix);
        }
        self.idx.queue = queue;
    }

    /// Re-index the queued work among the tasks touched since the last call.
    pub(crate) fn flush(&mut self) {
        if self.idx.queue.dirty.is_empty() {
            return;
        }
        let mut queue = std::mem::take(&mut self.idx.queue);
        let mut behind = Vec::new();
        while let Some(ix) = queue.dirty.pop() {
            queue.place(self, ix);
            behind.extend(queue.behind(ix));
            for w in behind.drain(..) {
                queue.place(self, w);
            }
        }
        self.idx.queue = queue;
    }

    pub fn task_ix(&self, key: &str) -> Option<TaskIx> {
        self.idx.keys.get(key).copied()
    }

    pub fn branch_ix(&self, branch: &str) -> Option<TaskIx> {
        self.idx.branches.get(branch).copied()
    }

    pub fn task(&self, ix: TaskIx) -> &Task {
        &self.tasks[ix as usize]
    }

    /// The only way to change a task in place: it marks the task for re-indexing.
    pub fn task_mut(&mut self, ix: TaskIx) -> &mut Task {
        self.idx.queue.dirty.push(ix);
        &mut self.tasks[ix as usize]
    }

    pub fn children(&self, ix: TaskIx) -> &[TaskIx] {
        self.idx.children.get(&ix).map_or(&[], Vec::as_slice)
    }

    /// Tasks in `phase`, in scheduling order.
    pub fn in_phase(&self, phase: Phase) -> impl Iterator<Item = TaskIx> + '_ {
        self.idx.by_phase[phase as usize].iter().map(|k| k.3)
    }

    pub fn count_phase(&self, phase: Phase) -> usize {
        self.idx.by_phase[phase as usize].len()
    }

    pub fn insert_task(&mut self, task: Task) -> TaskIx {
        let ix = self.tasks.len() as TaskIx;
        self.idx.keys.insert(task.spec.key.clone(), ix);
        self.idx.branches.insert(task.branch.clone(), ix);
        self.idx.by_phase[task.phase as usize].insert(key(&task, ix));
        if let Some(p) = task.stacked_on {
            self.idx.children.entry(p).or_default().push(ix);
        }
        self.tasks.push(task);
        self.idx.queue.dirty.push(ix);
        ix
    }

    pub fn set_phase(&mut self, ix: TaskIx, phase: Phase) {
        let now = self.now;
        let t = &mut self.tasks[ix as usize];
        if t.phase == phase {
            return;
        }
        self.idx.by_phase[t.phase as usize].remove(&key(t, ix));
        *t.time_in.entry(t.phase).or_default() += now - t.since;
        t.end_handover(now);
        t.phase = phase;
        t.since = now;
        self.idx.by_phase[phase as usize].insert(key(t, ix));
        self.idx.queue.dirty.push(ix);
    }

    pub fn emit(&mut self, effect: Effect, pending: Pending) -> EffectId {
        let id = self.next_effect;
        self.next_effect += 1;
        if pending != Pending::Fire {
            self.pending.insert(id, pending);
        }
        self.out.push(Outgoing { id, effect });
        id
    }

    pub fn session_handle(&self, id: SessionId) -> Option<&str> {
        self.sessions.get(&id).and_then(|s| s.ext.as_deref())
    }

    /// Open a decision unless an equal one is already open. Returns its id.
    pub fn decide(&mut self, task: Option<TaskIx>, kind: DecisionKind, text: String) -> DecisionId {
        if let Some(d) = self.decisions.iter().find(|d| d.open && d.task == task && d.kind == kind && (task.is_some() || d.text == text)) {
            return d.id;
        }
        let id = self.decisions.len() as DecisionId + 1;
        self.decisions.push(Decision { id, task, kind, text: text.clone(), created: self.now, open: true });
        let task_key = task.map(|ix| self.task(ix).spec.key.clone());
        self.emit(Effect::Notify { decision: id, task: task_key, kind, text }, Pending::Fire);
        id
    }

    pub fn close_decisions(&mut self, task: TaskIx, kinds: &[DecisionKind]) {
        for d in &mut self.decisions {
            if d.open && d.task == Some(task) && kinds.contains(&d.kind) {
                d.open = false;
            }
        }
    }

    pub fn decision_mut(&mut self, id: DecisionId) -> Option<&mut Decision> {
        self.decisions.get_mut(id.checked_sub(1)? as usize)
    }

    /// Recompute `level` for every task, then the indexes keyed by it.
    /// O(V + E); runs when tasks are added.
    pub fn recompute_levels(&mut self) {
        let n = self.tasks.len();
        let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (d, t) in self.tasks.iter().enumerate() {
            for p in t.after.iter().chain(&t.stacked_on) {
                dependents[*p as usize].push(d);
            }
        }
        // Iterative post-order DFS; the graph is acyclic (checked on add).
        let mut level = vec![0u32; n];
        for root in 0..n {
            let mut stack = vec![(root, 0usize)];
            while let Some((v, i)) = stack.pop() {
                if level[v] != 0 && i == 0 {
                    continue;
                }
                if let Some(&d) = dependents[v].get(i) {
                    stack.push((v, i + 1));
                    if level[d] == 0 {
                        stack.push((d, 0));
                    }
                } else {
                    level[v] = 1 + dependents[v].iter().map(|d| level[*d]).max().unwrap_or(0);
                }
            }
        }
        for (t, l) in self.tasks.iter_mut().zip(level) {
            t.level = l;
        }
        self.rebuild();
    }

    pub fn tally(&mut self, profile: &str) -> &mut Tally {
        if !self.tally.contains_key(profile) {
            self.tally.insert(profile.to_string(), Tally::default());
        }
        self.tally.get_mut(profile).expect("just inserted")
    }

    pub fn held(&self, pool: &str) -> bool {
        self.holds.values().any(|h| h.pool.as_deref().is_none_or(|p| p == pool))
    }

    pub fn enqueue_held(&self) -> bool {
        self.holds.values().any(|h| h.enqueue)
    }

    pub fn release_lanes(&mut self, ix: TaskIx) {
        self.lane_holder.retain(|_, holder| *holder != ix);
    }
}

pub(crate) fn key(t: &Task, ix: TaskIx) -> Key {
    (t.rank, Reverse(t.level), t.created, ix)
}

/// Claims overlap when equal or when one is a path prefix of the other at a
/// `/` boundary (`crates/a` overlaps `crates/a/src`, not `crates/ab`).
pub fn claims_overlap(a: &str, b: &str) -> bool {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    long.starts_with(short)
        && (long.len() == short.len() || short.ends_with('/') || long.as_bytes()[short.len()] == b'/')
}
