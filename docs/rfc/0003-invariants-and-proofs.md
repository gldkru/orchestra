# RFC 0003: Invariants, scheduling proofs and the simulator

Status: spike implemented (2026-12-18)

The engine is trusted only as far as it is checked. Three layers, each
executable:

1. **Safety**: ten invariants checked after *every* step of every
   simulated run (`invariants::check`).
2. **Exactness and optimality**: in fault-free worlds with fixed durations
   the simulated makespan must equal an independently computed value, or an
   exhaustive optimum, or meet a published bound (`tests/analytic.rs`).
3. **Fault statistics and liveness**: under injected faults every task
   terminates, and fault counts match their exact probability laws within
   4σ (`tests/stochastic.rs`).

Plus **golden traces** that pin behavior bit for bit (`tests/golden.rs`).

## 1. Model

A run is a sequence of batches. Batch *k* is the set of events with the
same timestamp `t_k` (`t_1 < t_2 < …`). The engine applies each event
(`apply`), then admits once (`admit`). The world (fake runtime, merge
queue, coordinator) reacts to effects by scheduling future events. Time is
integer seconds; the engine never reads a clock. Given the seed, a run is a
pure function of (config, tasks, behavior), hence deterministic
(`same_seed_same_trace`).

## 2. Safety invariants

Checked on the state after every batch, for every seed, in every test that
uses `run_with(…, check = true)` and in `orchestra sim` unless `--bench`.

| Id | Statement | Failure it excludes |
|---|---|---|
| I1 | Claims of distinct live tasks that hold claims do not overlap, unless one is stacked on the other. | overlapping footprints, duplicate work (C-F08, C-F09, W-F15) |
| I2 | Per pool: sessions ≤ `max_sessions`, busy+starting ≤ `max_active`; per provider: active ≤ `max_active`. | oversubscription, idle RAM (C-F01, C-F02, C-F39, W-F33) |
| I3 | A task of a tier with review is past review (Approved…Landed) only with `review_passed`; an enqueued head is the reported one. `review_passed` never outlives its patch (protocol tests). | landing unreviewed work (C-F20, C-F22) |
| I4 | Running/Enqueued/Landed only after all `after` deps Landed; a stacked child is Enqueued only after its parent is Enqueued/Landed, Landed only after it Landed. | wrong order, wrong base (C-F07, W-F10) |
| I5 | Each lane has ≤ `max_enqueued` tasks enqueued; in an ordinal lane the enqueued task is the holder and carries the lane's next ordinal. | migration collisions (C-F27, W-F14) |
| I6 | `attempt ≤ max_attempts`, `returns ≤ max_returns+1`, `rejections ≤ max_rejections+1`, `report_fixes ≤ max_report_fixes+1` between two decisions. | retry loops (W-F25, C-F20) |
| I7 | Every session is referenced by exactly the task slot it serves; a busy worker belongs to a working phase. | duplicate dispatch, orphan sessions (C-F09, C-F15) |
| I8 | Phase shape: working phases have a worker, InReview a reviewer, Enqueued an `enqueued_head`, terminal phases hold nothing. | leaks (C-F38, W-F26) |
| I9 | A human-gated task is Enqueued/Landed only after `approve` of the same patch. | gate bypass (C-F12) |
| I10 | Every wait on a person (Escalated, WaitingAnswer, AwaitingHuman) has an open decision. | silent blocked tasks (C-F19) |

The `+1` in I6 is the step that *detects* the overflow and escalates in the
same reducer step; it never survives into a state where work continues.

**Liveness** (checked at the horizon): every task is Landed or Cancelled.
With the simulated coordinator resolving decisions in bounded time, the
bounds of I6 make every task's path finite: each loop (lost session,
return, rejection, refused report) consumes a bounded counter, and only a
coordinator decision resets it.

## 3. Exactness in fault-free worlds

Fixed durations: work `w`, review `r`, merge queue `q`, rework `r'`. No
faults, `stall_secs` beyond the horizon.

### 3.1 T1: independent tasks fill capacity in waves

N independent tasks, `c` active slots, no review. Batching ensures all
`c` slots refill in the same instant the previous wave reports, so tasks
run in ⌈N/c⌉ waves and the last lands one queue latency later:

  makespan = ⌈N/c⌉ · w + q.

Any gap (a slot left idle for one tick, C-F01) breaks equality. Checked for
several (N, c).

### 3.2 T2: review stage equals an FCFS multi-server queue

c workers, `r_c` reviewers. Arrivals to review are deterministic:
task *i* arrives at a_i = (⌊i/c⌋ + 1)·w. Reviews are served FCFS by `r_c`
identical servers, so with a min-heap of server-free times

  s_i = max(a_i, min free),  done_i = s_i + r,  land_i = done_i + q,

and makespan = max land_i, mean lead time = Σ land_i / N. The test computes
this recurrence independently and requires **exact** equality of both.
This pins "reviews first" admission and the absence of review starvation.

### 3.3 T3: unbounded capacity follows the critical path

Random DAG, capacity ≥ N. A dependent starts the instant its last
dependency lands, so makespan = (w + q) · L, where L is the number of tasks
on the longest chain. Checked on random DAGs.

### 3.4 Hu: highest-level-first is optimal on in-forests

Unit tasks (`w` each, `q = 0`), precedence an in-forest (each task has at
most one successor), `m` machines. Hu (1961) proved list scheduling by
highest level first is optimal. The engine's priority key contains
`Reverse(level)` where level is the longest chain of waiters. The test
computes the true optimum by exhaustive search over completed-sets (BFS,
n ≤ 12, 150 random forests, m ∈ {2,3,4}) and requires **equality**. A
FIFO key fails this test (this is the "critical path handled serially"
failure, C-F06).

### 3.5 Graham: any DAG is within (2 − 1/m) of optimal

For arbitrary DAGs no polynomial list rule is optimal, but every list
schedule satisfies T ≤ (2 − 1/m) · OPT (Graham 1966). Checked as
m·T ≤ (2m − 1)·OPT against the exhaustive optimum on random DAGs. This
holds only if the engine never idles a slot while a ready task exists, so
it doubles as a work-conservation test.

### 3.6 T5: ordinal lanes serialize with one renumber each

M tasks in one ordinal lane, all done at `w` with the same stale ordinal.
The first enqueues and holds the lane; each later one becomes holder only
after the previous lands, renumbers once (`r'`), then enqueues:

  makespan = w + q + (M − 1)(r' + q),  renumbers = M − 1,

and landed ordinals are exactly next, next+1, …, next+M−1. A naive policy
(everyone enqueues, losers renumber) costs O(M²) renumbers and was the
cause of an 11-branch ejection (C-F27).

## 4. Fault statistics

### 4.1 Restart budget: truncated geometric law

Each session is lost with probability p, independently; `k = max_attempts`
sessions are allowed. Sessions per task S = min(G, k) with
G ~ Geometric(1 − p), so

  P(S = j) = p^(j−1)(1 − p) for j < k,  P(S = k) = p^(k−1),
  P(escalate) = p^k.

With N = 2000, p = 0.3, k = 3: the number of escalations and the number of
worker starts must each fall within 4σ of N·p^k and N·E[S]
(σ from the binomial and from Var[S]). False alarm rate at 4σ is about
6·10⁻⁵ per assertion; the seed is fixed, so the test is deterministic.
This verifies that restarts are counted exactly once per lost session: a
double count or a missed count shifts the mean by ≫ 4σ.

### 4.2 Parking restores throughput

Every task asks one question; the coordinator answers after 20 000 s. Pool:
2 slots, 2 sessions. Without parking, the two idle askers hold both
sessions and the pool stops. With parking the test requires strictly
smaller makespan and full completion. Excludes "38 idle sessions hold
8.7 GiB while work waits" (C-F01/F02, W-F33).

### 4.3 Chaos: all faults at once

`presets::chaos`: session exits and stalls (with revival), questions, dirty
reports, budget overruns, review returns and blocks, merge conflicts,
failed checks, rebases that change the patch, adapter effect failures, provider rate limits, idle exits,
main flakes, duplicate and stale deliveries, ordinal lanes, stacked
chains, DAG edges, human gates. 40 seeds × 60 tasks: every step satisfies
I1–I10 and every task terminates.

## 5. Golden traces

`tests/golden/*.json` stores the full metrics of three seeded runs
(`chaos-120-s7`, `steady-60-s1`, `dag-200-s3`) including `trace`, an FNV-1a
hash over every emitted effect in order. Any behavior change, even one
that keeps all invariants, changes the trace. Policy: a golden diff is
reviewed like code; bless with `ORCHESTRA_BLESS=1 cargo test -p
orchestra-core --test golden` and state in the commit why the trace moved.

## 6. Bugs the simulator found (kept as regression tests)

| Found by | Defect | Fix |
|---|---|---|
| chaos, I2 | Review returns woke idle sessions past `max_active`. | Rework goes through admission (`rework` → Queued; `admit` wakes). |
| chaos, I6 | Returns exceeded the bound after a coordinator retry. | `retry` grants a fresh effort budget explicitly. |
| `sim -n 1000`, liveness | A stacked child retried after its parent was cancelled waited forever. | Retry/accept refused when a dependency is cancelled; `add_tasks` refuses cancelled deps (`a_cancelled_dependency_leaves_only_cancel`). |

## 7. Using the simulator on a new policy

```
orchestra sim --policy orchestra.toml --tasks backlog.toml \
              --behavior behavior.toml --seeds 1..50
```

Runs the real policy against the fake world with invariants on. The summary
reports makespan, lead time p95, restarts, returns, rejections, renumbers and
session utilization; `--json` emits one metrics object per seed. A policy
change that violates an invariant or strands a task fails with the seed and
a description of every stuck task and what it waits on.

### 7.1 Numbers of real runs

```
orchestra --json stats > stats.json
orchestra sim --policy orchestra.toml --tasks backlog.toml --stats stats.json
```

`sim::calibrate` is a pure function: it starts from the behavior of the
scenario and replaces only the keys below. Precedence, key by key:
`--behavior`, then `--stats`, then the scenario. (Without `--stats` a
behavior file replaces the whole behavior, as before.) stderr lists every
group of keys as taken or kept, with the reason.

A group is taken only with **20 samples** of its own: below that the
standard error of a rate exceeds 11 points (√(¼/20)), and one event moves
it by 50 permille or more.

The simulated policy need not be the one that ran (no review, another
reviewer, a named scenario), so roles come from the counters first. A profile
with a return, rejection or landing worked. One without them reviewed, unless
the policy's routing (default, rules and `escalate_to` from those) can give
it work and `[review]` does not name it. If `InReview` time was recorded and
no profile is left as reviewer, `work_secs` (with its group), `review_secs`
and `p_return` are kept.

| Keys | Estimate | Samples |
|---|---|---|
| `work_secs`, `work_jitter_secs`, `rework_secs` | `Running` / work stays | work stays: max(worker sessions, landed + returned + rejected + lost) |
| `review_secs` | `InReview` / reviewer sessions | reviewer sessions |
| `queue_secs` | (`Enqueued` − `handover_secs`) / merge attempts | landed + rejected |
| `p_exit` | lost / (work stays + reviewer sessions) | that sum |
| `p_return` | returned / verdicts | reviewer sessions not lost |
| `p_checks` | rejected / merge attempts | landed + rejected |

The loss rate is per stay, not per session, because the simulator draws a
loss at every stay of a session.

What the counters cannot tell apart, and what is done about it:

- **First work and rework** share `Running`: both get the mean. The
  scenario's jitter is kept (at most twice the mean) and centred on it. A
  `work_jitter_secs` from `--behavior` takes its place before the centring,
  so it does not move the mean, unless it is more than twice the mean (it
  stands, and stderr says so) or the file sets `work_secs` too (both stand).
- **Exit, stall, failed start, rate limit** are all `lost`: the rate goes to
  `p_exit`; `p_stall`, `p_effect_fail` and `p_rate_limit` become 0, or
  losses would count twice. This also drops the simulator's other failed
  effects (workspace, enqueue).
- **Conflicts and failed checks** are all `rejected`: the rate goes to
  `p_checks`, `p_conflict` becomes 0. A failed check always needs a new
  review, so the error is on the slow side.
- **Workers and reviewers on one profile** cannot be separated: work and
  review durations and `p_return` are kept. This is seen when `[review]` names
  the profile, or when no other profile reviewed. A profile outside `[review]`
  that did both, next to one that only reviewed, is indistinguishable from a
  worker.
- **Stays** are not counted. Questions, report fixes, renumbers, rebases
  before the queue and tasks dequeued with their parent add stays that no
  counter shows, so durations lean long. Open stays are included up to the
  time of `stats`.
- **`Enqueued`** includes the wait until `enqueue` is confirmed, which with a
  merge by hand is the wait for a person (RFC 0002 §7.2). `stats` reports it
  as `handover_secs`, and it is subtracted: it is not queue latency. If
  nothing is left, `queue_secs` is kept. Statistics without the field have
  nothing subtracted, and the note says merges by hand may be included.

Every other key (questions, blocks, dirty reports, coordinator time, …) has
no counter and keeps the scenario's value.
