# orchestra

Supervise parallel coding agents with a deterministic engine instead of a
coordinator's memory.

- **Engine** (`orchestra-core`): a pure reducer decides admission
  (critical path first, claims, capacity, parking), review gating bound to
  heads, merge-queue admission (stacking, serialized lanes with ordinals,
  holds, human gates), watchdogs and bounded retries. Everything that needs
  a person becomes an explicit decision.
- **Runtime** (`orchestra-runtime`): SQLite event log, snapshots and a
  transactional effect outbox; adapters are any executable speaking JSON on
  stdin (exit 75 = retry).
- **Simulator**: the same reducer against a seeded fake world with every
  fault class; invariants after every step, exact makespans in fault-free
  worlds, optimality versus exhaustive search, fault laws within 4σ.

There is no server and no daemon: an agent runs `orchestra` in the project
it works on, and everything it needs lives there in `.orchestra/` (config,
state, board, briefs), ignored by git.

```
orchestra init                    # once per project; edit .orchestra/orchestra.toml
orchestra add tasks.toml          # [[tasks]] key, tier, claims, after, brief...
orchestra run                     # works until you are needed, then returns
orchestra answer <task> "..."     # or approve / resolve, as printed; run again
orchestra status | board | effects
```

`orchestra run` starts workers and reviewers, checks reports, hands approved
commits to the merge queue and watches sessions. It returns when a decision
is waiting or all tasks are settled, so an agent starts it as a background
command and is woken by its exit. Reports that arrive in between are kept;
one `run` per project at a time.

Workers and reviewers report with `orchestra report done|ask|verdict` from
their own git worktrees; the project is found through git. With `[repo]` a
report is checked against git before it counts. Adapters for Orca (sessions)
and Locktender (merge queue) are part of the binary (`orchestra adapter`);
any other executable works too, and an op without an adapter waits in
`orchestra effects` for `orchestra ack`.

Design: `docs/rfc/`. Agent instructions: `AGENTS.md`.
