# RFC 0001: Orchestra spike architecture

Status: spike implemented (2026-12-18)

## 1. Problem

Running 5–15 coding agents in parallel on one repository was coordinated by
an LLM coordinator that kept the plan in its context, a hand-edited ledger and
ad-hoc shell calls. Over 25 days it produced 47 coordinator-side and 37
worker-side failure classes (RFC 0005). The expensive ones are not model
errors; they are missing machinery:

- free capacity not refilled, idle sessions holding RAM (8.7 GiB in 38 sessions);
- the critical path worked serially while leaves ran in parallel;
- 185 of 217 escalations were sessions that simply finished a turn;
- verdicts not bound to the commit that lands, PASS without evidence;
- serialized resources (migration numbers) colliding in the merge queue;
- state lost on context compaction; nobody could see status without asking.

Every one of these is a scheduling or bookkeeping problem with a known
algorithmic answer. Orchestra moves them out of prose and into a
deterministic engine; the LLM coordinator keeps only judgment calls
(decisions), and agents keep only the work.

## 2. Non-goals

- Not a merge queue. Landing, batching, bisection and flake quarantine stay
  in the merge queue (e.g. Locktender); orchestra enqueues approved heads and
  listens to its verdicts.
- Not an agent runtime. Starting terminals, models and worktrees is an
  adapter concern.
- Not a workflow engine (Temporal and kin): the sources of truth (git, the
  agent runtime, the merge queue) already exist and are reconciled, not
  orchestrated; policies change daily and must apply to in-flight work
  without workflow versioning.

## 3. Topology

```
        coordinator (person or LLM)            agents (any runtime)
        add / answer / resolve / hold          report done|ask|verdict
                    \                              /
                     v                            v
                 +-------------------------------------+
                 |  orchestra (CLI + `run`)            |
                 |   store: SQLite WAL event log,      |
                 |          snapshots, effect outbox   |
                 |   core:  step(State, Event) ->      |
                 |          effects (pure, no clock)   |
                 +-------------------------------------+
                     |  effects (JSON on stdin)   ^ signals (JSON events)
                     v                            |
         adapters: create_workspace, start_session, send_message,
         stop_session, remove_workspace, enqueue, dequeue, notify
         (Orca, plain git worktrees + tmux, a merge queue plugin, ...)
```

## 4. Crate seams

| Crate | Role | Depends on |
|---|---|---|
| `orchestra-core` | Domain model, config, the reducer (`step = apply + admit`), invariants, views, simulator. No I/O, no clock, no vendor names. Compiles to any target. | serde |
| `orchestra-runtime` | SQLite store (event log, snapshots, outbox), subprocess driver, outbox executor. | core, rusqlite, libc |
| `orchestra-cli` | `orchestra` binary: commands, the `run` loop, bundled adapters, `sim`. | core, runtime, clap |

The reducer is the only place that decides anything. The runtime persists
and delivers; adapters perform. Swapping Orca for tmux, or Locktender for a
GitHub merge queue, touches only adapter scripts.

## 5. Interfaces

### 5.1 Events (ingress)

One JSON object per event, tagged by `type` (snake_case). Two kinds:

- **Commands** (`add_tasks`, `cancel`, `revise`, `answer`, `approve`, `resolve`,
  `hold`, `release`) come from the coordinator. They are validated in full
  before any mutation and refused with an error message; a refused command
  leaves no trace.
- **Signals** (`effect_ok`, `effect_failed`, `done`, `ask`, `heartbeat`,
  `exited`, `verdict`, `rate_limited`, `usage`, `pressure`, `landed`, `rejected`,
  `main_flake`, `tick`) come from adapters and agents. They are never
  refused: duplicate, stale or misaddressed signals become audit notes.
  This makes every ingress path at-least-once safe.

`orchestra event` reads raw JSONL on stdin; every other CLI subcommand is
sugar that builds one event.

### 5.2 Effects (egress)

Tagged by `op`, each carrying an `id` that is the idempotency key:

| op | Payload | Adapter returns |
|---|---|---|
| `create_workspace` | task, role, branch, base | workspace handle (path) |
| `start_session` | session, task, role, profile, pool, workspace, branch, brief[], message? | session handle |
| `send_message` | session, handle, task, structured message | – |
| `stop_session` | session, handle, task, checkpoint | – |
| `remove_workspace` | task, workspace | – |
| `enqueue` / `dequeue` | task, branch, head?, priority? | – |
| `notify` | decision, task?, kind, text | – |

Messages are structured (`nudge`, `answer`, `return`, `fix_report`,
`rebase`, `renumber`, `rejected`, `resume`, `revised`); adapters render wording. This
removes prose drift between briefs and lets the simulator react without
parsing text.

### 5.3 Configuration

`orchestra.toml` = engine policy + `[runtime]` + `[handles.<op>]`. See
`orchestra.example.toml`. Policy sections: `engine` (bounds and timers),
`pools` (capacity domains with `max_sessions`, `max_active`,
`capabilities`), `profiles` (pool, provider, `escalate_to`), `providers`
(`max_active`), `routing` (first matching tier/kind rule), `review` (reviewer
profile per tier), `lanes` (serialized resources, optional ordinals),
`brief` (shared rule files referenced by path).

Unknown keys are errors. Policy can change at any time and applies from the
next event on (RFC 0004 §1.3).

## 6. Why a pure reducer

`step(&mut State, &Config, now, &Event) -> Result<Outcome>` reads no clock and
performs no I/O. Consequences used throughout:

1. **Recovery**: the state is one value, stored with every batch; after a
   crash or a lost coordinator context it is a read, not a reconstruction.
2. **Simulation**: the same reducer runs against a seeded fake world at
   ~10⁴–10⁵ events/s, so policy changes are tried on months of synthetic
   load before they touch agents (RFC 0003).
3. **Golden traces**: a 64-bit hash of every effect in a seeded run pins
   behavior; any change to scheduling shows up as a diff that must be
   blessed deliberately.

## 7. Performance

Admission does not walk the backlog. Queued tasks are indexed by what can
block them: an unmet dependency or stacked parent, else their profile
(idle session or new one) and claim set. A pass skips a pool without
capacity whole, reads one task per claim set until it starts work, and
ends when capacity is used up.

Measured on x86_64, 24 threads, `orchestra sim --bench`, best of 3:

| Scenario | Tasks | Events | Events/s | before the index |
|---|---|---|---|---|
| chaos (all faults) | 100 | 5.2k | 707k (376k with invariants every step) | 320k |
| chaos | 1000 | 49k | 621k | 43k |
| chaos, horizon raised | 3000 | 145k | 475k | 15k |
| dag (fan-in, no faults) | 2000 | 28k | 523k | 47k |

A real deployment sees tens of events per minute; the engine cost is noise.
The budget is spent on simulation breadth instead.
