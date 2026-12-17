# RFC 0004: Runtime store, outbox and adapters

Status: spike implemented (2026-12-18)

## 1. Store

One SQLite file in WAL mode (`[runtime] db`), shared by every `orchestra`
process (CLI calls from agents, the daemon, the coordinator).

| Table | Content |
|---|---|
| `events(seq, at, admit, json)` | Append-only log of *accepted* events with their timestamp; `admit` marks the last event of a batch, after which admission ran. |
| `snapshot(seq, json)` | Latest serialized `State` and the log position it covers. |
| `outbox(id, op, task, json, status, attempts, next_at, lease_until, error)` | Every emitted effect, keyed by effect id. |
| `meta(key, value)` | Policy fingerprint and the policy JSON it was taken from. |

### 1.1 One transaction per batch

`submit(now, events)` runs inside `BEGIN IMMEDIATE`:

1. refresh the cached state (snapshot + replay of anything newer, written
   by another process);
2. `apply` each event; refused commands are reported and not logged;
3. `admit` once;
4. append accepted events, insert effects into the outbox, write a snapshot
   every `snapshot_every` events;
5. commit.

Events, their effects and the snapshot commit together or not at all.
There is no window in which an effect exists without the event that caused
it, or the reverse. A crash at any point leaves the previous consistent
state.

A batch with no accepted event is not logged: `apply` restores the clock
on a refused command, and `admit` is idempotent at a fixpoint, so it emits
nothing.

### 1.2 Replay

Recovery = load snapshot, re-`apply` logged events in order with their
logged timestamps, re-`admit` where marked. Effects re-derived during
replay are discarded (they are already in the outbox). Determinism of the
reducer (RFC 0003 §1) makes replay exact; the runtime test
`effects_run_through_adapters_and_state_survives_reopen` checks
`reopened.state() == before`.

### 1.3 Policy changes

The log since the last snapshot must replay under the policy that produced
it. `Store::open` compares the fingerprint (FNV-1a of the canonical policy
JSON) with the recorded one. On change it replays under the *recorded*
policy, snapshots, then records and continues under the new one. In-flight
tasks follow the new policy from that instant; the CLI prints the change.
No workflow versioning is needed because tasks carry data, not code.

## 2. Outbox execution

The daemon (`orchestra run`) loops: submit a `tick` every `tick_secs`, then
`drain`:

1. **Lease** runnable rows: `pending` and due, or `inflight` with an expired
   lease (the executor died mid-call). Effects of one task run strictly in
   id order: a row is runnable only if no earlier row of the same task is
   still pending, in flight or manual. Notifications carry no task and are
   never ordered.
2. **Manual**: an op with no `[handles.<op>]` entry becomes `manual` and
   waits for `orchestra ack <id> [--handle H | --fail E]`. This is the
   zero-integration mode: a person or an LLM coordinator reads `orchestra
   effects`, performs the operation with whatever tools it has, and acks.
   The engine still owns every decision.
3. **Run** the rest, up to `max_parallel` threads, through the subprocess
   driver.
4. **Settle**: success writes `done` and submits `effect_ok{effect, handle}`
   in one transaction; transient failure backs off exponentially
   (`backoff_secs · 2^attempts`); permanent failure, or transient past
   `max_attempts`, writes `failed` and submits `effect_failed`.

Delivery is at-least-once (a crash after the adapter succeeded but before
settle re-runs it). Adapters must be idempotent on `ORCHESTRA_EFFECT_ID`,
or on a natural key (the Orca adapter finds an existing worktree by branch
before creating one). The engine tolerates duplicates on its side: a second
`effect_ok` for a settled effect is a note.

## 3. Adapter protocol

| Aspect | Contract |
|---|---|
| Invocation | `cmd` from `[handles.<op>]`, cwd = config directory, `env` merged |
| Input | the effect as JSON on stdin: `{"id": N, "op": "...", ...fields}` |
| Env | `ORCHESTRA_OP`, `ORCHESTRA_EFFECT_ID` |
| Success | exit 0; stdout `{"handle": "..."}` or a bare first line = handle; empty = none |
| Transient | exit 75 (`EX_TEMPFAIL`) or timeout; retried with backoff |
| Permanent | any other exit; last 5 stderr lines become the error |
| Isolation | own process group; on timeout the whole group is killed (no orphans) |

The same contract as Git hooks, Terraform providers and Pull Forge
plugins: any language, crash-isolated.

## 4. Ingress from agents and queues

Agents report through the CLI with `ORCHESTRA_SESSION` set (the adapter
puts it into the start prompt):

```
orchestra report done --branch B --head SHA [--base SHA] [--diff-lines N]
                      [--evidence PATH]... [--ordinal lane=N] [--dirty]
orchestra report ask "question"
orchestra report verdict pass|return|block "text" --head SHA
orchestra report heartbeat | exited
```

The merge queue reports through `orchestra queue landed|rejected|flake` or
raw JSONL into `orchestra event` (the Pull Forge plugin does the latter).

The coordinator works through `add`, `answer`, `approve`, `resolve`,
`cancel`, `hold`, `release`, reads `status` / `board`, and never needs to
remember state: the board file (`[runtime] board`) is rewritten after every
change.

## 5. Shipped adapters

| Path | Ops | Notes |
|---|---|---|
| `adapters/orca/orchestra-orca.sh` | create/remove_workspace, start_session, send_message, stop_session, notify | Orca worktrees and agent terminals; renders structured messages to text; checkpoint = ask the agent to commit WIP, grace period, close. |
| `adapters/pullforge/orchestra-pf.sh` | enqueue, dequeue | `pf enqueue/dequeue` locally or over ssh; ssh failure = transient. |
| `adapters/pullforge/pf-plugin.sh` | (ingress) | pf `batch.landed`, `pr.conflict`, `pr.ci_failed`, `flaky.main_flake` → orchestra events; heads read from the branch ref. |

Anything else (tmux + git worktree, a GitHub merge queue, Slack for
`notify`) is another script with the same contract.
