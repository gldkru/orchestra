<h1 align="center">Orchestra</h1>

<p align="center">
  <b>Runs a backlog through parallel coding agents: who starts next, what gets reviewed, what goes to the merge queue, and when a person is needed.</b>
</p>

<p align="center">
  <a href="https://github.com/gldkru/orchestra/actions/workflows/ci.yml"><img src="https://github.com/gldkru/orchestra/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/gldkru/orchestra/releases"><img src="https://img.shields.io/github/v/release/gldkru/orchestra?include_prereleases&sort=semver" alt="Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue" alt="License: Apache-2.0"></a>
  <img src="https://img.shields.io/badge/status-alpha-orange" alt="Status: alpha">
</p>

```mermaid
flowchart LR
  T[tasks.toml] --> W[Worker]
  W -->|question| Y[You or your agent]
  Y -->|answer| W
  W -->|done| R[Reviewer]
  R -->|findings| W
  R -->|pass| Q[Merge queue]
  Q -->|rejected| W
  Q -->|landed| M[main]
```

Orchestra is a single Rust binary that an agent runs inside the project it works on. It starts a worker for each task in its own git worktree, checks the worker's report against git, has another agent review exactly that commit and hands the approved commit to your merge queue. The rules live in a deterministic engine, not in a coordinator agent's memory, so a restart or a compacted context loses nothing.

There is no server and no daemon. Config, state and briefs live in `.orchestra/` in the project, ignored by git.

> **Status: alpha.** The engine is exercised by a built-in simulator with fault injection; running real agents end to end is new. Read [Support tiers](#support-tiers) first.

## Choose your path

| You have | What you get |
|---|---|
| **Orca and Locktender** | The full loop. Both adapters are part of the binary; enable the Locktender lines in the config. |
| **Orca only** | Workers and reviewers run by themselves. `orchestra run` returns with each approved commit; you merge it and confirm. |
| **Something else** | Write an adapter: any executable that reads JSON on stdin. An operation without one waits in `orchestra effects` until a person or agent performs it and runs `orchestra ack`. |

Just looking? `orchestra sim` runs 100 simulated tasks with crashed sessions, returned reviews and queue rejections in under a second:

```bash
cargo build --release
./target/release/orchestra sim
```

## Quick start

Running needs Linux or macOS and `git`; the bundled adapters also need `bash` and `jq`. Take a binary from [GitHub Releases](https://github.com/gldkru/orchestra/releases/latest):

```bash
v=v0.3.0 t=x86_64-unknown-linux-musl   # or aarch64-unknown-linux-musl, x86_64-apple-darwin, aarch64-apple-darwin
curl -fsSL "https://github.com/gldkru/orchestra/releases/download/$v/orchestra-$v-$t.tar.gz" | tar xz
install -m 755 "orchestra-$v-$t/orchestra" ~/.local/bin/
```

or build it with a Rust toolchain that knows edition 2024: `cargo install --path crates/orchestra-cli`. To upgrade, install the new binary over the old one: agents and an active `orchestra run` go on. From 0.2 [stop `run` once](CHANGELOG.md#030---2026-12-22); 0.1 takes [one extra step](CHANGELOG.md#020---2026-12-22).

```bash
cd ~/my-project
orchestra init                    # creates .orchestra/; edit .orchestra/orchestra.toml
```

Describe the work in `.orchestra/tasks/export.toml`:

```toml
[[tasks]]
key = "csv-export"
title = "CSV export"
tier = "M"                        # S lands without review; M and L get a reviewer
claims = ["src/export"]           # overlapping tasks never run at once
brief = [".orchestra/tasks/csv-export.md"]

[[tasks]]
key = "csv-export-ui"
tier = "M"
after = ["csv-export"]            # starts once that one has landed
human_gate = true                 # you approve before the merge queue
brief = [".orchestra/tasks/csv-export-ui.md"]
```

Then:

```bash
orchestra add .orchestra/tasks/export.toml
orchestra run                     # returns when somebody is needed
orchestra answer csv-export "Semicolons, UTF-8 with BOM"
orchestra run
```

Changed your mind while a task is under way? Edit its brief, then `orchestra revise csv-export "Export dates as ISO 8601"`: the worker reads the brief again and continues, and the new work is reviewed and approved again.

`orchestra run` returns when a new decision is waiting, when nothing can move without you, or when all tasks are settled. It prints each open item with the command that settles it. An agent in charge starts it as a background command and is woken by its exit; reports that arrive in between are kept.

## Features

- **Admission:** critical path first, within limits per pool and per model provider; tasks that claim the same paths never overlap.
- **Approval bound to the change:** a verdict counts only for the head it names, and the reviewer gets its own checkout. After a clean rebase a review and your approval still hold; after any other change both are asked for again.
- **Reports checked against git:** uncommitted files, an unknown commit, a moved or empty branch, or a failing quick check of your project (`[repo] check`) are refused in the worker's own shell. A change to files another running task claims is sent back.
- **Bounded retries:** restarts, review returns and queue rejections have limits; past them the task becomes a decision for you.
- **Lost sessions:** a closed terminal gets one replacement in the same workspace; a silent agent is nudged first.
- **No double starts:** launches carry an operation id stored before the call, so a retry finds the same agent.
- **Budgets:** a task that outgrows its diff size or its cost (`budget_cents`, for `omp` agents) waits for your decision.
- **Limits noticed:** a provider's rate limit or a host short of memory, disk or CPU pauses new starts (optional polls `omp` and `host`).
- **`orchestra stats`:** time per phase, time spent waiting for you, losses, returns and cost per profile.
- **Numbered resources:** migrations or ADRs get their numbers in landing order.
- **Stacked branches, holds and human gates.**
- **Live config:** edits to `orchestra.toml` apply to a running `run`; a broken edit is logged and ignored.
- **Simulator:** try your own policy and backlog with `orchestra sim --policy orchestra.toml --tasks tasks.toml`.

## Support tiers

| Tier | Setup | Expectation |
|---|---|---|
| **1: tried with real agents** | One machine, Orca with `omp` agents, two workers and one reviewer at a time, merges by hand or through Locktender 0.3, cost from the `omp` poll | The path to start with |
| **2: covered by tests only** | A rejection by Locktender, more than two workers at once, other Orca agents, pauses on a rate limit or a loaded host | Expect rough edges |
| **Not supported** | Workers on another machine | See the [backlog](docs/POST_SPIKE_BACKLOG.md) |

Agents run with your user's rights. Orchestra does not sandbox them.

## Documentation

- Commented config: [`orchestra.example.toml`](orchestra.example.toml), also what `orchestra init` writes.
- [Architecture](docs/rfc/0001-spike-architecture.md) and the [task state machine](docs/rfc/0002-task-state-machine.md).
- [Invariants, proofs and the simulator](docs/rfc/0003-invariants-and-proofs.md).
- [Runtime, git checks and the adapter protocol](docs/rfc/0004-runtime-store-and-adapters.md).
- [Failure catalog](docs/rfc/0005-failure-catalog-mapping.md): which failure is handled where.
- [Backlog](docs/POST_SPIKE_BACKLOG.md). Working on Orchestra itself: [AGENTS.md](AGENTS.md).

The core (`crates/orchestra-core`) is a pure state machine; SQLite, git and adapters are a thin layer around it.

## License

Apache-2.0.
