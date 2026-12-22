# Changelog

All notable changes are documented here. The project follows [Semantic Versioning](https://semver.org/); before 1.0, minor versions may break configuration and state.

## [Unreleased]

## [0.3.0] - 2026-12-22

**Upgrading from 0.2:** stop `orchestra run`, replace the binary, start `run` again. Agents can go on working. From 0.1, first take the extra step described under 0.2.0.

Added:

- **Upgrade without stopping.** From this version on, replacing the binary is enough: agents keep working and an active `orchestra run` goes on as the new version, in the same process. A new binary that does not accept the project is reported and not used. An older binary refuses a database that a newer format has written, so there is no downgrade across a format change.
- **`orchestra revise <task> "<what changed>"`** sends a changed brief to a task under way. Its work is kept, and reviewed and approved again.
- **`orchestra sim --stats <file>`** simulates with the durations and failure rates of your own project, taken from `orchestra --json stats`. It needs 20 samples per value and says which values it took. Waiting for a merge by hand is not taken for time in the merge queue.
- **`orchestra queue --help`** describes each signal and option.
- **`orchestra --version`** names the commit it was built from.

Fixed:

- **`orchestra run`** no longer returns while tasks wait for a loaded machine. Before, nothing noticed that the machine had recovered.
- **The `omp` poll** no longer misses a session file now and then, and with it a cost or a rate limit until the next poll.
- **`orchestra stats`** counts the wait for a merge by hand as waiting for a person, and the board says when a task waits for its hand-over to the merge queue. Merges finished before the upgrade are not counted.

## [0.2.0] - 2026-12-22

Breaking: a 0.1 database needs one step with the old binary, and `[runtime] snapshot_every` is gone.

**Upgrading from 0.1**, per project, while no `orchestra run` is active and no agent is at work:

1. Change any engine value in `.orchestra/orchestra.toml`, for example `stall_secs`, and run `orchestra status` once with the **0.1** binary. This writes the current state; 0.2 refuses a database without it.
2. Remove `snapshot_every` from the config if you set it: unknown keys are errors.
3. Install 0.2. Do not open the project with 0.1 again.

Fixed:

- **Unreviewed code could land.** A worker's fix after a merge-queue rejection skipped the review, and a person's approval survived later changes. Both now hold for a patch: they survive a clean rebase or a renumbered migration, and are asked for again after any other change.
- **An upgrade could reopen landed tasks.** The state is now stored with every change and the event log is never replayed under newer rules.
- **Answering a worker's question** no longer waives evidence and the diff budget for its next report.
- **Stacked tasks** leave the merge queue together with the task they are stacked on, at any depth.
- **A landing of another commit** than the approved one opens a decision instead of closing the task.
- **Editing the config during a `run`:** only that `run` switches the policy. A report that arrives in between is decided under the policy in force.

Added:

- **Claims checked against the diff:** a change to a file that another running task claims goes back to the worker; other changes outside the claims are shown on the board.
- **`[repo] check`:** a quick command of your project, such as `cargo check`, that a report must pass before the review starts.
- **`budget_cents`:** a task that costs more waits for your decision. Needs the `omp` poll.
- **`orchestra stats`:** time per phase, time with open decisions, losses, returns and cost per profile.
- **Polls `omp` and `host`:** cost and rate limits of `omp` agents; a pause in new starts while the machine is short of memory, disk or CPU (Linux). Both are off until you add them to `[[polls]]`.
- **`[runtime] keep_events`** (default 20000, `0` keeps everything): the event log and settled effects no longer grow forever.
- **`queue landed` and `queue rejected`** accept a short commit id.
- **Release binaries** for Linux (static) and macOS on x86_64 and ARM64, with checksums and a build provenance attestation (`gh attestation verify <file> --repo gldkru/orchestra`).

Changed:

- Admission no longer walks the backlog: 621k instead of 43k events/s in a simulation of 1000 tasks.

## [0.1.0] - 2026-12-22

First version. Source only.

- Deterministic engine for admission, reviews, merge-queue hand-over, bounded retries and decisions, with a fault-injecting simulator (`orchestra sim`).
- Local by design: `.orchestra/` in the project and no daemon; `orchestra run` returns when somebody is needed.
- Workers' reports checked against git; reviews bound to a commit, in a checkout of their own.
- Claims, dependencies, stacked branches, numbered resources, holds and human gates.
- Adapters in the binary: Orca (agent sessions) and Locktender (merge queue).

[Unreleased]: https://github.com/gldkru/orchestra/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/gldkru/orchestra/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/gldkru/orchestra/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/gldkru/orchestra/releases/tag/v0.1.0
