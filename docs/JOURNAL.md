# Journal

## Live Snapshot

- Spike complete: `orchestra-core` (reducer, invariants I1–I10, simulator),
  `orchestra-runtime` (SQLite WAL log + snapshots + outbox, subprocess
  driver), `orchestra-cli` (`orchestra` commands, daemon, `sim`).
- Adapters: Orca (workspaces, sessions, messages), Pull Forge (enqueue,
  dequeue, event plugin). Not yet run against live systems.
- Tests: analytic 6, protocol 16, stochastic 4, golden 3, runtime 5.
- Engine speed (`sim --bench`, loaded 16-core host): 65k events/s at 100
  tasks, 12k at 1000, 25k on a 2000-task DAG.
- Next: shadow trial on a real backlog (backlog item 2), remote ingress.

## Log

- 2026-12-18: spike: core reducer, simulator with analytic/stochastic/golden tests, runtime store and outbox, CLI, Orca and Pull Forge adapters, RFCs 0001–0005.
- 2026-12-18: adopt in-flight tasks (`orchestra adopt`); worker stops at enqueue, not approval (renumber/rebase reuse the session); first deployment: SpecForge coordinator in manual mode.
