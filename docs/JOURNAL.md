# Journal

## Live Snapshot

- Spike complete: `orchestra-core` (reducer, invariants I1–I10, simulator),
  `orchestra-runtime` (SQLite: state, audit log, outbox; subprocess
  driver), `orchestra-cli` (`orchestra` commands, `run`, `sim`).
- Local by design: `.orchestra/` in the project, `orchestra run` returns when
  somebody is needed, no daemon. Adapters ship in the binary: Orca (sessions
  on this machine), Locktender (merge queue), `omp` (cost, rate limits),
  `host` (pressure).
- A review pass and a human approval hold for a patch, not for a task
  (RFC 0002 §4); git decides whether a patch is the same (RFC 0004 §2.3).
- `run` becomes a replaced binary by `exec`; raise `FORMAT` in the store when
  the stored shape or meaning changes (RFC 0004 §6).
- Engine speed (`sim --bench`, 24 threads): 707k events/s at 100 tasks, 621k
  at 1000, 523k on a 2000-task DAG.
- Tried with real agents: two workers at once, a review return, a rebase that
  kept its review, an escalation returned with findings, landings through
  Locktender. Not yet: a rejection by the queue.
- This checkout is a Locktender project (slots 10, 11): `main` takes pushes
  from the queue, so keep it free of uncommitted changes.
- Next: more than two workers at once.

## Log

- 2026-12-18: spike: core reducer, simulator with analytic/stochastic/golden tests, runtime store and outbox, CLI, Orca and Pull Forge adapters, RFCs 0001–0005.
- 2026-12-18: adopt in-flight tasks (`orchestra adopt`); worker stops at enqueue, not approval (renumber/rebase reuse the session); first deployment, in manual mode.
- 2026-12-22: Locktender adapter replaces Pull Forge; landings and rejections are reconciled from tickets (RFC 0004 §5.1) instead of pushed by plugin events.
- 2026-12-22: enqueue pins the approved head (`locktender enqueue --head`).
- 2026-12-22: `[[polls]]` and config reload in `orchestra run`; the adapter's `watch` loop is gone.
- 2026-12-22: no daemon: `.orchestra/` per project, `run` returns for decisions; git checks and hand-over (`[repo]`); Orca adapter rewritten against the real CLI (idempotent launch, own review checkout, liveness); adapters in the binary.
- 2026-12-22: help text for `cancel` and `release`; backlog renumbered 1-7; protocol test count 18.
- 2026-12-22: README rewritten for users; repository on GitHub (private).
- 2026-12-22: Orca launches keep their operation id and prompt after success, so a crash before the handle is recorded cannot start a second agent; CI.
- 2026-12-22: approvals end with the patch (queue fixes were landing unreviewed), answers no longer waive evidence and budget, a stack leaves the queue whole, another landed commit is a decision; claims checked against changed files; `[repo] check`, `budget_cents`, `orchestra stats`, `omp` and `host` polls. Golden `chaos` re-blessed: rejected work is reviewed again, two new faults (`p_new_patch`, `p_over_cost`). Not seen yet: a real 429 in an omp session file.
- 2026-12-22: 0.2.0: the state is written with every batch and the log is never replayed; replay under changed rules had turned a landed task into an open one. A 0.1 database needs one step with the old binary (RFC 0004 §1.2).
- 2026-12-22: first batch with two workers, on this backlog: one policy at a time, admission index, log compaction. 3 landed, $3.72, no session lost, no decision opened; review caught an I2 violation in the admission index. After a clean rebase the engine kept the review, confirmed with `git range-diff`. `stats` does not count waiting for a manual merge (backlog 3).
- 2026-12-22: changelog, license file and a release workflow modelled on Locktender's (tag, CI, four targets, checksums, attestation); versions 0.1.0 (source only, `f528b9f`) and 0.2.0. The GitHub repository is public.
- 2026-12-22: `stats` counts the wait for a merge by hand. Second batch, landed by Locktender (three batches, no rejection): `revise`, `sim --stats`, help for `queue`; $4.17, four review returns, one escalation. The batch ran on an engine built before the log compaction and the admission index: a leftover `CARGO_TARGET_DIR` made the install copy an old binary, so those two are not tried live yet.
- 2026-12-22: third batch, on the current engine: build commit in `--version`, hand-over time out of `sim --stats`, upgrade of an active `run`; $5.05. `revise` used live on a running worker. Found by use: `run` returned while work waited for the `host` poll; the `omp` poll skipped a file when `jq` closed the pipe early; uncommitted edits in this checkout made Locktender refuse a landing twice. Release 0.3.0.
