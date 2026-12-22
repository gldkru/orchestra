//! Fault-injected runs: safety invariants after every step, liveness at the
//! horizon, determinism, and fault statistics against their exact laws.

use orchestra_core::sim::presets::{chaos, config, task};
use orchestra_core::sim::{Behavior, Scenario, run, run_checked};
use orchestra_core::Tier;

/// Every reachable state satisfies I1-I10 and every task terminates, under
/// all fault classes at once (exits, stalls, questions, dirty reports,
/// budget overruns, review returns/blocks, conflicts, failed checks, effect
/// failures, rate limits, duplicate and stale deliveries).
#[test]
fn chaos_runs_are_safe_and_live() {
    for seed in 1..=40 {
        let sc = chaos(seed, 60);
        let (_, m) = run(&sc).unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        assert_eq!(m.landed + m.cancelled, m.tasks, "seed {seed}");
        assert!(m.landed > 0, "seed {seed}: nothing landed");
    }
}

/// The indexes are maintained from the tasks each step touched; a missed
/// change would make them drift from what the state says.
#[test]
fn chaos_index_matches_a_rebuild_after_every_step() {
    for seed in 1..=10 {
        run_checked(&chaos(seed, 60), |s, _| {
            let mut fresh = s.clone();
            fresh.rebuild();
            if fresh.idx == s.idx { Ok(()) } else { Err(format!("index drifted: {:?}\nrebuilt: {:?}", s.idx, fresh.idx)) }
        })
        .unwrap_or_else(|e| panic!("seed {seed}: {e}"));
    }
}

#[test]
fn same_seed_same_trace() {
    let a = run(&chaos(7, 80)).unwrap().1;
    let b = run(&chaos(7, 80)).unwrap().1;
    assert_eq!(a, b);
    let c = run(&chaos(8, 80)).unwrap().1;
    assert_ne!(a.trace, c.trace);
}

/// Session loss with probability p per session and k sessions allowed:
/// sessions per task S = min(Geometric(1 - p), k), escalation iff S = k
/// sessions were all lost, so P(escalate) = p^k and
/// E[S] = sum_{j<k} p^j. Sums over N tasks must fall within 4 sigma.
#[test]
fn restart_budget_matches_the_truncated_geometric_law() {
    let (n, p, k) = (2000u32, 0.3f64, 3u32);
    let mut cfg = config(n, n, 1, &[]);
    cfg.engine.max_attempts = k;
    cfg.engine.stall_secs = 1 << 30;
    let tasks = (0..n).map(|i| task(format!("g{i:04}"), Tier::S)).collect();
    let behavior = Behavior { p_exit: 300, retry_escalations: 0, work_secs: 100, queue_secs: 10, ..Behavior::default() };
    let sc = Scenario { name: "geometric".into(), seed: 42, config: cfg, tasks, behavior };
    let m = run(&sc).unwrap().1;

    let nf = n as f64;
    let pe = p.powi(k as i32);
    let esc = m.cancelled as f64;
    assert!((esc - nf * pe).abs() <= 4.0 * (nf * pe * (1.0 - pe)).sqrt(), "escalations {esc} vs {}", nf * pe);

    // P(S = j) = p^(j-1) (1 - p) for j < k, P(S = k) = p^(k-1).
    let pmf: Vec<f64> = (1..=k).map(|j| if j < k { p.powi(j as i32 - 1) * (1.0 - p) } else { p.powi(k as i32 - 1) }).collect();
    let mean: f64 = pmf.iter().enumerate().map(|(i, q)| (i + 1) as f64 * q).sum();
    let var: f64 = pmf.iter().enumerate().map(|(i, q)| ((i + 1) as f64 - mean).powi(2) * q).sum();
    let starts = m.worker_starts as f64;
    assert!((starts - nf * mean).abs() <= 4.0 * (nf * var).sqrt(), "starts {starts} vs {}", nf * mean);
    assert_eq!(m.landed + m.cancelled, n);
}

/// Parking: idle sessions (waiting on answers) must not starve admission.
/// With parking the pool keeps working while answers are slow.
#[test]
fn parking_idle_sessions_restores_throughput() {
    let make = |park_after: u64| {
        let mut cfg = config(2, 2, 1, &[]);
        cfg.engine.park_idle_after_secs = park_after;
        cfg.engine.stall_secs = 1 << 30;
        let tasks = (0..8).map(|i| task(format!("p{i}"), Tier::S)).collect();
        let behavior = Behavior { p_ask: 1000, coordinator_secs: 20_000, work_secs: 1000, rework_secs: 500, queue_secs: 0, ..Behavior::default() };
        run(&Scenario { name: "park".into(), seed: 3, config: cfg, tasks, behavior }).unwrap().1
    };
    let (without, with) = (make(1 << 40), make(0));
    assert_eq!(without.landed, 8);
    assert_eq!(with.landed, 8);
    // Without parking: 4 sequential waves of (ask 500 + answer 20000 + 500).
    assert_eq!(without.makespan, 4 * (500 + 20_000 + 500));
    assert!(with.makespan < without.makespan, "{} !< {}", with.makespan, without.makespan);
    assert!(with.peak_sessions["work"] <= 2);
}
