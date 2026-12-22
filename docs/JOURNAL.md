# Journal

## Live Snapshot

- Spike complete: `orchestra-core` (reducer, invariants I1–I10, simulator),
  `orchestra-runtime` (SQLite WAL log + snapshots + outbox, subprocess
  driver), `orchestra-cli` (`orchestra` commands, daemon, `sim`).
- Adapters: Orca (workspaces, sessions, messages), not yet run live;
  Locktender (enqueue, dequeue, ticket sync, main-flake plugin), run end to
  end against Locktender 0.2.0 on a scratch repository.
- Tests: analytic 6, protocol 16, stochastic 4, golden 3, runtime 5,
  locktender adapter 5.
- Engine speed (`sim --bench`, loaded 16-core host): 65k events/s at 100
  tasks, 12k at 1000, 25k on a 2000-task DAG.
- SpecForge runs `orc daemon` (`run --once` + adapter `sync`) as a service in
  devbox: enqueue, dequeue and queue verdicts are automatic, the rest manual.
- Next: shadow trial on a real backlog (backlog item 2), remote ingress.

## Log

- 2026-12-18: spike: core reducer, simulator with analytic/stochastic/golden tests, runtime store and outbox, CLI, Orca and Pull Forge adapters, RFCs 0001–0005.
- 2026-12-18: adopt in-flight tasks (`orchestra adopt`); worker stops at enqueue, not approval (renumber/rebase reuse the session); first deployment: SpecForge coordinator in manual mode.
- 2026-12-22: Locktender adapter replaces Pull Forge; landings and rejections are reconciled from tickets (RFC 0004 §5.1) instead of pushed by plugin events.
- 2026-12-22: enqueue pins the approved head (`locktender enqueue --head`); SpecForge: queue ops handled by the adapter, verdicts by `sync`.
