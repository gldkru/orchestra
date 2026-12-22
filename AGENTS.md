# Orchestra: agent instructions

Orchestra supervises parallel coding agents: a deterministic engine decides
who starts, what is reviewed, what is enqueued and what needs a person;
adapters perform; the simulator proves it.

## Session protocol

1. Read `docs/JOURNAL.md` (`## Live Snapshot`) first; append one line to
   `## Log` at the end of every session that changed something.
2. Behavior changes start in the RFCs (`docs/rfc/`); code follows them.
3. Build and test on the Linux build host, not a laptop.
4. User-visible change: add it to `CHANGELOG.md` under `[Unreleased]`, and new
   options to `orchestra.example.toml`.

## Core invariants (do not break)

- `orchestra-core` is pure: no I/O, no clock, no threads, no vendor or
  tool names. Time comes in as an argument; effects go out as data.
- Every decision lives in the reducer (`step = apply + admit`). The runtime
  persists and delivers; adapters perform. No policy in adapters.
- Commands are validated in full before any mutation; signals are never
  refused (stale or duplicate ones become notes).
- Every loop is bounded by a counter that only a coordinator decision
  resets (I6). Every wait on a person is an open decision (I10).
- Events, their effects and the snapshot commit in one transaction.
- A golden trace change is a behavior change: bless it deliberately and say
  why in the commit.

## Checks

```
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --release        # analytic, protocol, stochastic, golden, runtime
cargo run --release -p orchestra-cli -- sim --scenario chaos -n 200 --seeds 1..20
ORCHESTRA_BLESS=1 cargo test -p orchestra-core --release --test golden   # after an intended change
```

A new failure class gets a protocol test (single step) or a simulator
fault (`sim::Behavior`) plus an invariant, never only a fix.

## Releasing

1. Set `version` in `Cargo.toml` (and `Cargo.lock`), give the `[Unreleased]`
   notes a `## [X.Y.Z] - date` heading, update the links at the end of
   `CHANGELOG.md` and the version in the README's install command.
2. Push `main`, then `gh workflow run release.yml`: it builds every archive and
   publishes nothing.
3. Green: `git tag -a vX.Y.Z -m "Orchestra X.Y.Z"` and push the tag. The
   release text is that changelog section.

## Context pointers

| Topic | File |
|---|---|
| Architecture, interfaces, performance | `docs/rfc/0001-spike-architecture.md` |
| Phases, admission, lanes, parking, decisions | `docs/rfc/0002-task-state-machine.md` |
| Invariants, proofs, simulator, golden policy | `docs/rfc/0003-invariants-and-proofs.md` |
| Store, outbox, adapter protocol | `docs/rfc/0004-runtime-store-and-adapters.md` |
| Which failure is solved where | `docs/rfc/0005-failure-catalog-mapping.md` |
| Open work | `docs/POST_SPIKE_BACKLOG.md` |
| Example policy | `orchestra.example.toml` |
| Reducer entry | `crates/orchestra-core/src/reducer.rs` |
| Admission and watchdog | `crates/orchestra-core/src/schedule.rs` |
| Signal handling | `crates/orchestra-core/src/flow.rs` |
| Invariants | `crates/orchestra-core/src/invariants.rs` |
| Simulator and fake world | `crates/orchestra-core/src/sim/` |
| Store and outbox | `crates/orchestra-runtime/src/store.rs` |
