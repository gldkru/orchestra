# Journal

## Live Snapshot

- Spike complete: `orchestra-core` (reducer, invariants I1–I10, simulator),
  `orchestra-runtime` (SQLite WAL log + snapshots + outbox, subprocess
  driver), `orchestra-cli` (`orchestra` commands, `run`, `sim`).
- Local by design: `.orchestra/` in the project, `orchestra run` returns when
  somebody is needed, no daemon. Adapters ship in the binary: Orca (sessions
  on this machine), Locktender (merge queue).
- Tests: analytic 6, protocol 18, stochastic 4, golden 3, runtime 5,
  locktender adapter 5, run and Orca adapter 10.
- Engine speed (`sim --bench`, loaded 16-core host): 65k events/s at 100
  tasks, 12k at 1000, 25k on a 2000-task DAG.
- Next: real backlogs with more than one worker at a time.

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
