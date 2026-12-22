//! `orchestra`: every command is either an engine event (submitted to the
//! store), a read-only view, the daemon, or the simulator.

mod sim;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use orchestra_core::*;
use orchestra_runtime::driver::{self, Outcome};
use orchestra_runtime::{FileConfig, Store, executor, now};
use std::collections::BTreeMap;
use std::io::BufRead;
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(name = "orchestra", version, about = "Supervise parallel coding agents: deterministic engine, pluggable adapters")]
struct Cli {
    /// Engine policy, runtime and adapter configuration.
    #[arg(long, short, global = true, env = "ORCHESTRA_CONFIG", default_value = "orchestra.toml")]
    config: PathBuf,
    /// Print machine-readable JSON.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Add tasks from a TOML file with `[[tasks]]` entries.
    Add { file: PathBuf },
    /// Take over in-flight tasks from a TOML file with `[[adopt]]` entries
    /// (`phase`, `task = {...}`, workspace, worker, reviewer, head...).
    Adopt { file: PathBuf },
    /// Tasks, sessions, open decisions.
    Status,
    /// Markdown board (to stdout, or `--out`).
    Board {
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Answer a worker's question.
    Answer { task: String, text: Vec<String> },
    /// Pass a task's human gate.
    Approve { task: String },
    /// Resolve a decision: retry [--profile P] | accept | return --findings F [--profile P] | cancel | dismiss.
    Resolve {
        decision: DecisionId,
        action: String,
        #[arg(long)]
        profile: Option<String>,
        #[arg(long)]
        findings: Option<String>,
    },
    Cancel { task: String },
    /// Stop admission in a pool (or all) and optionally merge-queue admission.
    Hold {
        name: String,
        #[arg(long)]
        pool: Option<String>,
        #[arg(long)]
        enqueue: bool,
        #[arg(long)]
        reason: String,
    },
    Release { name: String },
    /// Agent-side signals; the session id comes from `ORCHESTRA_SESSION`.
    Report {
        #[command(subcommand)]
        what: Report,
        #[arg(long, env = "ORCHESTRA_SESSION", global = true)]
        session: Option<SessionId>,
    },
    /// Merge-queue signals, addressed by branch.
    Queue {
        #[command(subcommand)]
        what: QueueSignal,
    },
    /// Host pressure for a pool: `high` stops admission, `ok` resumes.
    Pressure { pool: String, level: String },
    /// Provider rate limit for `secs` from now.
    RateLimited { provider: String, secs: u64 },
    /// Raw events, one JSON object per line on stdin: the universal ingress.
    Event,
    /// Outbox entries (pending, in flight, manual; `--all` for history).
    Effects {
        #[arg(long)]
        all: bool,
    },
    /// Report the result of a manually performed effect.
    Ack {
        effect: EffectId,
        #[arg(long)]
        handle: Option<String>,
        #[arg(long)]
        fail: Option<String>,
    },
    /// Advance the clock: watchdogs, parking, cooldowns.
    Tick,
    /// Daemon: ticks, outbox execution and `[[polls]]`; follows edits of the
    /// config. `--once` runs one round.
    Run {
        #[arg(long)]
        once: bool,
    },
    /// Deterministic simulation (see `orchestra sim --help`).
    Sim(sim::SimArgs),
}

#[derive(Subcommand)]
enum Report {
    Done {
        #[arg(long)]
        branch: String,
        #[arg(long)]
        head: String,
        #[arg(long)]
        base: Option<String>,
        #[arg(long, default_value_t = 0)]
        diff_lines: u32,
        #[arg(long)]
        evidence: Vec<String>,
        /// `lane=N`, repeatable.
        #[arg(long)]
        ordinal: Vec<String>,
        #[arg(long)]
        dirty: bool,
        #[arg(long, default_value = "")]
        summary: String,
    },
    Ask { text: Vec<String> },
    Heartbeat,
    Exited {
        #[arg(long, default_value = "exited")]
        reason: String,
    },
    /// Reviewer verdict: pass | return <findings> | block <reason>.
    Verdict {
        verdict: String,
        text: Vec<String>,
        #[arg(long)]
        head: Option<String>,
    },
}

#[derive(Subcommand)]
enum QueueSignal {
    Landed {
        #[arg(long)]
        branch: String,
        #[arg(long)]
        head: String,
        #[arg(long)]
        main: Option<String>,
    },
    Rejected {
        #[arg(long)]
        branch: String,
        #[arg(long)]
        head: String,
        #[arg(long)]
        conflict: Vec<String>,
        #[arg(long)]
        checks: Option<String>,
        #[arg(long)]
        other: Option<String>,
    },
    Flake { test: String },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Cmd::Sim(args) = &cli.cmd {
        return sim::run(args, cli.json);
    }
    let fc = FileConfig::load(&cli.config)?;
    let mut store = open_store(&fc)?;
    let event = match cli.cmd {
        Cmd::Sim(_) => unreachable!("handled above"),
        Cmd::Status => return print_status(&store, cli.json),
        Cmd::Board { out } => {
            let md = view::markdown(store.state());
            match out {
                Some(p) => std::fs::write(p, md)?,
                None => print!("{md}"),
            }
            return Ok(());
        }
        Cmd::Effects { all } => {
            for row in store.outbox(all)? {
                if cli.json {
                    println!("{}", serde_json::to_string(&row)?);
                } else {
                    println!("{:>6} {:<17} {:<8} a{} {} {}", row.id, row.op, row.status, row.attempts, row.error.unwrap_or_default(), row.json);
                }
            }
            return Ok(());
        }
        Cmd::Ack { effect, handle, fail } => {
            let (status, ev) = match &fail {
                Some(e) => ("failed", Event::EffectFailed { effect, error: e.clone() }),
                None => ("done", Event::EffectOk { effect, handle }),
            };
            let r = store.settle(now(), effect, status, fail.as_deref(), Some(ev))?;
            return finish(&fc, &store, r.map(|s| vec![(s.results, s.effects)]).unwrap_or_default(), cli.json);
        }
        Cmd::Run { once } => return run_daemon(&cli.config, fc, store, once, cli.json),
        Cmd::Event => {
            let events: Vec<Event> = std::io::stdin()
                .lock()
                .lines()
                .filter(|l| l.as_ref().map_or(true, |l| !l.trim().is_empty()))
                .map(|l| Ok(serde_json::from_str(&l?)?))
                .collect::<Result<_>>()?;
            let s = store.submit(now(), &events)?;
            return finish(&fc, &store, vec![(s.results, s.effects)], cli.json);
        }
        Cmd::Add { file } => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct File {
                tasks: Vec<TaskSpec>,
            }
            let text = std::fs::read_to_string(&file).with_context(|| format!("read {}", file.display()))?;
            Event::AddTasks { tasks: toml::from_str::<File>(&text)?.tasks }
        }
        Cmd::Adopt { file } => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct File {
                adopt: Vec<Adoption>,
            }
            let text = std::fs::read_to_string(&file).with_context(|| format!("read {}", file.display()))?;
            Event::Adopt { tasks: toml::from_str::<File>(&text)?.adopt }
        }
        Cmd::Answer { task, text } => Event::Answer { task, text: text.join(" ") },
        Cmd::Approve { task } => Event::Approve { task },
        Cmd::Resolve { decision, action, profile, findings } => Event::Resolve {
            decision,
            resolution: match action.as_str() {
                "retry" => Resolution::Retry { profile },
                "accept" => Resolution::Accept,
                "return" => Resolution::Return { findings: findings.context("return needs --findings")?, profile },
                "cancel" => Resolution::Cancel,
                "dismiss" => Resolution::Dismiss,
                other => bail!("unknown action {other}: retry | accept | return | cancel | dismiss"),
            },
        },
        Cmd::Cancel { task } => Event::Cancel { task },
        Cmd::Hold { name, pool, enqueue, reason } => Event::Hold { name, pool, enqueue, reason },
        Cmd::Release { name } => Event::Release { name },
        Cmd::Report { what, session } => report_event(what, session.context("--session or ORCHESTRA_SESSION is required")?)?,
        Cmd::Queue { what } => match what {
            QueueSignal::Landed { branch, head, main } => Event::Landed { branch, head, main },
            QueueSignal::Rejected { branch, head, conflict, checks, other } => {
                let reason = match (conflict.is_empty(), checks, other) {
                    (false, None, None) => Rejection::Conflict { files: conflict },
                    (true, Some(log), None) => Rejection::Checks { log },
                    (true, None, Some(reason)) => Rejection::Other { reason },
                    _ => bail!("give exactly one of --conflict, --checks, --other"),
                };
                Event::Rejected { branch, head, reason }
            }
            QueueSignal::Flake { test } => Event::MainFlake { test },
        },
        Cmd::Pressure { pool, level } => Event::Pressure { high: parse_level(&level)?, pool },
        Cmd::RateLimited { provider, secs } => Event::RateLimited { provider, until: now() + secs },
        Cmd::Tick => Event::Tick,
    };
    let s = store.submit(now(), &[event])?;
    let refused = s.results.iter().find_map(|r| r.as_ref().err().cloned());
    finish(&fc, &store, vec![(s.results, s.effects)], cli.json)?;
    match refused {
        Some(e) => bail!(e),
        None => Ok(()),
    }
}

fn parse_level(level: &str) -> Result<bool> {
    match level {
        "high" => Ok(true),
        "ok" => Ok(false),
        other => bail!("level {other}: high | ok"),
    }
}

fn report_event(what: Report, session: SessionId) -> Result<Event> {
    Ok(match what {
        Report::Done { branch, head, base, diff_lines, evidence, ordinal, dirty, summary } => {
            let mut ordinals = BTreeMap::new();
            for o in ordinal {
                let (lane, n) = o.split_once('=').context("--ordinal lane=N")?;
                ordinals.insert(lane.to_string(), n.parse().context("--ordinal lane=N")?);
            }
            Event::Done { session, report: orchestra_core::Report { branch, head, base, diff_lines, evidence, ordinals, dirty, summary } }
        }
        Report::Ask { text } => Event::Ask { session, question: text.join(" ") },
        Report::Heartbeat => Event::Heartbeat { session },
        Report::Exited { reason } => Event::Exited { session, reason },
        Report::Verdict { verdict, text, head } => Event::Verdict {
            session,
            head,
            verdict: match verdict.as_str() {
                "pass" => Verdict::Pass,
                "return" => Verdict::Return { findings: text.join(" ") },
                "block" => Verdict::Block { reason: text.join(" ") },
                other => bail!("verdict {other}: pass | return | block"),
            },
        },
    })
}

type Batch = (Vec<Result<Vec<String>, String>>, Vec<Outgoing>);

/// Print what happened and refresh the board file.
fn finish(fc: &FileConfig, store: &Store, batches: Vec<Batch>, json: bool) -> Result<()> {
    for (results, effects) in batches {
        for r in &results {
            match r {
                Ok(notes) => notes.iter().for_each(|n| eprintln!("note: {n}")),
                Err(e) => eprintln!("refused: {e}"),
            }
        }
        for o in &effects {
            if json {
                println!("{}", serde_json::to_string(o)?);
            } else {
                println!("effect {} {}", o.id, serde_json::to_string(&o.effect)?);
            }
        }
    }
    write_board(fc, store)
}

fn write_board(fc: &FileConfig, store: &Store) -> Result<()> {
    if let Some(p) = &fc.runtime.board {
        let path = fc.resolve(p);
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, view::markdown(store.state()))?;
        std::fs::rename(tmp, path)?;
    }
    Ok(())
}

fn print_status(store: &Store, json: bool) -> Result<()> {
    let s = store.state();
    if json {
        println!("{}", serde_json::to_string_pretty(&view::status(s))?);
        return Ok(());
    }
    print!("{}", view::markdown(s));
    Ok(())
}

fn open_store(fc: &FileConfig) -> Result<Store> {
    let store = Store::open(&fc.resolve(&fc.runtime.db), fc.engine.clone(), fc.runtime.snapshot_every)?;
    if let Some((old, new)) = &store.policy_change {
        eprintln!("policy changed: {old} -> {new}; in-flight tasks follow the new policy");
    }
    Ok(store)
}

fn run_daemon(config: &Path, mut fc: FileConfig, mut store: Store, once: bool, json: bool) -> Result<()> {
    let config = std::path::absolute(config)?;
    let mut next_tick = 0;
    let mut next_poll = vec![0; fc.polls.len()];
    let mut edited = None;
    loop {
        if let Some(new) = reload(&config, &fc, &mut edited) {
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
        if d.done + d.failed + d.retried > 0 {
            eprintln!("drained: {d:?}");
            write_board(&fc, &store)?;
        }
        for (poll, next) in fc.polls.iter().zip(&mut next_poll) {
            if now() < *next {
                continue;
            }
            if let Outcome::Transient(e) | Outcome::Permanent(e) = driver::run_poll(poll, &config, &fc.dir) {
                eprintln!("poll {}: {e}", poll.cmd[0]);
            }
            *next = now() + poll.every_secs;
        }
        if once {
            return Ok(());
        }
        if d.done + d.failed + d.retried == 0 {
            std::thread::sleep(std::time::Duration::from_millis(fc.runtime.poll_millis));
        }
    }
}

/// The config after an edit, so the daemon and one-shot commands follow the
/// same policy. An edit counts once two rounds read the same text (`edited`,
/// with whether it was tried: the file may be half written). A broken file is reported once and the
/// running config stays.
fn reload(path: &Path, fc: &FileConfig, edited: &mut Option<(String, bool)>) -> Option<FileConfig> {
    let text = std::fs::read_to_string(path).ok()?;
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
    match FileConfig::parse(&text, fc.dir.clone()) {
        Ok(new) => {
            *edited = None;
            Some(new)
        }
        Err(e) => {
            eprintln!("{}: {e:#}; keeping the running config", path.display());
            None
        }
    }
}
