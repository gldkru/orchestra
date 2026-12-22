//! `orchestra run`: the engine at work, for as long as it can go on alone.
//!
//! There is no daemon. An agent starts `run` in the background; it returns
//! when somebody has to act, which wakes that agent. State is on disk, so
//! reports that arrive in between are picked up by the next `run`.

use crate::{finish, open_store, write_board};
use anyhow::{Context, Result, bail};
use orchestra_core::{DecisionKind, Event, view};
use orchestra_runtime::driver::{self, Outcome};
use orchestra_runtime::{FileConfig, Store, executor, now};
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};

/// Newest decision and manual effect already handed to a caller of `run`.
const TOLD: &str = "told";

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

/// One `run` per project. The lock goes with the process, so a killed one
/// leaves nothing to clean up.
fn lock(fc: &FileConfig) -> Result<File> {
    let path = fc.resolve(&fc.runtime.db).with_extension("run");
    let mut f = File::options().create(true).truncate(false).read(true).write(true).open(&path).with_context(|| format!("open {}", path.display()))?;
    // SAFETY: plain syscall on a descriptor we own.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let mut pid = String::new();
        f.read_to_string(&mut pid)?;
        bail!("`orchestra run` is already active here (pid {}); it returns when someone is needed", pid.trim());
    }
    f.set_len(0)?;
    f.rewind()?;
    write!(f, "{}", std::process::id())?;
    Ok(f)
}

pub fn run(mut fc: FileConfig, mut store: Store, once: bool, json: bool) -> Result<()> {
    let _lock = lock(&fc)?;
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: the handler only stores to an atomic. The round in progress
        // finishes, so no effect is left half recorded.
        unsafe { libc::signal(signal, stop as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }
    let mut next_tick = 0;
    let mut next_poll = vec![0; fc.polls.len()];
    let mut edited = None;
    loop {
        if let Some(new) = reload(&fc, &mut edited) {
            store = open_store(&new)?;
            next_tick = 0;
            next_poll = vec![0; new.polls.len()];
            fc = new;
        }
        let t = now();
        if t >= next_tick {
            let s = store.submit(t, &[Event::Tick])?;
            finish(&fc, &store, vec![(s.results, s.effects)], json)?;
            next_tick = t + fc.runtime.tick_secs;
        }
        let d = executor::drain(&mut store, &fc, now())?;
        let worked = d.done + d.failed + d.retried > 0;
        if worked {
            eprintln!("drained: {d:?}");
            write_board(&fc, &store)?;
        }
        for (poll, next) in fc.polls.iter().zip(&mut next_poll) {
            if now() < *next {
                continue;
            }
            if let Outcome::Transient(e) | Outcome::Permanent(e) = driver::run_poll(poll, &fc) {
                eprintln!("poll {}: {e}", poll.cmd.join(" "));
            }
            *next = now() + poll.every_secs;
        }
        if once || STOP.load(Ordering::Relaxed) {
            return Ok(());
        }
        if worked {
            continue;
        }
        // Reports and polls write from other processes.
        store.submit(now(), &[])?;
        if hand_over(&store)? {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(fc.runtime.poll_millis));
    }
}

/// Is it the caller's turn? True for a decision or manual effect no `run`
/// has reported yet, and when nothing moves without the caller. Prints what
/// is waiting.
fn hand_over(store: &Store) -> Result<bool> {
    let s = store.state();
    let decisions: Vec<_> = s.decisions.iter().filter(|d| d.open).collect();
    let manual: Vec<_> = store.outbox(false)?.into_iter().filter(|e| e.status == "manual").collect();
    let told = store.meta(TOLD)?.unwrap_or_default();
    let (d0, e0) = told.split_once(' ').and_then(|(d, e)| Some((d.parse().ok()?, e.parse().ok()?))).unwrap_or((0u32, 0i64));
    let d1 = decisions.iter().map(|d| d.id).max().unwrap_or(0).max(d0);
    let e1 = manual.iter().map(|e| e.id).max().unwrap_or(0).max(e0);
    let rest = view::at_rest(s) && !store.in_flight()?;
    if (d1, e1) == (d0, e0) && !rest {
        return Ok(false);
    }
    store.set_meta(TOLD, &format!("{d1} {e1}"))?;
    let open: Vec<_> = s.tasks.iter().filter(|t| !t.phase.is_terminal()).collect();
    if open.is_empty() && decisions.is_empty() && manual.is_empty() {
        println!("all tasks settled");
        return Ok(true);
    }
    for d in &decisions {
        let task = d.task.map_or("-", |ix| s.task(ix).spec.key.as_str());
        let how = match d.kind {
            DecisionKind::Question => format!("orchestra answer {task} \"<text>\""),
            DecisionKind::HumanGate => format!("a person decides: orchestra approve {task}"),
            DecisionKind::Escalation => format!("orchestra resolve {} retry [--profile P] | return --findings \"<text>\" | accept | cancel", d.id),
            DecisionKind::BudgetExceeded => format!("orchestra resolve {} accept | retry | cancel", d.id),
            DecisionKind::CostExceeded => format!("orchestra resolve {} accept (grant the budget again) | return --findings \"<text>\" | cancel", d.id),
            DecisionKind::LandedOther => format!("look at what landed, then orchestra resolve {} accept (it counts as this task) | retry (enqueue the approved commit) | cancel", d.id),
            DecisionKind::MainFlake | DecisionKind::Leak | DecisionKind::QueueSilent => format!("fix it, then orchestra resolve {} dismiss", d.id),
        };
        println!("decision {} {:?} {task}: {}\n  -> {how}", d.id, d.kind, d.text);
    }
    for e in &manual {
        println!("manual effect {} {}: {}\n  -> do it, then orchestra ack {} [--handle H | --fail E]", e.id, e.op, e.json, e.id);
    }
    if rest {
        for t in open {
            println!("task {} {:?}: waits for {}", t.spec.key, t.phase, view::waiting_on(s, t));
        }
    } else {
        println!("other work goes on: start `orchestra run` again right after acting on this");
    }
    Ok(true)
}

/// The config after an edit, so `run` and one-shot commands follow the same
/// policy. An edit counts once two rounds read the same text (`edited`,
/// with whether it was tried: the file may be half written). A broken file is reported once and the
/// running config stays.
fn reload(fc: &FileConfig, edited: &mut Option<(String, bool)>) -> Option<FileConfig> {
    let text = std::fs::read_to_string(&fc.path).ok()?;
    if text == fc.text {
        *edited = None;
        return None;
    }
    match edited {
        Some((seen, tried)) if *seen == text => {
            if std::mem::replace(tried, true) {
                return None;
            }
        }
        _ => {
            *edited = Some((text, false));
            return None;
        }
    }
    match FileConfig::parse(&text, &fc.path) {
        Ok(new) => {
            *edited = None;
            Some(new)
        }
        Err(e) => {
            eprintln!("{}: {e:#}; keeping the running config", fc.path.display());
            None
        }
    }
}
