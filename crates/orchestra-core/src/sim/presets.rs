//! Named scenarios shared by tests, golden files and `orchestra sim`.

use super::{Behavior, Rng, Scenario};
use crate::config::*;
use crate::model::{TaskSpec, Tier};

/// One worker pool, one reviewer pool, profiles `w` and `r`.
pub fn config(workers: u32, max_sessions: u32, reviewers: u32, review_tiers: &[Tier]) -> Config {
    let review = |t| review_tiers.contains(&t).then(|| "r".to_string());
    Config {
        engine: EngineConfig::default(),
        pools: vec![
            PoolConfig { name: "work".into(), max_sessions, max_active: workers, capabilities: vec![] },
            PoolConfig { name: "review".into(), max_sessions: reviewers, max_active: reviewers, capabilities: vec![] },
        ],
        profiles: vec![
            ProfileConfig { name: "w".into(), pool: "work".into(), provider: "a".into(), escalate_to: None },
            ProfileConfig { name: "r".into(), pool: "review".into(), provider: "b".into(), escalate_to: None },
        ],
        providers: vec![],
        routing: RoutingConfig { default: "w".into(), rules: vec![] },
        review: ReviewConfig { s: review(Tier::S), m: review(Tier::M), l: review(Tier::L) },
        lanes: vec![],
        brief: BriefConfig::default(),
    }
}

pub fn task(key: impl Into<String>, tier: Tier) -> TaskSpec {
    TaskSpec {
        key: key.into(),
        title: String::new(),
        brief: vec![],
        tier,
        kind: String::new(),
        priority: None,
        budget_lines: 400,
        budget_cents: 0,
        claims: vec![],
        lanes: vec![],
        after: vec![],
        stacked_on: None,
        human_gate: false,
        profile: None,
        branch: None,
        requires: vec![],
    }
}

/// Random forward-edge DAG: task i may depend on any j < i.
pub fn dag(n: usize, edge_permille: u32, rng: &mut Rng) -> Vec<TaskSpec> {
    (0..n)
        .map(|i| {
            let mut t = task(format!("t{i:04}"), Tier::S);
            t.after = (0..i).filter(|_| rng.chance(edge_permille)).map(|j| format!("t{j:04}")).collect();
            t
        })
        .collect()
}

/// Realistic mixed workload with every fault class switched on.
pub fn chaos(seed: u64, n: usize) -> Scenario {
    let mut rng = Rng::new(seed ^ 0x5eed);
    let mut cfg = config(4, 8, 2, &[Tier::M, Tier::L]);
    // Healthy simulated workers send no heartbeats; work takes up to 1.5 h.
    cfg.engine.stall_secs = 7200;
    cfg.engine.budget_cents = 500;
    cfg.lanes.push(LaneConfig { name: "migration".into(), max_enqueued: 1, next: Some(1) });
    cfg.providers.push(ProviderConfig { name: "a".into(), max_active: 3 });
    cfg.profiles.push(ProfileConfig { name: "w2".into(), pool: "work".into(), provider: "c".into(), escalate_to: None });
    cfg.profiles[0].escalate_to = Some("w2".into());
    let modules = ["server", "client", "store", "editor", "docs", "infra"];
    let tasks = (0..n)
        .map(|i| {
            let tier = [Tier::S, Tier::M, Tier::M, Tier::L][rng.below(4) as usize];
            let mut t = task(format!("c{i:04}"), tier);
            t.claims = vec![format!("crates/{}/", modules[rng.below(modules.len() as u64) as usize])];
            if rng.chance(150) {
                t.lanes = vec!["migration".into()];
            }
            if i > 0 && rng.chance(100) {
                t.after = vec![format!("c{:04}", rng.below(i as u64))];
            } else if i > 0 && rng.chance(80) {
                t.stacked_on = Some(format!("c{:04}", i - 1));
                t.claims.clear();
            }
            t.human_gate = rng.chance(50);
            t
        })
        .collect();
    let behavior = Behavior {
        work_jitter_secs: 1800,
        latency_secs: 5,
        p_exit: 80,
        p_stall: 60,
        p_revive: 500,
        p_ask: 100,
        p_dirty: 80,
        p_over_budget: 50,
        p_return: 200,
        p_block: 30,
        p_conflict: 100,
        p_checks: 80,
        p_new_patch: 300,
        p_over_cost: 30,
        p_effect_fail: 20,
        p_rate_limit: 20,
        p_idle_exit: 200,
        p_main_flake: 20,
        p_duplicate: 50,
        p_stale: 100,
        retry_escalations: 2,
        ..Behavior::default()
    };
    Scenario { name: format!("chaos-{n}"), seed, config: cfg, tasks, behavior }
}

/// Scenario by name for the CLI and golden tests.
pub fn named(name: &str, seed: u64, n: usize) -> Option<Scenario> {
    let mut rng = Rng::new(seed);
    Some(match name {
        "chaos" => chaos(seed, n),
        "steady" => Scenario {
            name: format!("steady-{n}"),
            seed,
            config: config(4, 8, 2, &[Tier::M, Tier::L]),
            tasks: (0..n).map(|i| task(format!("s{i:04}"), [Tier::S, Tier::M, Tier::L][i % 3])).collect(),
            behavior: Behavior { work_jitter_secs: 1800, ..Behavior::default() },
        },
        "dag" => Scenario {
            name: format!("dag-{n}"),
            seed,
            config: config(64, 64, 1, &[]),
            tasks: dag(n, 30, &mut rng),
            behavior: Behavior::default(),
        },
        _ => return None,
    })
}
