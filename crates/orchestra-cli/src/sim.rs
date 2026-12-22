//! `orchestra sim`: run named scenarios or your own policy against a
//! simulated world, across seed ranges, with or without invariant checks.

use anyhow::{Context, Result, bail};
use orchestra_core::sim::{Behavior, Metrics, Scenario, Stats, calibrate, presets, run_with};
use orchestra_core::TaskSpec;
use orchestra_runtime::FileConfig;
use std::path::{Path, PathBuf};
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
    /// Output of `orchestra --json stats`: its numbers replace those of the
    /// scenario where there are enough samples. `--behavior` wins over it.
    #[arg(long)]
    stats: Option<PathBuf>,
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

fn read(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))
}

/// Lay `--stats`, then `--behavior`, over the behavior of the scenario.
/// Without `--stats` a behavior file stands on its own. With it, a
/// `work_jitter_secs` of the file is what the measured work mean is centred on.
fn apply_behavior(args: &SimArgs, sc: &mut Scenario, explain: bool) -> Result<()> {
    let file = args.behavior.as_deref().map(read).transpose()?;
    let Some(path) = &args.stats else {
        if let Some(file) = file {
            sc.behavior = toml::from_str(&file)?;
        }
        return Ok(());
    };
    let stats: Stats = serde_json::from_str(&read(path)?).with_context(|| format!("{} is not the output of `orchestra --json stats`", path.display()))?;
    let keys: toml::Table = match &file {
        Some(file) => toml::from_str(file)?,
        None => Default::default(),
    };
    let jitter: Option<u64> = keys.get("work_jitter_secs").map(|v| v.clone().try_into()).transpose()?;
    let mut base = sc.behavior.clone();
    if let Some(jitter) = jitter {
        base.work_jitter_secs = jitter;
    }
    let calibration = calibrate(&stats, &sc.config, &base);
    if explain {
        for f in &calibration.findings {
            let verdict = if f.taken { "taken" } else { "kept" };
            eprintln!("stats: {verdict:<5} {}: {}", f.keys.join(", "), f.note);
            for key in f.keys.iter().filter(|k| f.taken && keys.contains_key(**k)) {
                eprintln!("stats: {key} comes from --behavior instead");
            }
        }
        // `rework_secs` is the measured mean when the work group was taken.
        let mean = calibration.behavior.rework_secs;
        let work_taken = calibration.findings.iter().any(|f| f.taken && f.keys.contains(&"work_secs"));
        if let Some(jitter) = jitter.filter(|j| work_taken && !keys.contains_key("work_secs") && *j > 2 * mean) {
            eprintln!("stats: work_jitter_secs = {jitter} from --behavior is more than twice the measured mean of {mean} s: the mean is not kept");
        }
    }
    let mut merged = toml::Table::try_from(&calibration.behavior)?;
    merged.extend(keys);
    sc.behavior = merged.try_into()?;
    Ok(())
}

fn scenario(args: &SimArgs, seed: u64, explain: bool) -> Result<Scenario> {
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
    apply_behavior(args, &mut sc, explain)?;
    Ok(sc)
}

pub fn run(args: &SimArgs, json: bool) -> Result<()> {
    let range = seeds(&args.seeds)?;
    let mut failures = Vec::new();
    let (mut events, mut secs) = (0u64, 0f64);
    let mut all: Vec<Metrics> = Vec::new();
    for seed in range.clone() {
        let sc = scenario(args, seed, seed == range.start)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_given_jitter_does_not_move_the_measured_work_mean() {
        let dir = tempfile::tempdir().unwrap();
        let (stats, behavior) = (dir.path().join("stats.json"), dir.path().join("behavior.toml"));
        // 40 work stays of 1000 s each.
        std::fs::write(&stats, r#"{"phases":{"Running":40000},"profiles":{"w":{"sessions":40,"lost":0,"returned":0,"rejected":0,"landed":40,"cents":0}}}"#).unwrap();
        std::fs::write(&behavior, "work_jitter_secs = 600").unwrap();
        let args = SimArgs { scenario: "chaos".into(), policy: None, tasks: None, behavior: Some(behavior), stats: Some(stats), n: 1, seeds: "1".into(), bench: false };
        let b = scenario(&args, 1, false).unwrap().behavior;
        assert_eq!((b.work_jitter_secs, b.work_secs + b.work_jitter_secs / 2), (600, 1000));
    }
}
