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
    let store = Store::open(&dir.join("o.db"), fc.engine.clone(), 2).unwrap();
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
    assert_eq!(reopened.state(), &before, "snapshot + replay reproduce the state");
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

#[test]
fn policy_change_snapshots_under_the_old_policy() {
    let dir = tempfile::tempdir().unwrap();
    let (_, mut store) = open(dir.path(), "");
    store.submit(1, &[Event::AddTasks { tasks: vec![task("a", Tier::S), task("b", Tier::S), task("c", Tier::S)] }]).unwrap();
    let before = store.state().clone();
    drop(store);
    // Shrink the pool: replaying the old log under it would admit fewer.
    let (_, store) = open(dir.path(), "[engine]\nstall_secs = 60\n");
    assert!(store.policy_change.is_some());
    assert_eq!(store.state(), &before);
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
