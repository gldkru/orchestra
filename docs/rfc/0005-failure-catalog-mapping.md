# RFC 0005: Failure catalog mapping

Status: spike implemented (2026-12-18)

Source: two catalogs mined from 25 days of parallel-agent runs on one
monorepo (coordinator side C-F01…F47, worker side W-F01…F37). Each row says
where the failure is now excluded:

- **Engine**: excluded by construction in `orchestra-core`, with the
  invariant or test that checks it (RFC 0003).
- **Adapter**: an adapter responsibility with a stated contract (RFC 0004).
- **Queue**: belongs to the merge queue (Locktender already handles it or
  has its own backlog); orchestra only feeds it correct inputs.
- **Policy**: a configuration knob; orchestra makes it explicit and
  simulable.
- **Backlog**: not solved by the spike; listed in `POST_SPIKE_BACKLOG.md`.

## 1. Coordinator

| Id | Failure | Answer | Where |
|---|---|---|---|
| C-F01 | Free capacity not refilled | Admission runs after every batch; work conservation checked exactly (T1, Graham) | Engine |
| C-F02 | Session budget miscounted | Sessions counted by the engine per pool (`max_sessions`) and active (`max_active`); I2 | Engine |
| C-F03 | Hand ledger drifts | State is a fold of the event log; board regenerated after every change | Engine |
| C-F04 | State lost on compaction | Coordinator holds no state; `status`/`board` are reads | Engine |
| C-F05 | "Stopped without worker_done" noise | Idle sessions are never nudged; idle exit is not a lost attempt (`idle_session_exit_is_not_a_lost_attempt`) | Engine |
| C-F06 | Critical path handled serially | Highest-level-first priority; Hu optimality test | Engine |
| C-F07 | Wrong base, missed stacking | `stacked_on` creates the workspace from the parent branch; base checked against parent head before enqueue → `rebase`; I4 | Engine |
| C-F08 | Overlapping footprints | `claims` with path-prefix overlap; I1; changed files are checked against the claims of other live tasks at done | Engine |
| C-F09 | Duplicate dispatch | One worker slot per task; stale/duplicate signals are notes; I7 | Engine |
| C-F10 | Rule churn not propagated | Briefs reference shared rule files by path (`[brief] include`), never pasted copies; policy changes apply to in-flight tasks | Engine + Policy |
| C-F11 | Pause enforced by messages | First-class `hold` (pool or global, optionally enqueue) | Engine |
| C-F12 | Holds bypassed / wrong path | Holds are named and checked in admission and enqueue; I9 for human gates | Engine |
| C-F13 | Several writers to main | Workers never land; only `enqueue` effects reach the queue | Engine |
| C-F14 | Messages to dead addresses | Messages address a session id; a message to a gone session restarts via admission with `resume` | Engine |
| C-F15 | Session end treated as ticket end | Task phase and session lifetime are separate; landing is driven by queue signals | Engine |
| C-F16 | Spec revisions invalidate in-flight work late | `revise` sends the change to the task and voids its review and approval (RFC 0002 §4.1); no automatic spec diffing | Engine |
| C-F17 | Scope/tier drift found at handoff | `budget_lines` with overrun decision at done; tier fixed at add | Engine |
| C-F18 | Routing by hand | `routing` rules by tier/kind; `escalate_to` on lost sessions; provider caps and rate-limit cooldown, fed by the `omp` poll | Engine + Policy |
| C-F19 | User decisions block silently | Every wait on a person is an open decision; I10; `notify` effect | Engine |
| C-F20 | Return loops, review latency | Reviews admitted first (T2 exact); `max_returns` then escalation; I6 | Engine |
| C-F21 | PASS without evidence | Evidence required at done for `evidence_tiers`; refusal is `fix_report` | Engine |
| C-F22 | Verdict not bound to head | Reviewer workspace at the reported head; verdict for another head is stale; a pass and a person's approval end with the patch; another landed commit is a decision | Engine |
| C-F23 | Missing capabilities | `requires` matched against pool `capabilities` for worker and reviewer at add | Engine |
| C-F24 | Conflicts found after long queue wait | Claims prevent most overlaps before work starts; rejection → `rebase` immediately | Engine + Queue |
| C-F25 | False conflicts for stacked/patch-equivalent commits | Stacked children dequeued on parent rejection; equivalence detection is the queue's | Queue |
| C-F26 | Absorbed/empty branch enqueued | Done requires a head on the task branch that adds something to its base (`[repo]`) | Engine |
| C-F27 | Migration number collisions | Ordinal lanes, single holder, one renumber each (T5); I5 | Engine |
| C-F28 | Green gates discarded when main moves | Queue concern (batching, speculative runs) | Queue |
| C-F29 | Path misclassification | Queue concern | Queue |
| C-F30 | Cheap checks after expensive wait | `[repo] check` runs before the review; queue fast-fail | Queue |
| C-F31 | Main flake ejects innocent branches | `main_flake` signal opens a decision and charges no task | Engine + Queue |
| C-F32 | Infra failures charged to branches | `rejected{other}` is mechanical rework, bounded; adapter failures are `effect_failed`, never a task attempt | Engine |
| C-F33 | Queue entries die with client processes | Enqueue is an outbox effect retried by `orchestra run`, not a foreground process | Engine + Adapter |
| C-F34 | Resource refusal loses queue position | Queue concern | Queue |
| C-F35 | Low batch yield | Queue concern | Queue |
| C-F36 | Hand merges, divergent mains | Workers never land; a landing of another head opens a decision | Engine |
| C-F37 | Disk exhaustion | Workspaces removed on land/cancel; review workspaces on verdict; `leak` decision when removal fails | Engine + Adapter |
| C-F38 | Workspace garbage | Same; removal is an effect with retries, failures are visible | Engine |
| C-F39 | Host oversubscription | `pressure` signal (`host` poll) stops admission per pool; `max_active` per pool | Engine + Policy |
| C-F40 | Isolation not applied | Adapter/host concern | Backlog |
| C-F41 | Leaked test infrastructure | Adapter kills its process group; test infra cleanup is the project's | Adapter |
| C-F42 | Startup failures, silent non-starts | Start is an effect with a typed failure; no `effect_ok` → no Running; stall watchdog on Starting | Engine + Adapter |
| C-F43 | Toolchain drift | Pool capabilities; provisioning is the host's | Backlog |
| C-F44 | Load-dependent verdicts | `pressure` admission; verdict content is the project's | Policy |
| C-F45 | Shared script edits break consumers | Out of engine scope | Backlog |
| C-F46 | Cross-host WIP handoff | `stop_session{checkpoint}` asks the adapter to save WIP before any stop of a live task | Engine + Adapter |
| C-F47 | No live status | Board file rewritten after every change; `status --json` | Engine |

## 2. Worker

| Id | Failure | Answer | Where |
|---|---|---|---|
| W-F01 | Parked worker mistaken for failure | Idle state is first class; idle exits are not failures | Engine |
| W-F02 | Contradictory completion protocol | One completion: `report done` = "work product at head H"; everything after is the engine's | Engine |
| W-F03 | worker_done killed background lands | Workers never land; the worker stops only once its branch is enqueued, or when parked (with checkpoint) | Engine |
| W-F04 | Exited/lost/never started | `exited`, stall watchdog, `effect_failed` on start; bounded restarts with `escalate_to`; geometric-law test | Engine |
| W-F05 | Restart inherited a dirty worktree | Every stop of a live task requests a checkpoint; `done --dirty` is refused | Engine + Adapter |
| W-F06 | Uncommitted edits across pauses | Same | Engine + Adapter |
| W-F07 | Untyped messages | Structured `Message` enum; adapters render wording | Engine |
| W-F08 | Asked the human, invisible prompt | `report ask` → `WaitingAnswer` + open decision (I10); runtime "needs human" detection is the adapter's | Engine + Adapter |
| W-F09 | Stale rules frozen into briefs | Briefs list rule file paths | Engine |
| W-F10 | Wrong branch/base | Engine assigns the branch and the base; done on another branch is refused | Engine |
| W-F11 | Detached HEAD, foreign checkouts | Done requires branch match; checkout hygiene is the agent's | Engine + Adapter |
| W-F12 | `-X theirs` dropped hunks | `rebase` message forbids it; a rebase that changes the patch is reviewed again | Adapter |
| W-F13 | Semantic conflicts | Queue gate | Queue |
| W-F14 | Migration/ADR number collisions | Ordinal lanes | Engine |
| W-F15 | Duplicate work | Claims; one task slot | Engine |
| W-F16 | Branch naming, skipped hooks | `branch_prefix`; hooks are the project's | Policy |
| W-F17 | Commit-hook friction | Project concern | Backlog |
| W-F18 | Shell state leakage | Agent runtime concern | Backlog |
| W-F19 | Leftover processes, pattern kills | Adapter process groups; agent runtime | Adapter |
| W-F20 | Budget exceeded/misreported | `diff_lines` at done; overrun decision; retry sends "trim or split" | Engine |
| W-F21 | Scope drift | Budget + review; changes outside the claims shown on the board | Engine |
| W-F22 | False-green tests | Evidence rule + review | Engine (partial) |
| W-F23 | Fixed waits, flaky tests | Project concern | Backlog |
| W-F24 | Missing evidence | Evidence required per tier | Engine |
| W-F25 | Retry loops | Every loop bounded (I6), then a decision | Engine |
| W-F26 | Review round-trips, reviewer workspace leaks | Reviewer workspace removed on every verdict and on land/cancel; I8 | Engine |
| W-F27 | Self-landing races | Workers never land | Engine |
| W-F28 | Ejections from co-queued branches | Stacked children dequeued on parent rejection; rest is the queue's | Engine + Queue |
| W-F29 | Red main blocks unrelated workers | `main_flake` decision; enqueue hold | Engine + Queue |
| W-F30 | Disk exhaustion | Workspace lifecycle | Engine + Adapter |
| W-F31 | CPU/IO admission refusals | `pressure` per pool | Engine |
| W-F32 | Shared build cache stale | Host concern | Backlog |
| W-F33 | Idle sessions holding resources | Parking (§4.2 of RFC 0003) | Engine |
| W-F34 | Heterogeneous hosts | Pool capabilities and `requires` | Engine + Policy |
| W-F35 | Test-environment footguns | Project concern | Backlog |
| W-F36 | Shared checkout touched | Every task in its own workspace from the engine | Engine + Adapter |
| W-F37 | Pager/interactive hangs | Stall watchdog bounds the damage; prevention is the agent runtime's | Engine (partial) |

## 3. Tally

| Where | Coordinator | Worker |
|---|---|---|
| Engine (alone, partial, or shared) | 36 | 28 |
| Queue only | 6 | 1 |
| Adapter only | 1 | 2 |
| Policy only | 1 | 1 |
| Backlog | 3 | 5 |
| Total | 47 | 37 |

Of the ten most expensive coordinator classes (C-F31, F24, F39, F27, F28,
F06, F01/F02, F32, F33/F45, F20/F21), the engine excludes or bounds all but
C-F28 (queue-internal) and C-F45 (shared-script edits, backlog).
