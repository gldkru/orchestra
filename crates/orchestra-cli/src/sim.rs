//! `orchestra sim`: run named scenarios or your own policy against a
//! simulated world, across seed ranges, with or without invariant checks.

use anyhow::{Context, Result, bail};
use orchestra_core::sim::{Behavior, Metrics, Scenario, presets, run_with};
use orchestra_core::TaskSpec;
use orchestra_runtime::FileConfig;
use std::path::PathBuf;
use std::time::Instant;

#[derive(clap::Args)]
pub struct SimArgs {
    /// Named scenario: chaos | steady | dag.
    #[arg(long, default_value = "chaos", conflicts_with = "policy")]
    scenario: String,
    /// Simulate your own `orchestra.toml` policy instead.
    #[arg(long, requires = "tasks")]
    policy: Option<PathBuf>,
    /// Tasks file (`[[tasks]]`) for `--policy`.
    #[arg(long)]
    tasks: Option<PathBuf>,
    /// Fake-world behavior TOML (probabilities in permille, durations).
    #[arg(long)]
    behavior: Option<PathBuf>,
    /// Task count for named scenarios.
    #[arg(long, short, default_value_t = 100)]
    n: usize,
    /// Seed range `A..B` (exclusive) or a single seed.
    #[arg(long, default_value = "1")]
    seeds: String,
    /// Skip per-step invariant checks (raw engine speed).
    #[arg(long)]
    bench: bool,
}

fn seeds(spec: &str) -> Result<std::ops::Range<u64>> {
    Ok(match spec.split_once("..") {
        Some((a, b)) => a.parse()?..b.parse()?,
        None => {
            let s: u64 = spec.parse()?;
            s..s + 1
        }
    })
}

fn scenario(args: &SimArgs, seed: u64) -> Result<Scenario> {
    let mut sc = match &args.policy {
        None => presets::named(&args.scenario, seed, args.n).with_context(|| format!("unknown scenario {}", args.scenario))?,
        Some(policy) => {
            #[derive(serde::Deserialize)]
            struct File {
                tasks: Vec<TaskSpec>,
            }
            let fc = FileConfig::load(policy)?;
            let path = args.tasks.as_ref().expect("clap requires --tasks");
            let tasks = toml::from_str::<File>(&std::fs::read_to_string(path)?)?.tasks;
            Scenario { name: "policy".into(), seed, config: fc.engine, tasks, behavior: Behavior::default() }
        }
    };
    if let Some(b) = &args.behavior {
        sc.behavior = toml::from_str(&std::fs::read_to_string(b)?)?;
    }
    Ok(sc)
}

pub fn run(args: &SimArgs, json: bool) -> Result<()> {
    let range = seeds(&args.seeds)?;
    let mut failures = Vec::new();
    let (mut events, mut secs) = (0u64, 0f64);
    let mut all: Vec<Metrics> = Vec::new();
    for seed in range.clone() {
        let sc = scenario(args, seed)?;
        let started = Instant::now();
        match run_with(&sc, !args.bench) {
            Ok((_, m)) => {
                secs += started.elapsed().as_secs_f64();
                events += m.events;
                if json {
                    println!("{}", serde_json::json!({ "seed": seed, "metrics": m }));
                }
                all.push(m);
            }
            Err(e) => failures.push(format!("seed {seed}: {e}")),
        }
    }
    if !json {
        summarize(&all);
        let rate = if secs > 0.0 { events as f64 / secs } else { 0.0 };
        println!("engine: {events} events in {secs:.3}s = {rate:.0} events/s{}", if args.bench { " (no invariant checks)" } else { " (invariants checked every step)" });
    }
    for f in &failures {
        eprintln!("FAIL {f}");
    }
    if !failures.is_empty() {
        bail!("{} of {} seeds failed", failures.len(), range.end - range.start);
    }
    Ok(())
}

fn summarize(all: &[Metrics]) {
    if all.is_empty() {
        return;
    }
    let n = all.len() as f64;
    let mean = |f: fn(&Metrics) -> f64| all.iter().map(f).sum::<f64>() / n;
    println!("runs {}  tasks/run {:.0}", all.len(), mean(|m| m.tasks as f64));
    println!(
        "landed {:.1}  cancelled {:.1}  makespan {:.1}h  lead mean {:.1}h p95 {:.1}h",
        mean(|m| m.landed as f64),
        mean(|m| m.cancelled as f64),
        mean(|m| m.makespan as f64) / 3600.0,
        mean(|m| m.lead_mean as f64) / 3600.0,
        mean(|m| m.lead_p95 as f64) / 3600.0
    );
    println!(
        "per run: starts {:.1} restarts {:.1} nudges {:.1} returns {:.1} rejections {:.1} renumbers {:.1}",
        mean(|m| m.worker_starts as f64),
        mean(|m| m.restarts as f64),
        mean(|m| m.nudges as f64),
        mean(|m| m.returns as f64),
        mean(|m| m.rejections as f64),
        mean(|m| m.renumbers as f64)
    );
    let util = mean(|m| m.active_secs as f64 / (m.active_secs + m.idle_secs).max(1) as f64);
    println!("session time active {:.0}%  (rest idle: waiting on answers, reviews, queue)", util * 100.0);
}
