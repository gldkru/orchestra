//! Queued tasks grouped by what can block them, so that one blocked task
//! answers for its whole group and admission never walks the backlog.
//! Derived data: maintained from the tasks `State` saw change, and equal
//! after every step to what `State::rebuild` computes.

use crate::model::*;
use crate::state::{Key, State, key};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

/// Everything admission asks of a queued task whose dependencies are met,
/// apart from its place in line and its stack.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Class {
    /// The idle session's profile if one waits, else the task's.
    pub profile: String,
    /// An idle session waits: it needs no new session slot.
    pub wake: bool,
    /// Claims to check against holders; empty once the task holds them.
    pub claims: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    /// Behind this dependency or stacked parent.
    Waiting(TaskIx),
    Ready(Arc<Class>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Slot {
    key: Key,
    place: Place,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Queue {
    slots: HashMap<TaskIx, Slot>,
    /// No entry is empty.
    pub ready: BTreeMap<Arc<Class>, BTreeSet<Key>>,
    /// The first task of each ready class, by `(profile, wake)`: whatever
    /// fills a pool refuses all of them at once, and a pass reads only as far
    /// into the rest as it starts work.
    pub heads: BTreeMap<(String, bool), BTreeMap<Key, Arc<Class>>>,
    /// Blocker -> queued tasks behind it. No entry is empty.
    waiting: HashMap<TaskIx, BTreeSet<TaskIx>>,
    /// Queued tasks that hold claims: they kept a workspace.
    pub holding: BTreeSet<TaskIx>,
    /// Tasks touched since the last `State::flush`.
    pub dirty: Vec<TaskIx>,
}

/// The first unmet dependency. Landing is final and a head is never
/// dropped, so a met one stays met.
fn blocker(s: &State, t: &Task) -> Option<TaskIx> {
    let after = t.after.iter().find(|d| s.task(**d).phase != Phase::Landed);
    after.copied().or_else(|| t.stacked_on.filter(|p| s.task(*p).head.is_none()))
}

impl Queue {
    /// Bring one task's entry up to date.
    pub fn place(&mut self, s: &State, ix: TaskIx) {
        let t = s.task(ix);
        if t.phase != Phase::Queued {
            self.remove(ix);
            self.holding.remove(&ix);
            return;
        }
        if t.holds_claims() && !t.spec.claims.is_empty() {
            self.holding.insert(ix);
        } else {
            self.holding.remove(&ix);
        }
        let key = key(t, ix);
        let blocked_on = blocker(s, t);
        let (profile, wake) = match t.worker {
            Some(w) => (&s.sessions[&w].profile, true),
            None => (&t.profile, false),
        };
        let claims: &[String] = if t.holds_claims() { &[] } else { &t.spec.claims };
        let unchanged = self.slots.get(&ix).is_some_and(|slot| {
            slot.key == key
                && match (&slot.place, blocked_on) {
                    (Place::Waiting(a), Some(b)) => *a == b,
                    (Place::Ready(c), None) => c.wake == wake && c.profile == *profile && c.claims == claims,
                    _ => false,
                }
        });
        if unchanged {
            return;
        }
        self.remove(ix);
        let place = match blocked_on {
            Some(b) => {
                self.waiting.entry(b).or_default().insert(ix);
                Place::Waiting(b)
            }
            None => {
                let class = Class { profile: profile.clone(), wake, claims: claims.to_vec() };
                let class = match self.ready.get_key_value(&class) {
                    Some((shared, _)) => shared.clone(),
                    None => Arc::new(class),
                };
                let set = self.ready.entry(class.clone()).or_default();
                let head = set.first().copied();
                set.insert(key);
                if head.is_none_or(|h| key < h) {
                    let heads = self.heads.entry((class.profile.clone(), class.wake)).or_default();
                    if let Some(h) = head {
                        heads.remove(&h);
                    }
                    heads.insert(key, class.clone());
                }
                Place::Ready(class)
            }
        };
        self.slots.insert(ix, Slot { key, place });
    }

    /// The queued tasks behind `ix`, to place again once it changed.
    pub fn behind(&self, ix: TaskIx) -> impl Iterator<Item = TaskIx> + '_ {
        self.waiting.get(&ix).into_iter().flatten().copied()
    }

    fn remove(&mut self, ix: TaskIx) {
        let Some(slot) = self.slots.remove(&ix) else { return };
        match slot.place {
            Place::Waiting(b) => {
                let set = self.waiting.get_mut(&b).expect("waiting task is listed");
                set.remove(&ix);
                if set.is_empty() {
                    self.waiting.remove(&b);
                }
            }
            Place::Ready(class) => {
                let set = self.ready.get_mut(&class).expect("ready task is listed");
                set.remove(&slot.key);
                let next = set.first().copied();
                if next.is_none() {
                    self.ready.remove(&class);
                }
                let group = (class.profile.clone(), class.wake);
                let Some(heads) = self.heads.get_mut(&group) else { return };
                if heads.remove(&slot.key).is_some()
                    && let Some(next) = next
                {
                    heads.insert(next, class);
                }
                if heads.is_empty() {
                    self.heads.remove(&group);
                }
            }
        }
    }
}
