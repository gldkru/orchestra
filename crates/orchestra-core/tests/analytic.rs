//! Closed-form and optimality checks: in fault-free worlds with fixed
//! durations, the simulated makespan must equal an independently computed
//! value exactly, or meet a proven bound. RFC 0003 §3 derives each formula.

use orchestra_core::sim::presets::{config, task};
use orchestra_core::sim::{Behavior, Metrics, Rng, Scenario, run};
use orchestra_core::{Config, LaneConfig, TaskSpec, Tier};
use std::cmp::Reverse;
use std::collections::BinaryHeap;

fn quiet(mut cfg: Config, w: u64) -> Config {
    cfg.engine.stall_secs = 100 * w.max(1); // no nudges in fault-free runs
    cfg
}

fn behavior(w: u64, r: u64, q: u64) -> Behavior {
    Behavior { work_secs: w, review_secs: r, queue_secs: q, rework_secs: r, ..Behavior::default() }
}

fn sim(name: &str, cfg: Config, tasks: Vec<TaskSpec>, b: Behavior) -> Metrics {
    let sc = Scenario { name: name.into(), seed: 1, config: cfg, tasks, behavior: b };
    run(&sc).unwrap_or_else(|e| panic!("{name}: {e}")).1
}

/// T1. N independent tasks, c workers, no review: waves of c.
/// makespan = ceil(N / c) * w + q.
#[test]
fn t1_independent_tasks_fill_capacity_in_waves() {
    for (n, c, w, q) in [(1, 1, 3600, 600), (10, 3, 3600, 1200), (17, 4, 1000, 7), (64, 8, 50, 0), (5, 9, 10, 10)] {
        let cfg = quiet(config(c, c, 1, &[]), w);
        let tasks = (0..n).map(|i| task(format!("t{i}"), Tier::S)).collect();
        let m = sim("t1", cfg, tasks, behavior(w, 0, q));
        let expect = (n as u64).div_ceil(c as u64) * w + q;
        assert_eq!(m.makespan, expect, "n={n} c={c} w={w} q={q}");
        assert_eq!(m.landed, n);
        assert_eq!(m.peak_active["work"], c.min(n));
        assert_eq!(m.worker_starts, n as u64, "no restarts in a fault-free run");
    }
}

/// T2. Tandem line: c workers (w), r_c reviewers (r), queue latency q.
/// Oracle: FCFS multi-server recurrence on deterministic arrivals.
#[test]
fn t2_review_stage_matches_fcfs_recurrence() {
    for (n, c, rc, w, r, q) in [(12, 4, 1, 3600, 900, 600), (12, 2, 3, 600, 1800, 0), (30, 5, 2, 100, 70, 13), (7, 7, 7, 10, 10, 10)] {
        let mut cfg = quiet(config(c, 1000, rc, &[Tier::M]), w + r);
        cfg.engine.evidence_tiers.clear();
        let tasks = (0..n).map(|i| task(format!("t{i:03}"), Tier::M)).collect();
        let m = sim("t2", cfg, tasks, behavior(w, r, q));
        let mut servers: BinaryHeap<Reverse<u64>> = (0..rc).map(|_| Reverse(0)).collect();
        let mut lands = Vec::new();
        for i in 0..n as u64 {
            let arrival = (i / c as u64 + 1) * w;
            let Reverse(free) = servers.pop().expect("server");
            let start = arrival.max(free);
            servers.push(Reverse(start + r));
            lands.push(start + r + q);
        }
        assert_eq!(m.makespan, *lands.iter().max().unwrap(), "n={n} c={c} rc={rc}");
        assert_eq!(m.lead_mean, lands.iter().sum::<u64>() / n as u64);
        assert_eq!(m.review_starts, n as u64);
    }
}

/// T3. Unlimited capacity on a random DAG: makespan = (w + q) * longest
/// chain, because a dependent starts the instant its last dependency lands.
#[test]
fn t3_unbounded_capacity_follows_the_critical_path() {
    for seed in 1..=20 {
        let mut rng = Rng::new(seed);
        let n = 40;
        let tasks = orchestra_core::sim::presets::dag(n, 80, &mut rng);
        let mut depth = vec![0u64; n];
        for (i, t) in tasks.iter().enumerate() {
            let deps = t.after.iter().map(|k| depth[k[1..].parse::<usize>().unwrap()]);
            depth[i] = 1 + deps.max().unwrap_or(0);
        }
        let (w, q) = (300, 120);
        let m = sim("t3", quiet(config(n as u32, n as u32, 1, &[]), w), tasks, behavior(w, 0, q));
        assert_eq!(m.makespan, (w + q) * depth.iter().max().unwrap(), "seed {seed}");
    }
}

/// Minimal number of unit steps to finish a precedence DAG on `m`
/// machines, by exhaustive search over completed-sets (n <= 12).
fn optimal_steps(preds: &[u32], m: usize) -> u32 {
    let n = preds.len();
    let full = (1u32 << n) - 1;
    let mut dist = vec![u32::MAX; 1 << n];
    dist[0] = 0;
    let mut frontier = vec![0u32];
    while !frontier.is_empty() {
        let mut next = Vec::new();
        for done in frontier {
            if done == full {
                return dist[done as usize];
            }
            let avail: Vec<usize> = (0..n).filter(|&i| done & (1 << i) == 0 && preds[i] & !done == 0).collect();
            let k = avail.len();
            // Every non-empty subset of at most m available tasks.
            for mask in 1u32..(1 << k) {
                if mask.count_ones() as usize > m {
                    continue;
                }
                let mut nd = done;
                for (b, &t) in avail.iter().enumerate() {
                    if mask & (1 << b) != 0 {
                        nd |= 1 << t;
                    }
                }
                if dist[nd as usize] == u32::MAX {
                    dist[nd as usize] = dist[done as usize] + 1;
                    next.push(nd);
                }
            }
        }
        frontier = next;
    }
    unreachable!("acyclic graphs always finish")
}

fn unit_run(preds: &[u32], m: u32, w: u64) -> u64 {
    let tasks = (0..preds.len())
        .map(|i| {
            let mut t = task(format!("u{i:02}"), Tier::S);
            t.after = (0..preds.len()).filter(|j| preds[i] & (1 << j) != 0).map(|j| format!("u{j:02}")).collect();
            t
        })
        .collect();
    sim("unit", quiet(config(m, m, 1, &[]), w), tasks, behavior(w, 0, 0)).makespan
}

/// Hu (1961): highest-level-first list scheduling is optimal for unit
/// tasks whose precedence graph is an in-forest. The engine's priority key
/// is the level, so its makespan must equal the exhaustive optimum.
#[test]
fn hu_highest_level_first_is_optimal_on_in_forests() {
    let w = 100;
    for seed in 1..=150 {
        let mut rng = Rng::new(seed);
        let n = 4 + rng.below(7) as usize;
        let m = 2 + rng.below(2) as usize;
        let mut preds = vec![0u32; n];
        for i in 0..n - 1 {
            if rng.chance(800) {
                let succ = i + 1 + rng.below((n - i - 1) as u64) as usize;
                preds[succ] |= 1 << i; // each task has at most one successor
            }
        }
        let opt = optimal_steps(&preds, m) as u64 * w;
        assert_eq!(unit_run(&preds, m as u32, w), opt, "seed {seed} preds {preds:?} m {m}");
    }
}

/// Graham (1966): any list schedule is within (2 - 1/m) of optimal on
/// arbitrary precedence DAGs. Checked as m * T <= (2m - 1) * OPT.
#[test]
fn graham_bound_holds_on_arbitrary_dags() {
    let w = 100;
    for seed in 1..=150 {
        let mut rng = Rng::new(seed ^ 0xdead);
        let n = 4 + rng.below(8) as usize;
        let m = 2 + rng.below(3);
        let preds: Vec<u32> = (0..n).map(|i| (0..i).filter(|_| rng.chance(250)).fold(0, |acc, j| acc | 1 << j)).collect();
        let opt = optimal_steps(&preds, m as usize) as u64 * w;
        let got = unit_run(&preds, m as u32, w);
        assert!(got >= opt, "seed {seed}: beat the optimum?");
        assert!(m * got <= (2 * m - 1) * opt, "seed {seed}: {got} vs opt {opt}, m {m}");
    }
}

/// T5. M tasks in one ordinal lane, all done at w: one lands per q, and
/// each successor renumbers once (r), so makespan = w + q + (M-1)(r + q),
/// with M-1 renumbers and ordinals assigned consecutively.
#[test]
fn t5_ordinal_lane_serializes_with_one_renumber_each() {
    for (mm, w, r, q) in [(1, 1000, 100, 300), (6, 1000, 100, 300), (9, 50, 7, 11)] {
        let mut cfg = quiet(config(mm, mm, 1, &[]), w);
        cfg.lanes.push(LaneConfig { name: "migration".into(), max_enqueued: 1, next: Some(40) });
        let tasks = (0..mm)
            .map(|i| {
                let mut t = task(format!("m{i}"), Tier::S);
                t.lanes = vec!["migration".into()];
                t
            })
            .collect();
        let m = sim("t5", cfg, tasks, behavior(w, r, q));
        assert_eq!(m.makespan, w + q + (mm as u64 - 1) * (r + q));
        assert_eq!(m.renumbers, mm as u64 - 1);
        assert_eq!(m.lane_ordinals["migration"], (40..40 + mm).collect::<Vec<_>>());
    }
}
