//! Store durability and adapter execution against a real SQLite file and
//! real subprocesses.

use orchestra_core::{Event, Phase, Tier};
use orchestra_core::sim::presets::task;
use orchestra_runtime::driver::{self, Outcome};
use orchestra_runtime::{FileConfig, Store, executor};
use std::path::Path;

const POLICY: &str = r#"
[[pools]]
name = "work"
max_sessions = 2
max_active = 2

[[profiles]]
name = "w"
pool = "work"

[routing]
default = "w"
"#;

/// Adapters that succeed and print a handle (the effect id).
fn handles(all: bool) -> String {
    let ops = ["create_workspace", "remove_workspace", "start_session", "send_message", "stop_session", "enqueue", "dequeue", "notify"];
    let ops = if all { &ops[..] } else { &ops[..1] };
    ops.iter().map(|op| format!("[handles.{op}]\ncmd = [\"sh\", \"-c\", \"cat >/dev/null; echo h$ORCHESTRA_EFFECT_ID\"]\n")).collect()
}

fn open(dir: &Path, extra: &str) -> (FileConfig, Store) {
    let fc = FileConfig::parse(&format!("{POLICY}\n{extra}"), &dir.join("orchestra.toml")).unwrap();
    let store = Store::open(&dir.join("o.db"), fc.engine.clone(), fc.runtime.keep_events).unwrap();
    (fc, store)
}

#[test]
fn effects_run_through_adapters_and_state_survives_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let (fc, mut store) = open(dir.path(), &handles(true));
    store.submit(100, &[Event::AddTasks { tasks: vec![task("a", Tier::S), task("b", Tier::S), task("c", Tier::S)] }]).unwrap();
    for _ in 0..3 {
        executor::drain(&mut store, &fc, 101).unwrap();
    }
    let phases: Vec<Phase> = store.state().tasks.iter().map(|t| t.phase).collect();
    assert_eq!(phases, [Phase::Running, Phase::Running, Phase::Queued], "two slots");
    let before = store.state().clone();
    drop(store);
    let (_, reopened) = open(dir.path(), &handles(true));
    assert_eq!(reopened.state(), &before);
    assert!(reopened.outbox(false).unwrap().is_empty(), "every effect settled");
}

#[test]
fn a_backing_off_effect_blocks_later_effects_of_its_task() {
    let dir = tempfile::tempdir().unwrap();
    let flaky_stop = "[handles.stop_session]\ncmd = [\"sh\", \"-c\", \"exit 75\"]\n";
    let ok: String = handles(true).split("[handles.").filter(|h| !h.is_empty() && !h.starts_with("stop_session")).map(|h| format!("[handles.{h}")).collect();
    let (fc, mut store) = open(dir.path(), &format!("{ok}{flaky_stop}"));
    store.submit(1, &[Event::AddTasks { tasks: vec![task("a", Tier::S)] }]).unwrap();
    executor::drain(&mut store, &fc, 2).unwrap();
    executor::drain(&mut store, &fc, 3).unwrap();
    assert_eq!(store.state().tasks[0].phase, Phase::Running);
    store.submit(4, &[Event::Cancel { task: "a".into() }]).unwrap();
    let d = executor::drain(&mut store, &fc, 5).unwrap();
    assert_eq!((d.retried, d.done), (1, 0), "only the stop ran; the removal waits behind it");
    let rows = store.outbox(false).unwrap();
    let ops: Vec<(&str, u32)> = rows.iter().map(|r| (r.op.as_str(), r.attempts)).collect();
    assert_eq!(ops, [("stop_session", 1), ("remove_workspace", 0)]);
}

#[test]
fn ops_without_adapters_wait_for_manual_ack() {
    let dir = tempfile::tempdir().unwrap();
    let (fc, mut store) = open(dir.path(), "");
    store.submit(1, &[Event::AddTasks { tasks: vec![task("a", Tier::S)] }]).unwrap();
    let d = executor::drain(&mut store, &fc, 2).unwrap();
    assert_eq!(d.manual, 1);
    let rows = store.outbox(false).unwrap();
    assert_eq!((rows[0].op.as_str(), rows[0].status.as_str()), ("create_workspace", "manual"));
    let id = rows[0].id as u64;
    let s = store.settle(3, id, "done", None, Some(Event::EffectOk { effect: id, handle: Some("ws".into()) })).unwrap().unwrap();
    assert!(s.effects.iter().any(|o| o.effect.handle_name() == "start_session"));
    assert_eq!(store.state().tasks[0].phase, Phase::Starting);
}

/// An engine with other rules must not decide logged events again.
#[test]
fn the_log_is_never_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let (_, mut a) = open(dir.path(), "");
    let (_, mut b) = open(dir.path(), "");
    a.submit(1, &[Event::AddTasks { tasks: vec![task("a", Tier::S)] }]).unwrap();
    // What the log says is no longer what happened.
    let db = rusqlite::Connection::open(dir.path().join("o.db")).unwrap();
    db.execute("UPDATE events SET json = '{}'", []).unwrap();
    b.submit(2, &[Event::AddTasks { tasks: vec![task("b", Tier::S)] }]).unwrap();
    assert_eq!(b.state().tasks.len(), 2, "another process sees the change");
    drop((a, b));
    assert_eq!(open(dir.path(), "").1.state().tasks.len(), 2);

    // Up to 0.1 the state could lag behind the log.
    db.execute("DELETE FROM snapshot", []).unwrap();
    let fc = FileConfig::parse(POLICY, &dir.path().join("orchestra.toml")).unwrap();
    assert!(Store::open(&dir.path().join("o.db"), fc.engine, 0).err().unwrap().to_string().contains("before 0.2"));
}

/// `(events, oldest seq, newest seq)` of the log.
fn log_span(dir: &Path) -> (i64, i64, i64) {
    let db = rusqlite::Connection::open(dir.join("o.db")).unwrap();
    db.query_row("SELECT COUNT(*), MIN(seq), MAX(seq) FROM events", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap()
}

/// One logged event per batch; the clock stands still, so no watchdog fires.
fn ticks(store: &mut Store, n: usize) {
    for _ in 0..n {
        store.submit(10, &[Event::Tick]).unwrap();
    }
}

#[test]
fn the_log_is_cut_back_when_a_tenth_over_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let config = format!("[runtime]\nkeep_events = 20\n{}", handles(true));
    let (fc, mut store) = open(dir.path(), &config);
    store.submit(1, &[Event::AddTasks { tasks: vec![task("a", Tier::S)] }]).unwrap();
    executor::drain(&mut store, &fc, 2).unwrap();
    executor::drain(&mut store, &fc, 3).unwrap();
    assert!(!store.outbox(true).unwrap().is_empty());
    let (_, _, newest) = log_span(dir.path());
    ticks(&mut store, 22 - newest as usize);
    assert_eq!(log_span(dir.path()), (22, 1, 22), "a tenth over is allowed");
    ticks(&mut store, 1);
    assert_eq!(log_span(dir.path()), (20, 4, 23));
    assert!(store.outbox(true).unwrap().is_empty(), "settled before the deleted events");
    ticks(&mut store, 100);
    let (len, first, last) = log_span(dir.path());
    assert!((20..=22).contains(&len), "{len}");
    assert_eq!((last, last - first + 1), (123, len), "seq goes on");

    let before = store.state().clone();
    drop(store);
    let (_, mut store) = open(dir.path(), &config);
    assert_eq!(store.state(), &before);
    ticks(&mut store, 1);
    assert_eq!(log_span(dir.path()).2, 124);
}

#[test]
fn compaction_keeps_unsettled_effects_and_what_they_wait_behind() {
    let dir = tempfile::tempdir().unwrap();
    let limit = "[runtime]\nkeep_events = 5\nbackoff_secs = 1\n";
    let flaky_stop = "[handles.stop_session]\ncmd = [\"sh\", \"-c\", \"exit 75\"]\n";
    let ok: String = handles(true).split("[handles.").filter(|h| !h.is_empty() && !h.starts_with("stop_session")).map(|h| format!("[handles.{h}")).collect();
    let (fc, mut store) = open(dir.path(), &format!("{limit}{ok}{flaky_stop}"));
    store.submit(1, &[Event::AddTasks { tasks: vec![task("a", Tier::S), task("b", Tier::S)] }]).unwrap();
    executor::drain(&mut store, &fc, 2).unwrap();
    executor::drain(&mut store, &fc, 3).unwrap();
    store.submit(4, &[Event::Cancel { task: "a".into() }]).unwrap();
    executor::drain(&mut store, &fc, 5).unwrap();
    ticks(&mut store, 30);
    let ops = |store: &Store| -> Vec<(String, String)> { store.outbox(true).unwrap().into_iter().map(|r| (r.op, r.status)).collect() };
    let row = |op: &str, status: &str| (op.to_string(), status.to_string());
    assert_eq!(
        ops(&store),
        [row("create_workspace", "done"), row("start_session", "done"), row("stop_session", "pending"), row("remove_workspace", "pending")],
        "b's settled effects are gone, a's history is whole"
    );

    drop(store);
    let (fc, mut store) = open(dir.path(), &format!("{limit}{}", handles(true)));
    executor::drain(&mut store, &fc, 100).unwrap();
    executor::drain(&mut store, &fc, 101).unwrap();
    assert!(store.outbox(false).unwrap().is_empty(), "both ran, in order");
    ticks(&mut store, 30);
    assert!(store.outbox(true).unwrap().is_empty());
}

#[test]
fn keep_events_zero_keeps_everything_and_a_0_2_0_outbox_is_upgraded() {
    let dir = tempfile::tempdir().unwrap();
    let (fc, mut store) = open(dir.path(), &format!("[runtime]\nkeep_events = 0\n{}", handles(true)));
    store.submit(1, &[Event::AddTasks { tasks: vec![task("a", Tier::S)] }]).unwrap();
    executor::drain(&mut store, &fc, 2).unwrap();
    executor::drain(&mut store, &fc, 3).unwrap();
    ticks(&mut store, 30);
    let (len, first, _) = log_span(dir.path());
    assert!(len > 30 && first == 1);
    let rows = store.outbox(true).unwrap().len();
    drop(store);

    let db = rusqlite::Connection::open(dir.path().join("o.db")).unwrap();
    db.execute("ALTER TABLE outbox DROP COLUMN settled", []).unwrap();
    let (_, mut store) = open(dir.path(), "[runtime]\nkeep_events = 5\n");
    assert_eq!(store.outbox(true).unwrap().len(), rows, "opening deletes nothing");
    ticks(&mut store, 1);
    assert_eq!(log_span(dir.path()).0, 5);
    assert!(store.outbox(true).unwrap().iter().all(|r| r.status != "done"));
}

#[test]
fn a_policy_change_keeps_the_state() {
    let dir = tempfile::tempdir().unwrap();
    let (_, mut store) = open(dir.path(), "");
    store.submit(1, &[Event::AddTasks { tasks: vec![task("a", Tier::S), task("b", Tier::S), task("c", Tier::S)] }]).unwrap();
    let before = store.state().clone();
    drop(store);
    let (_, mut store) = open(dir.path(), "[engine]\nstall_secs = 60\n");
    assert!(store.policy_change.is_none(), "opening records nothing");
    assert_eq!(store.state(), &before);
    store.submit(2, &[Event::Tick]).unwrap();
    assert!(store.policy_change.is_some());
}

/// A refused command writes no state, so it must not admit under a policy
/// that has just made room.
#[test]
fn a_refused_command_after_a_policy_change_admits_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (_, mut store) = open(dir.path(), "[[providers]]\nname = \"\"\nmax_active = 1\n");
    store.submit(1, &[Event::AddTasks { tasks: vec![task("a", Tier::S), task("b", Tier::S)] }]).unwrap();
    let (_, mut store) = open(dir.path(), "");
    let refused = store.submit(2, &[Event::Cancel { task: "nobody".into() }]).unwrap();
    assert!(refused.results[0].is_err() && refused.effects.is_empty());
    assert!(!store.submit(3, &[Event::Tick]).unwrap().effects.is_empty());
}

#[test]
fn driver_classifies_exit_codes_and_kills_on_timeout() {
    let o = orchestra_core::Outgoing { id: 7, effect: orchestra_core::Effect::Dequeue { task: "t".into(), branch: "b".into() } };
    let h = |script: &str, timeout_secs| orchestra_runtime::config::HandleConfig {
        cmd: vec!["sh".into(), "-c".into(), script.into()],
        timeout_secs,
        env: Default::default(),
    };
    let dir = tempfile::tempdir().unwrap();
    let (fc, _) = open(dir.path(), "");
    assert_eq!(driver::run(&h(r#"echo '{"handle":"x"}'"#, 5), &o, &fc), Outcome::Done { handle: Some("x".into()) });
    assert!(matches!(driver::run(&h("echo busy >&2; exit 75", 5), &o, &fc), Outcome::Transient(e) if e == "busy"));
    assert!(matches!(driver::run(&h("exit 3", 5), &o, &fc), Outcome::Permanent(_)));
    let started = std::time::Instant::now();
    // The grandchild holds stdout open; killing the group must end it too.
    assert!(matches!(driver::run(&h("sleep 30 & sleep 30", 1), &o, &fc), Outcome::Transient(e) if e.contains("timeout")));
    assert!(started.elapsed().as_secs() < 5);
}
