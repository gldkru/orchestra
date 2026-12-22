//! The format number and what it stands for (RFC 0004 §6.1).
//!
//! `tests/format.txt` shows everything a database holds: each field and
//! variant once, and the tables. The samples below name every field and match
//! every variant, so a new one does not compile until it is added here.

use orchestra_core::*;
use orchestra_runtime::store::FORMAT;
use orchestra_runtime::{NewerFormat, Store, VERSION};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// One value of every variant; a missing one is a compile error.
macro_rules! every {
    ($t:ident { $($v:ident { $($f:ident: $e:expr),* }),* $(,)? }) => {{
        #[allow(dead_code)]
        fn complete(x: &$t) {
            match x { $($t::$v { .. } => {})* }
        }
        vec![$($t::$v { $($f: $e),* }),*]
    }};
}

fn s() -> String {
    "text".into()
}

fn list() -> Vec<String> {
    vec![s()]
}

fn roles() -> Vec<Role> {
    every!(Role { Worker {}, Reviewer {} })
}

fn tiers() -> Vec<Tier> {
    every!(Tier { S {}, M {}, L {} })
}

fn phases() -> Vec<Phase> {
    every!(Phase {
        Queued {}, Provisioning {}, Starting {}, Running {}, WaitingAnswer {}, ReviewQueued {}, InReview {},
        Approved {}, AwaitingHuman {}, Enqueued {}, Landed {}, Escalated {}, Cancelled {},
    })
}

fn kinds() -> Vec<DecisionKind> {
    every!(DecisionKind {
        Question {}, Escalation {}, BudgetExceeded {}, CostExceeded {}, LandedOther {}, HumanGate {}, MainFlake {}, Leak {}, QueueSilent {},
    })
}

fn messages() -> Vec<Message> {
    every!(Message {
        Nudge {},
        Answer { text: s() },
        Return { findings: s() },
        FixReport { problem: s() },
        Rebase { onto: s(), reason: s() },
        Renumber { lane: s(), to: 1 },
        Rejected { reason: s() },
        Resume { reason: s() },
        Revised { changes: s(), also: Some(Box::new(Message::Nudge)) },
    })
}

fn effects() -> Vec<Effect> {
    let (role, message) = (Role::Worker, Message::Nudge);
    every!(Effect {
        CreateWorkspace { task: s(), role: role, branch: s(), base: s() },
        RemoveWorkspace { task: s(), workspace: s() },
        StartSession {
            session: 1, task: s(), role: role, profile: s(), pool: s(), workspace: s(), branch: s(), brief: list(), message: Some(message.clone())
        },
        SendMessage { session: 1, handle: s(), task: s(), message: message.clone() },
        StopSession { session: 1, handle: s(), task: s(), checkpoint: true },
        Enqueue { task: s(), branch: s(), head: s(), priority: s() },
        Dequeue { task: s(), branch: s() },
        Notify { decision: 1, task: Some(s()), kind: DecisionKind::Leak, text: s() },
    })
}

fn state() -> State {
    let pending = every!(Pending {
        Workspace { task: 1, role: Role::Worker },
        Session { task: 1, session: 1 },
        Enqueue { task: 1 },
        Message { task: 1, session: 1 },
        Stop { session: 1 },
        Remove { task: 1 },
        Fire {},
    });
    let spec = TaskSpec {
        key: s(),
        title: s(),
        brief: list(),
        tier: Tier::S,
        kind: s(),
        priority: Some(s()),
        budget_lines: 1,
        budget_cents: 1,
        claims: list(),
        lanes: list(),
        after: list(),
        stacked_on: Some(s()),
        human_gate: true,
        profile: Some(s()),
        branch: Some(s()),
        requires: list(),
    };
    let task = Task {
        spec,
        after: vec![1],
        stacked_on: Some(1),
        branch: s(),
        rank: 1,
        level: 1,
        phase: Phase::Queued,
        created: 1,
        since: 1,
        attempt: 1,
        returns: 1,
        rejections: 1,
        review_attempt: 1,
        report_fixes: 1,
        profile: s(),
        worker: Some(1),
        reviewer: Some(1),
        workspace: Some(s()),
        review_workspace: Some(s()),
        pending: Some(1),
        head: Some(s()),
        base: Some(s()),
        enqueued_head: Some(s()),
        ordinals: BTreeMap::from([(s(), 1)]),
        resume: Some(Message::Nudge),
        revision: Some(s()),
        review_passed: true,
        human_approved: true,
        outside_claims: list(),
        budget_accepted: true,
        spent: BTreeMap::from([(s(), 1)]),
        cost_granted: 1,
        time_in: BTreeMap::from([(Phase::Queued, 1)]),
        handover: Some(1),
        handover_secs: 1,
        escalated_from: Some(Phase::Queued),
        landed_at: Some(1),
    };
    let session = |id, state| Session {
        id,
        task: 1,
        role: Role::Worker,
        profile: s(),
        pool: s(),
        provider: s(),
        ext: Some(s()),
        state,
        since: 1,
        nudged: true,
    };
    State {
        now: 1,
        tasks: vec![task],
        sessions: every!(SessionState { Starting {}, Busy {}, Idle {} }).into_iter().zip(1..).map(|(x, id)| (id, session(id, x))).collect(),
        decisions: vec![Decision { id: 1, task: Some(1), kind: DecisionKind::Leak, text: s(), created: 1, open: true }],
        pending: (1..).zip(pending).collect(),
        lane_next: BTreeMap::from([(s(), 1)]),
        lane_holder: BTreeMap::from([(s(), 1)]),
        cooldown: BTreeMap::from([(s(), 1)]),
        pressure: BTreeSet::from([s()]),
        holds: BTreeMap::from([(s(), Hold { name: s(), pool: Some(s()), enqueue: true, reason: s(), since: 1 })]),
        tally: BTreeMap::from([(s(), Tally { sessions: 1, lost: 1, returned: 1, rejected: 1, landed: 1, cents: 1 })]),
        next_effect: 1,
        next_session: 1,
        // Not serialized.
        idx: Default::default(),
        out: Vec::new(),
    }
}

fn config() -> Config {
    Config {
        engine: EngineConfig {
            priorities: list(),
            base_ref: s(),
            branch_prefix: s(),
            stall_secs: 1,
            max_attempts: 1,
            max_returns: 1,
            max_rejections: 1,
            max_review_attempts: 1,
            max_report_fixes: 1,
            budget_overrun_pct: 1,
            budget_cents: 1,
            park_idle_after_secs: 1,
            queue_silent_secs: 1,
            stop_worker_on_enqueue: true,
            evidence_tiers: vec![Tier::S],
        },
        pools: vec![PoolConfig { name: s(), max_sessions: 1, max_active: 1, capabilities: list() }],
        profiles: vec![ProfileConfig { name: s(), pool: s(), provider: s(), escalate_to: Some(s()) }],
        providers: vec![ProviderConfig { name: s(), max_active: 1 }],
        routing: RoutingConfig { default: s(), rules: vec![RouteRule { tier: Some(Tier::S), kind: Some(s()), profile: s() }] },
        review: ReviewConfig { s: Some(s()), m: Some(s()), l: Some(s()) },
        lanes: vec![LaneConfig { name: s(), max_enqueued: 1, next: Some(1) }],
        brief: BriefConfig { include: list(), pool_include: vec![PoolInclude { pool: s(), files: list() }], review_include: list() },
    }
}

fn tables(db: &Path) -> Vec<String> {
    let db = rusqlite::Connection::open(db).unwrap();
    let mut q = db.prepare("SELECT sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name").unwrap();
    q.query_map([], |r| r.get::<_, String>(0)).unwrap().map(|sql| sql.unwrap().split_whitespace().collect::<Vec<_>>().join(" ")).collect()
}

/// After raising `FORMAT`: `ORCHESTRA_BLESS=1 cargo test -p orchestra-runtime --test format`.
#[test]
fn a_new_shape_needs_a_new_format_number() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("o.db");
    drop(Store::open(&db, config(), 0).unwrap());
    let outgoing: Vec<Outgoing> = effects().into_iter().map(|effect| Outgoing { id: 1, effect }).collect();
    let shape = json!({
        "state": state(),
        "policy_json": config(),
        "outbox": outgoing,
        "variants": { "phase": phases(), "role": roles(), "tier": tiers(), "decision": kinds(), "message": messages() },
        "tables": tables(&db),
    });
    let now = format!("format {FORMAT}\n{}\n", serde_json::to_string_pretty(&shape).unwrap());

    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/format.txt");
    let recorded = std::fs::read_to_string(&file).unwrap_or_default();
    if now == recorded {
        return;
    }
    let (number, old_shape) = recorded.split_once('\n').unwrap_or_default();
    let number: u32 = number.strip_prefix("format ").map_or(0, |n| n.parse().unwrap());
    assert!(
        FORMAT > number || (FORMAT == number && now.ends_with(old_shape)),
        "what the database holds has changed since format {number}: an older orchestra would lose data. \
         Raise `FORMAT` in store.rs above {number}, then bless with ORCHESTRA_BLESS=1"
    );
    assert!(std::env::var_os("ORCHESTRA_BLESS").is_some(), "FORMAT is {FORMAT}, tests/format.txt has {number}: bless it with ORCHESTRA_BLESS=1");
    std::fs::write(file, now).unwrap();
}

fn policy() -> Config {
    let mut c = config();
    c.engine.evidence_tiers.clear();
    c.lanes.clear();
    c
}

fn meta(db: &rusqlite::Connection, key: &str) -> Option<String> {
    db.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0)).ok()
}

#[test]
fn the_first_write_records_the_number_and_a_read_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("o.db");
    drop(Store::open(&path, policy(), 0).unwrap());
    // As a version before the number left it.
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute("DELETE FROM meta", []).unwrap();
    let mut store = Store::open(&path, policy(), 0).unwrap();
    store.policy().unwrap();
    store.lease(1, 1, 1).unwrap();
    Store::accept(&path, policy()).unwrap();
    assert_eq!(meta(&db, "format"), None);
    store.submit(1, &[Event::Tick]).unwrap();
    assert_eq!(meta(&db, "format"), Some(FORMAT.to_string()));
    assert_eq!(meta(&db, "format_version").as_deref(), Some(VERSION));
}

/// The number is raised while the store is open: `run` next to a new CLI.
#[test]
fn an_open_store_never_writes_to_a_newer_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("o.db");
    let mut store = Store::open(&path, policy(), 0).unwrap();
    let task = sim::presets::task("a", Tier::S);
    store.submit(1, &[Event::AddTasks { tasks: vec![task] }]).unwrap();
    let id = store.outbox(false).unwrap()[0].id as u64;
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute("UPDATE meta SET value = '999' WHERE key = 'format'", []).unwrap();
    db.execute("UPDATE meta SET value = '9.9.9' WHERE key = 'format_version'", []).unwrap();
    let version = || db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0)).unwrap();
    let before = version();

    let refused = |what: &str, r: anyhow::Result<()>| {
        let e = r.expect_err(what);
        assert!(e.is::<NewerFormat>() && e.to_string().contains("9.9.9"), "{what}: {e:#}");
    };
    refused("submit", store.submit(2, &[Event::Tick]).map(drop));
    refused("lease", store.lease(2, 1, 1).map(drop));
    refused("settle", store.settle(2, id, "done", None, None).map(drop));
    refused("mark", store.mark(id, "manual"));
    refused("retry_later", store.retry_later(id, 1, 2, ""));
    refused("set_meta", store.set_meta("told", "1 1"));
    refused("switch_policy", store.switch_policy(policy()));
    refused("start_run", store.start_run(None).map(drop));
    refused("open", Store::open(&path, policy(), 0).map(drop));
    refused("accept", Store::accept(&path, policy()));
    assert_eq!(version(), before, "nobody committed anything");
}
