# RFC 0002: Task state machine and scheduling

Status: spike implemented (2026-12-18)

## 1. Records

- **Task**: a `TaskSpec` (key, tier, kind, priority, budget, claims, lanes,
  `after`, `stacked_on`, `human_gate`, profile, branch, `requires`) plus
  runtime fields: phase, worker/reviewer session, workspace(s), reported
  head/base/ordinals, `enqueued_head`, effort counters (`attempt`,
  `returns`, `rejections`, `review_attempt`, `report_fixes`), `resume`
  (the structured message the next session start or wake delivers).
- **Session**: one agent process bound to exactly one task slot (worker or
  reviewer) in one pool, state `Starting | Busy | Idle`, with `since` and
  `nudged` for the watchdog.
- **Decision**: an open question to the coordinator (`question`,
  `escalation`, `budget_exceeded`, `cost_exceeded`, `landed_other`,
  `human_gate`, `main_flake`, `leak`, `queue_silent`). At most one open
  decision per (task, kind).
- **Hold**: named, first-class stop of admission in a pool (or everywhere)
  and optionally of merge-queue admission.

## 2. Phases

```
            add
             |
             v
  +------> Queued --admit--> Provisioning --ws ok--> Starting --session ok--> Running
  |          ^                                                              |  |  |
  | rework   |  lost (attempt < max) / park / retry                         |  |  ask
  | (return, +--------------------------------------------------------------+  |  v
  |  fix_report,                                                               |  WaitingAnswer
  |  rebase, renumber,                                         done (valid)    |  (session idle)
  |  rejected)                                                                 v
  |                                          tier needs review? -- yes --> ReviewQueued --admit--> InReview
  |                                                  | no                                          |
  |                                                  v                         pass (bound to head) |
  +--------------------------------------------- Approved <-------------------------------------- +
                                                     |  human_gate?  --> AwaitingHuman --approve--+
                                                     |  holds, lanes, stacked parent, base check
                                                     v
                                                  Enqueued --landed(head = enqueued_head)--> Landed
                                                     |
                                                     +--rejected--> rework (rebase / rejected)

  any non-terminal --bound exceeded / block / budget / dependency cancelled--> Escalated
  Escalated --resolve retry--> back to the stage it left (fresh effort budget)
  Escalated --resolve accept--> past the gate (budget, review block), or Landed (landed_other)
  any non-terminal --cancel--> Cancelled
  any non-terminal but Escalated --revise--> back to its worker (§4.1)
```

`Landed` and `Cancelled` are terminal. Every transition goes through
`State::set_phase`, which maintains the per-phase ordered index.

## 3. Done is a claim, not a fact

A `done` report carries branch, head, base, diff size, changed files,
evidence paths, lane ordinals, a dirty flag and a summary, and whether its
patch is the one reported before (`same_patch`, set by git, RFC 0004 §2.3).
The engine refuses it with a structured `fix_report` message when:

- the workspace is dirty;
- the head is missing or the branch is not the task's branch;
- the tier requires evidence (`engine.evidence_tiers`) and none is attached;
- it changes a file that another live, unrelated task claims.

The last two, and the budget below, do not apply to a patch that already
passed review. Changed files outside the task's own claims that nobody else
claims are allowed and shown in `status` and on the board.

Refusals count against `max_report_fixes`. A valid report over
`budget_lines * budget_overrun_pct` opens a `budget_exceeded` decision
instead of slipping through review.

Only signals from the task's *current* session count: a `done`, `ask` or
`verdict` from a replaced session is a stale note, never a transition.

## 4. Approvals are bound to a patch

The reviewer workspace is created at the reported head. A verdict may name
the head it reviewed; a verdict for another head is stale. A `return`
increments `returns` and sends the findings as rework; a `block` escalates.
A `pass` for the current head approves.

A review pass and a person's approval hold for the reported patch, whatever
the reason for the rework. The next `done` keeps both if it names the same
head or `same_patch` is set: a clean rebase, or a renumber that changed only
the number. Any other `done` clears both, so a fix for failed checks or a
resolved conflict is reviewed, and approved by a person, again. Findings
(`return`) clear the pass at once. `approve` needs reported work to approve:
it is refused while a worker is on the task.

### 4.1 Revision

`revise <task> <what changed>` tells the engine that the brief changed while
the task is under way. The worker reads the brief files from disk; the engine
carries only the text, in a `revised` message. `review_passed` and
`human_approved` are cleared, so the next `done` is reviewed, and approved,
again even if it names the same head.

| Task is | Effect |
|---|---|
| `Running` | The busy session gets the message and keeps working. A `done` or `ask` that arrives before the message is confirmed delivered was written without it: noted, not applied |
| `ReviewQueued`, `InReview`, `Approved`, `AwaitingHuman`, `Enqueued`, `WaitingAnswer` | Rework with the message. A running review stops; an enqueued task leaves the queue with everything stacked on it |
| `Starting` | The start in flight carries the old message: that session is stopped and another one started |
| `Queued`, `Provisioning` | The next session start carries the message |
| `Escalated` | Refused: resolve the decision first |
| `Landed`, `Cancelled`, unknown | Refused: a change is a new task |

An open `question`, `human_gate` or `queue_silent` decision of the task
closes, and its lanes are released.

Until an accepted `done`, the revision stays with the task, apart from
`resume`, and the texts of several revisions join. Every message to the worker
in that time, whether a wake, a restart or the revision itself, is `revised`
with all of them and, as `also`, the instruction not reported on yet (findings,
an answer, a rebase, a refused report, a restart reason). A later message
therefore never replaces the revision, nor the revision it, and a lost session
or a failed send loses neither. A live session may read a text twice.

A revision is a coordinator's decision: `attempt`, `returns`, `rejections`,
`review_attempt` and `report_fixes` start over (I6). It grants no budget:
spending still counts from the last decision that did, and an accepted diff
budget stays as it was.

## 5. Admission

`admit` runs once per batch of same-instant events (`run` drains its
inbox, then admits), in this order:

1. **Reviews first**: they unblock finished work and are short.
2. **Queued tasks in priority order**, key `(rank, Reverse(level), created, ix)`:
   - `rank`: the index of the task's priority in `engine.priorities`;
   - `level`: length of the longest chain of tasks that wait on this one
     (`after` and `stacked_on` edges). Highest level first is Hu's rule,
     which puts the critical path ahead of leaves (RFC 0003 §3.4);
   - `created`, `ix`: FIFO tie-break, total order.

A queued task is admissible when:

- every `after` dependency is `Landed`, and a stacked parent has reported a
  head;
- its claims do not overlap any claim held by another live task, unless the
  two are stacked on each other (claims overlap when equal or one is a path
  prefix of the other on a `/` boundary);
- its pool has an active slot, its provider has a slot and is not in
  rate-limit cooldown, the pool is not held or under pressure, and a fresh
  session fits `max_sessions`.

When `max_sessions` is full but `max_active` is not, admission **parks** the
longest-idle worker session idle past `park_idle_after_secs`: it is stopped
(with a checkpoint request), the task keeps its workspace, and the next
start resumes there. Idle sessions waiting on answers therefore cannot
starve admission, and RAM held by idle agents is bounded by policy.

Rework for a task whose worker is idle **wakes** that session through
admission, consuming an active slot like a fresh start; without a slot the
task waits in `Queued`. This is what keeps I2 true under returns.

## 6. Merge-queue admission (`progress`)

Runs after every event; needs no capacity. An `Approved` task is enqueued
when:

- no hold with `enqueue = true` is active;
- its human gate is passed (else `AwaitingHuman` with a decision);
- a stacked parent is `Enqueued` or `Landed` and the reported base equals
  the parent's current head (else `rebase` rework);
- every lane it is in has room (`max_enqueued`), and for ordinal lanes it
  becomes the lane's single holder. If its reported ordinal differs from
  the lane's `next`, it gets a `renumber` rework and keeps the holder role,
  so exactly one task renumbers at a time: M tasks in a lane cost M−1
  renumbers, never O(M²).

`Enqueue` carries the head, recorded as `enqueued_head`. With
`stop_worker_on_enqueue` the worker session stops at this point, not at
approval: a stale base or ordinal discovered at enqueue is rework for the
same idle session, never a restart. `rejected` for another head is stale.
`landed` for another head means that main holds a commit nobody approved:
the task escalates with `landed_other` and does not count as landed until a
person accepts it.

A task that leaves the queue without landing (rejected, cancelled,
escalated, requeued) takes every enqueued descendant of its stack with it:
they would land on a base that is not going in. A rejection then sends
`rebase` (conflict) or `rejected` (checks, other) as rework. A main-branch
flake opens a `main_flake` decision and charges no task.

## 7. Watchdog (`tick`)

- A `Busy` session silent for `stall_secs` gets a `nudge`; silent for
  another `stall_secs` it is lost. `Idle` sessions are never nudged: a
  session that finished its turn and waits is not a failure.
- `exited` from an idle session just removes it (the task keeps its
  phase); from a busy one it is a lost attempt.
- A lost worker increments `attempt`, moves to the profile's `escalate_to`
  if capable, and restarts from `Queued` with a `resume` message; at
  `max_attempts` it escalates. A question waiting for an answer stays
  parked.
- An `Enqueued` task silent for `queue_silent_secs` opens a `queue_silent`
  decision.

### 7.1 Cost

`usage` reports what has been spent so far in a session's workspace, in
cents. The highest value per workspace counts, so repeats and late reports do
no harm, and a restarted worker catches up on what its predecessor spent
last. When a task at work (`Running`, `InReview`) has spent more than
`budget_cents` (task, else `engine.budget_cents`; 0 = no limit) since its last
decision, its sessions stop and `cost_exceeded` opens. `accept` and `retry`
both grant the same amount again and return to the stage it left.

### 7.2 Counters

The state counts seconds per phase for each task, and sessions, losses,
returns, rejections, landings and cents per profile. `orchestra stats` reads
them. It also counts how long a task was `Enqueued` before its `enqueue` was
confirmed: where a person merges by hand that is a wait for a person, with a
queue adapter it is seconds. They are part of the state, not computed from the log, which is never
replayed (RFC 0004 §1.2).

## 8. Decisions and resolutions

| Resolution | Effect |
|---|---|
| `retry [profile]` | Back to the stage the task left, all effort counters reset |
| `accept` | Budget accepted (continue to review), review block overridden, more money granted, or the other landed commit taken as the task's result |
| `cancel` | Terminal; releases sessions, workspaces, lanes; dependents escalate |
| `dismiss` | Informational decisions only (`main_flake`, `leak`, `queue_silent`) |

A task whose dependency is cancelled can only be cancelled: retry and
accept are refused, because the task could never start or land.

## 9. Adoption

`adopt` takes over tasks already in flight under another process (a
hand-run coordinator). Each record is a `TaskSpec` plus the phase reached
(`running`, `waiting_answer`, `review`, `approved`, `enqueued`) and what
exists of it: workspace, live worker/reviewer handles, head, base,
ordinals, the open question. The batch is validated as a whole on a copy
of the state (shape, dependencies landed for started tasks, stacked parent
enqueued for an enqueued child, claim overlaps, lane occupancy) and either
replaces the state or is refused with nothing changed. Adopted sessions
count toward pool limits; admission simply waits while a pool is over its
limit. From then on the engine treats adopted tasks like any other: an
approved child of an enqueued parent with a stale base gets a `rebase` for
its idle worker, and so on. Enqueued tasks keep hand-assigned ordinals and
therefore may not be in an ordinal lane.
