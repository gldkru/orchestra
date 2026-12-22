# RFC 0004: Runtime store, outbox and adapters

Status: spike implemented (2026-12-18)

## 1. Store

One SQLite file in WAL mode (`[runtime] db`), shared by every `orchestra`
process (CLI calls from agents, `orchestra run`, the coordinator).

| Table | Content |
|---|---|
| `snapshot(seq, json)` | The current `State` and the last event it covers. |
| `events(seq, at, admit, json)` | Log of *accepted* events with their timestamp, for audit, compacted from the old end (§1.4); `admit` marks the last event of a batch, after which admission ran. |
| `outbox(id, op, task, json, status, attempts, next_at, lease_until, error, settled)` | Emitted effects, keyed by effect id; `settled` is the last event before the effect became `done` or `failed`. |
| `meta(key, value)` | The recorded policy (JSON) and its fingerprint, what `run` has already reported, the format number (§6.1). |

### 1.1 One transaction per batch

`submit(now, events)` runs inside `BEGIN IMMEDIATE`:

1. load the state again if another process has changed it;
2. `apply` each event; refused commands are reported and not logged;
3. `admit` once, if an event was accepted;
4. append accepted events, insert effects into the outbox, write the state,
   compact the log if it is due (§1.4);
5. commit.

Events, their effects and the state commit together or not at all.
There is no window in which an effect exists without the event that caused
it, or the reverse. A crash at any point leaves the previous consistent
state.

A batch with no accepted event is not logged and not admitted: `apply`
restores the clock on a refused command, and a policy that changed in
between applies from the next accepted event, whose batch also writes the
state.

### 1.2 No replay

The log is never replayed. The rules that decided an event may have changed
since, with the policy or with a new version of orchestra, and a replay would
then decide it differently: a landed task could come back as an open one.
Writing the state with every batch costs one serialization, which is nothing
at the rate at which agents report. What a new version must keep readable is
the serialized `State`: added fields need a serde default. What an old version
must not write any more is marked by the format number (§6.1).

Up to 0.1 the state was written every 256 events. A database with a log
ahead of its state is refused, with the way to upgrade it.

### 1.3 Policy changes

A changed policy (FNV-1a fingerprint of its JSON) applies to in-flight tasks
from the next event on. No workflow versioning is needed because tasks carry
data, not code.

The database records the policy that decides, and one process at a time may
switch it:

- While a `run` holds the project's lock (§2.1), only that `run` records a
  policy: when it starts, and when it reloads an edited config. A CLI call
  that changes state and has another fingerprint decides under the recorded
  policy. It is never refused for the difference: a worker's report must not
  be lost because somebody is editing the config.
- Without an active `run`, a CLI call that changes state records its own
  policy and prints the change.
- Reads (`status`, `board`, `stats`, `effects`) record nothing.

The choice is made inside the batch's transaction. Only the engine policy is
recorded: `[runtime]`, `[repo]` and the adapters of a CLI call come from the
file it read, so that file must still parse. If the recorded JSON was written
by an orchestra whose policy this one cannot read, the call uses its own
policy, says so and records nothing.

### 1.4 Compaction

Nothing reads the log back (§1.2), so it is kept only as long as it is useful
for an audit: `[runtime] keep_events` (default 20000, 0 = keep all). A batch
that leaves the log more than a tenth over the limit deletes, in its own
transaction,

- the oldest events, down to the limit. The newest always stays: a process
  notices another's batch by `MAX(seq)` (§1.1), so `seq` is never reused;
- the `done` and `failed` outbox rows of effects settled before the newest
  deleted event.

An unsettled row is never deleted, nor a settled one while a later effect of
the same task is unsettled: it waits behind that one (§2), and the history of
a stuck task stays whole. Rows settled by 0.2.0, which did not record
`settled`, count as older than any event.

There is no `VACUUM`: the file does not shrink, SQLite reuses the free pages.
`orchestra effects --all` lists only the rows still there.

## 2. Outbox execution

`orchestra run` loops: submit a `tick` every `tick_secs`, then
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

### 2.1 `run` ends when somebody is needed

`orchestra run` is a foreground command of the agent in charge, not a
service. After a round with nothing to do it returns if

- a decision or a manual effect is open that no `run` has reported (the
  newest reported ids are kept in `meta.told`), or
- nothing can move alone: no active session, no effect under way, nothing in
  the merge queue, no cooldown, no work held back by `pressure` (only the
  polls of `run` see the host recover).

It prints each open item with the command that settles it. A decision that
waits for a person does not end the next `run` again. A file lock beside the
database allows one `run` per project and goes with the process, so a killed
`run` leaves nothing behind. Taking the lock and testing it both happen
inside a write transaction (§1.1), so a test never makes a starting `run`
fail. SIGINT and SIGTERM end `run` after the round in progress. A replaced
binary does not end it: `run` goes on as the new version (§6.2).

After each drain it runs every due `[[polls]]` command (`every_secs`,
default 30): for systems that do not push results. A failed poll is logged
and repeated. Polls run one at a time and hold up the loop, so
`timeout_secs` defaults to 60. An edited config applies once two rounds saw
the same text; a broken one is logged and the running config stays. Until
then the old policy decides everywhere (§1.3). `[runtime] db` is the one
setting a running `run` does not reload.

### 2.2 Project layout

`.orchestra/` holds `orchestra.toml`, `state.db`, `BOARD.md` and briefs, and
ignores itself in git. Without `--config` the nearest `.orchestra/` upwards
counts, else that of the main checkout of the current git worktree: agents
report from their workspaces without knowing where the project is.

### 2.3 Git checks (`[repo]`)

`report done` is refused in the worker's own shell, before the engine sees
it, if the workspace has uncommitted files, the head is unknown, is not the
branch tip, or adds nothing to its base. The full head, base and diff size
come from git, not from the report, and so do the changed files (checked
against claims, RFC 0002 §3).

A report after rework also learns whether its patch is the one reported
before (`same_patch`): the diffs of both heads against their bases are
equal without blob ids and line positions. A lane ordinal counts as equal to
the one it replaces. Context lines count, so a rebase over a neighbouring
change is a new patch. When in doubt the answer is no, and the work is
reviewed again. Without `[repo]` it is always no.

`check` is a quick command of the project (`["cargo", "check"]`). It runs in
the worker's workspace and shell, on the reported commit, after the checks
above. If it fails or changes files, the report is refused there: no reviewer
starts for work that does not build, and no counter moves.

`fetch` names a remote with branches of
other machines; `publish` is where the merge queue reads branches: the
approved commit is pushed there before `enqueue`. A queue branch that moved
past it is left alone, for the queue to refuse.

## 3. Adapter protocol

| Aspect | Contract |
|---|---|
| Invocation | `cmd` from `[handles.<op>]`, cwd = the project, `[env]` and `env` merged |
| Input | the effect as JSON on stdin: `{"id": N, "op": "...", ...fields}` |
| Env | `ORCHESTRA_OP`, `ORCHESTRA_EFFECT_ID`, `ORCHESTRA_CONFIG`, `ORCHESTRA_BIN`, `ORCHESTRA_BASE_REF` |
| Success | exit 0; stdout `{"handle": "..."}` or a bare first line = handle; empty = none |
| Transient | exit 75 (`EX_TEMPFAIL`) or timeout; retried with backoff |
| Permanent | any other exit; last 5 stderr lines become the error |
| Isolation | own process group; on timeout the whole group is killed (no orphans) |

The same contract as Git hooks, Terraform providers and Locktender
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
raw JSONL into `orchestra event` (the Locktender adapter does the latter,
§5.1).

The coordinator works through `add`, `revise`, `answer`, `approve`, `resolve`,
`cancel`, `hold`, `release`, reads `status` / `board`, and never needs to
remember state: the board file (`[runtime] board`) is rewritten after every
change.

## 5. Shipped adapters

| Path | Ops | Notes |
|---|---|---|
| `orchestra adapter orca` | create/remove_workspace, start_session, send_message, stop_session | Worktrees and agent terminals on this machine. A launch carries an operation id stored before the call, so a retry returns the same terminal. Reviewers get their own checkout of the reported commit. A stop with `checkpoint` commits what is left as `wip: checkpoint`. |
| same, `sync` (a `[[polls]]` entry) | (ingress) | Agent mid-turn → `heartbeat`, terminal gone → `exited`. An agent that ended its turn without a report gets no heartbeat and is nudged. |
| `orchestra adapter locktender` | enqueue, dequeue | `locktender enqueue/dequeue` locally or over ssh; ssh failure = transient. |
| same, `sync` (a `[[polls]]` entry) | (ingress) | Ticket state → `landed`, `rejected` (§5.1). |
| same, `plugin` | (ingress) | Locktender `flaky.main_flake` → `main_flake`; other events are ignored. |
| `orchestra adapter omp sync` (a `[[polls]]` entry) | (ingress) | Session files of `omp` agents on this machine, subagents included: cost → `usage`; a session whose last answer is a 429 → `rate_limited`. |
| `orchestra adapter host sync` (a `[[polls]]` entry) | (ingress) | Free memory, free disk and load of this Linux machine → `pressure` for `HOST_POOLS`, only when it changes. |

Anything else (tmux + git worktree, a GitHub merge queue, Slack for
`notify`) is another script with the same contract.

### 5.1 Locktender results are reconciled, not pushed

Locktender delivers a plugin event once; a failed delivery is gone. Its
`pr.conflict` also fires for open branches that were never ejected. So
results are read from `locktender status --json` (`branch_tickets`), and a
failed pass is repaired by the next one.

The adapter enqueues with `--head H` (Locktender newer than 0.2.0; H must be
a full SHA), so the queue lands H or nothing: a branch pushed to after
approval is rejected as `head_moved: …`, which returns the task to its
worker and then to review.

A ticket keeps its last verdict until the branch is enqueued again, possibly
at the same head. `sync` therefore reads in this order:

1. `orchestra status`: the task is `Enqueued` at head H;
2. `orchestra effects`: no `enqueue` of the task is unsettled, so H has
   reached the queue;
3. `locktender status`: the ticket is about H, or about a later enqueue, in
   which case the engine drops a rejection naming H as stale.

Limit: `status` lists the 30 most recently
updated tickets, so a result can be missed if more than 30 newer ones arrive
between two passes; `queue_silent` then opens a decision.

## 6. Upgrades

To upgrade, replace the binary (write the new file beside it, then rename it
into place). Nothing is stopped for it:

- agents live in their own terminals and call the binary by path, so their
  next report is written by the new version;
- an active `run` becomes the new version by itself (§6.2), and whoever waits
  for it to return does not notice.

This holds from the first version with a format number on. A `run` of 0.2 knows
nothing of it and would write back a state without the fields it does not know:
stop it, replace the binary, start `run` again. The agents work on meanwhile.

**Downgrades are refused.** Once a version has written format N, a binary with
a lower number does not write there (§6.1), and `run` does not become one.
There is no way back but a copy of the database from before. Versions with the
same number can replace each other in both directions.

### 6.1 The format number

`FORMAT` in the store counts the changes after which an older binary would lose
or misread something: in the serialized `State`, in the policy in `meta`, in
the effects in the outbox, in the tables. `meta.format` holds the number of the
newest version that has written, `meta.format_version` the build that raised
it, as `orchestra --version` names it: with the commit, because all builds
between two releases share a version. Without a number the database is older
than any.

- The number is recorded in the transaction of the first write, or of the
  change to the tables. A read records nothing.
- Every write transaction, on taking its lock, compares the number before it
  reads anything else, and ends there if the number is higher than its own. The
  database may have changed hands since it was opened.
- Opening compares too, before the tables are touched, so reads are refused the
  same way. The message names the build that is needed and the one that refuses.

A test holds a sample of everything stored, with every field and variant, next
to the number. It fails when the sample changes and the number does not. It
cannot see a new meaning of an old field; that is for the author to notice.

### 6.2 `run` becomes the new version

Between two rounds, when no effect or poll is under way, `run` compares the
file at the path it was started from with the one it is executing. The path is
settled at start (afterwards the system names a deleted file), and a symlink is
followed anew each time. Another file counts once two rounds saw the same one:
it may be half copied.

1. **Ask.** `run` starts the new binary with its own arguments and
   `--accept <db>`. It reads the config, checks the number, decodes the state,
   writes nothing and prints `orchestra <version>`. Anything else is a no, also
   from a binary that does not know the option. After a no `run` says so once,
   stays on the old version and asks again when the binary or the config
   changes. A config that names another database is a no as well: `run` does not
   change databases (§2.1).
2. **`exec`.** The process becomes the new binary: same pid, arguments, stdout
   and stderr. One line on stderr names both versions. The run lock belongs to
   the open file, which is handed on in `ORCHESTRA_RUN_LOCK`
   (`<pid>:<descriptor>`), so the lock is never free in between. If `exec`
   fails, the old version works on.

Stop signals are blocked from the last look at them until the new version
handles them. One that came before wins over the upgrade; a later one ends the
new version after its first round at most.

A higher number in the database is a reason to do both at once, without the
second look: `run` cannot write a thing any more. That can happen while an
effect is under way, when an agent reports through the new binary. The effect
is carried out by then, so its result is recorded through the new binary, with
`orchestra ack <id> [--handle=H | --fail=E]`; a later version must keep
understanding that form, as it must `run`'s arguments. A result that asks for a
retry is not recorded: the effect runs again when its lease ends. Without a new
binary that accepts, `run` writes nothing, prints what is left to `ack`, and
returns an error with the version that is needed.
