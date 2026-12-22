//! `orchestra`: every command is either an engine event (submitted to the
//! store), a read-only view, the `run` loop, or the simulator.

mod project;
mod run;
mod sim;
mod upgrade;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use orchestra_core::*;
use orchestra_runtime::config::discover;
use orchestra_runtime::{FileConfig, Store, now};
use std::collections::BTreeMap;
use std::io::BufRead;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "orchestra", version = orchestra_runtime::VERSION, about = "Supervise parallel coding agents: deterministic engine, pluggable adapters")]
struct Cli {
    /// Engine policy, runtime and adapter configuration.
    /// Default: `.orchestra/orchestra.toml` of the project around the current
    /// directory, also from its git worktrees.
    #[arg(long, short, global = true, env = "ORCHESTRA_CONFIG")]
    config: Option<PathBuf>,
    /// Print machine-readable JSON.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create `.orchestra/` in the current project: config, state and briefs,
    /// ignored by git.
    Init,
    /// Add tasks from a TOML file with `[[tasks]]` entries.
    Add { file: PathBuf },
    /// Take over in-flight tasks from a TOML file with `[[adopt]]` entries
    /// (`phase`, `task = {...}`, workspace, worker, reviewer, head...).
    Adopt { file: PathBuf },
    /// Tasks, sessions, open decisions.
    Status,
    /// Where time and money went: phases, waiting for people, profiles.
    Stats,
    /// Markdown board (to stdout, or `--out`).
    Board {
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Tell a task that its brief changed: edit the brief files, then say what
    /// changed. Its worker reads them again; review and approval start over.
    Revise {
        task: String,
        #[arg(required = true)]
        text: Vec<String>,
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
    /// Cancel a task; its unfinished dependents go to the coordinator.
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
    /// Lift the hold with this name.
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
    /// Work until the caller is needed: run effects and `[[polls]]`, watch
    /// sessions. Returns when a new decision or manual effect is waiting, or
    /// when all tasks are settled. Start it in the background and act when it
    /// returns. `--once` runs one round.
    Run {
        #[arg(long)]
        once: bool,
        /// Asked by an older `run` before it becomes this binary (RFC 0004
        /// §6.2): only say whether this config and this database will do.
        #[arg(long, hide = true, value_name = "DB")]
        accept: Option<PathBuf>,
    },
    /// Run an adapter that ships with orchestra (`orca`, `locktender`, `omp`,
    /// `host`).
    Adapter { name: String, args: Vec<String> },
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
    /// A queued branch went into the base branch: its task is done.
    Landed {
        /// The task's branch.
        #[arg(long)]
        branch: String,
        /// The branch commit that went in, not the merge commit. Another one
        /// than was approved opens a decision.
        #[arg(long)]
        head: String,
        /// What the base branch points to now.
        #[arg(long)]
        main: Option<String>,
    },
    /// The queue threw a branch out: its worker gets rework, or the
    /// coordinator a decision after too many rejections. Give exactly one of
    /// `--conflict`, `--checks`, `--other`.
    Rejected {
        /// The task's branch.
        #[arg(long)]
        branch: String,
        /// The branch commit that was queued. A report on another one is stale
        /// and only noted.
        #[arg(long)]
        head: String,
        /// A conflicting file, repeatable: the worker rebases onto the base
        /// branch. Excludes `--checks` and `--other`.
        #[arg(long)]
        conflict: Vec<String>,
        /// The log of the failed checks, sent to the worker to fix. Excludes
        /// `--conflict` and `--other`.
        #[arg(long)]
        checks: Option<String>,
        /// Any other reason, sent to the worker to act on. Excludes
        /// `--conflict` and `--checks`.
        #[arg(long)]
        other: Option<String>,
    },
    /// A test failed on the base branch by chance: opens a decision for the
    /// coordinator.
    Flake {
        /// Name of the test.
        test: String,
    },
}

fn main() -> Result<()> {
    let inherited = upgrade::inherited_lock();
    let cli = Cli::parse();
    if let Cmd::Sim(args) = &cli.cmd {
        return sim::run(args, cli.json);
    }
    if let Cmd::Init = cli.cmd {
        return project::init(&std::env::current_dir()?);
    }
    if let Cmd::Adapter { name, args } = &cli.cmd {
        return project::adapter(name, args);
    }
    let config = match cli.config {
        Some(path) => path,
        None => discover(&std::env::current_dir()?).context("no .orchestra/orchestra.toml here; run `orchestra init` in the project")?,
    };
    let fc = FileConfig::load(&config)?;
    if let Cmd::Run { accept: Some(db), .. } = &cli.cmd {
        return upgrade::accept(&fc, db);
    }
    let mut store = open_store(&fc)?;
    let event = match cli.cmd {
        Cmd::Sim(_) | Cmd::Init | Cmd::Adapter { .. } => unreachable!("handled above"),
        Cmd::Status => return print_status(&store, cli.json),
        Cmd::Stats => {
            let v = view::stats(store.state(), now());
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                print!("{}", view::stats_text(&v));
            }
            return Ok(());
        }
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
            return finish(&fc, &mut store, r.map(|s| vec![(s.results, s.effects)]).unwrap_or_default(), cli.json);
        }
        Cmd::Run { once, .. } => return run::run(fc, store, inherited, once, cli.json),
        Cmd::Event => {
            let events: Vec<Event> = std::io::stdin()
                .lock()
                .lines()
                .filter(|l| l.as_ref().map_or(true, |l| !l.trim().is_empty()))
                .map(|l| Ok(serde_json::from_str(&l?)?))
                .collect::<Result<_>>()?;
            let s = store.submit(now(), &events)?;
            return finish(&fc, &mut store, vec![(s.results, s.effects)], cli.json);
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
        Cmd::Revise { task, text } => Event::Revise { task, text: text.join(" ") },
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
        Cmd::Report { what, session } => {
            let ev = report_event(what, session.context("--session or ORCHESTRA_SESSION is required")?)?;
            check_report(&fc, &mut store, ev)?
        }
        Cmd::Queue { what } => match what {
            QueueSignal::Landed { branch, head, main } => Event::Landed { branch, head: full_sha(&fc, head), main },
            QueueSignal::Rejected { branch, head, conflict, checks, other } => {
                let reason = match (conflict.is_empty(), checks, other) {
                    (false, None, None) => Rejection::Conflict { files: conflict },
                    (true, Some(log), None) => Rejection::Checks { log },
                    (true, None, Some(reason)) => Rejection::Other { reason },
                    _ => bail!("give exactly one of --conflict, --checks, --other"),
                };
                Event::Rejected { branch, head: full_sha(&fc, head), reason }
            }
            QueueSignal::Flake { test } => Event::MainFlake { test },
        },
        Cmd::Pressure { pool, level } => Event::Pressure { high: parse_level(&level)?, pool },
        Cmd::RateLimited { provider, secs } => Event::RateLimited { provider, until: now() + secs },
        Cmd::Tick => Event::Tick,
    };
    let s = store.submit(now(), &[event])?;
    let refused = s.results.iter().find_map(|r| r.as_ref().err().cloned());
    finish(&fc, &mut store, vec![(s.results, s.effects)], cli.json)?;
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
            Event::Done { session, report: orchestra_core::Report { branch, head, base, diff_lines, evidence, ordinals, dirty, summary, ..Default::default() } }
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
fn finish(fc: &FileConfig, store: &mut Store, batches: Vec<Batch>, json: bool) -> Result<()> {
    if let Some((old, new)) = store.policy_change.take() {
        eprintln!("policy changed: {old} -> {new}; in-flight tasks follow the new policy");
    }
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
    let db = fc.resolve(&fc.runtime.db);
    if let Some(dir) = db.parent() {
        std::fs::create_dir_all(dir)?;
    }
    Store::open(&db, fc.engine.clone(), fc.runtime.keep_events)
}

/// The engine compares heads as text; a person may type a short one.
fn full_sha(fc: &FileConfig, head: String) -> String {
    fc.git().and_then(|repo| repo.commit(&head)).unwrap_or(head)
}

/// What git can tell about a report, before the engine sees it.
fn check_report(fc: &FileConfig, store: &mut Store, ev: Event) -> Result<Event> {
    let Some(repo) = fc.git() else { return Ok(ev) };
    Ok(match ev {
        Event::Done { session, report } => {
            let base_ref = store.policy()?.engine.base_ref;
            Event::Done { session, report: repo.check_done(store.state(), &base_ref, session, report)? }
        }
        Event::Verdict { session, head, verdict } => Event::Verdict { session, head: repo.check_reviewed(head)?, verdict },
        ev => ev,
    })
}
