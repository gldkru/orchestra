//! Drains the outbox through the configured adapters. Effects of one task
//! run in id order; different tasks run in parallel.

use crate::config::FileConfig;
use crate::driver::{self, Outcome};
use crate::store::{Leased, Store};
use anyhow::Result;
use orchestra_core::{Event, Ts};
use std::collections::BTreeMap;

#[derive(Debug, Default)]
pub struct Drained {
    pub done: usize,
    pub retried: usize,
    pub failed: usize,
    pub manual: usize,
}

/// Lease, run and settle one round of runnable effects.
pub fn drain(store: &mut Store, fc: &FileConfig, now: Ts) -> Result<Drained> {
    let rt = &fc.runtime;
    let leased = store.lease(now, rt.lease_secs, rt.max_parallel * 4)?;
    let mut d = Drained::default();
    // Ops without an adapter wait for `orchestra ack` (a person or an LLM
    // performs them): the zero-integration mode.
    let (runnable, manual): (Vec<Leased>, Vec<Leased>) = leased.into_iter().partition(|l| fc.handles.contains_key(l.outgoing.effect.handle_name()));
    for l in manual {
        store.mark(l.outgoing.id, "manual")?;
        d.manual += 1;
    }
    let mut groups: BTreeMap<String, Vec<Leased>> = BTreeMap::new();
    for l in runnable {
        let key = l.task.clone().unwrap_or_else(|| format!("#{}", l.outgoing.id));
        groups.entry(key).or_default().push(l);
    }
    let groups: Vec<Vec<Leased>> = groups.into_values().collect();
    // At most `max_parallel` threads, each running whole task groups.
    let per_thread = groups.len().div_ceil(rt.max_parallel.max(1)).max(1);
    let results: Vec<(u64, u32, Outcome)> = std::thread::scope(|scope| {
        let threads: Vec<_> = groups
            .chunks(per_thread)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .flatten()
                        .map(|l| {
                            let h = &fc.handles[l.outgoing.effect.handle_name()];
                            (l.outgoing.id, l.attempts, driver::run(h, &l.outgoing, &fc.dir))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        threads.into_iter().flat_map(|t| t.join().expect("adapter thread")).collect()
    });
    for (id, attempts, outcome) in results {
        match outcome {
            Outcome::Done { handle } => {
                store.settle(now, id, "done", None, Some(Event::EffectOk { effect: id, handle }))?;
                d.done += 1;
            }
            Outcome::Transient(e) if attempts + 1 < rt.max_attempts => {
                let backoff = rt.backoff_secs.saturating_mul(1 << attempts.min(10));
                store.retry_later(id, attempts + 1, now + backoff, &e)?;
                d.retried += 1;
            }
            Outcome::Transient(e) | Outcome::Permanent(e) => {
                store.settle(now, id, "failed", Some(&e), Some(Event::EffectFailed { effect: id, error: e.clone() }))?;
                d.failed += 1;
            }
        }
    }
    Ok(d)
}
