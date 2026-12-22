# Post-spike backlog

Ordered by expected value. Each item names the failure classes (RFC 0005)
it addresses.

1. **Remote ingress.** Agents on another host report via `ORCHESTRA_BIN`
   (e.g. `ssh host orchestra ...`). A small authenticated HTTP or socket
   ingress would remove the ssh hop and give per-session tokens, so a
   session can only report for itself.
2. **Live Orca trial.** Run the Orca and Locktender adapters against a real
   backlog in shadow mode (manual `notify`, real everything else). The
   JSON shapes of `orca worktree create`, `orca agent launch` and
   `orca worktree list` are parsed defensively; pin them once observed.
3. **Empty/absorbed branch detection** (C-F26): adapter reports
   `diff_lines = 0` against base; engine refuses done with `fix_report`.
4. **Spec revisions** (C-F16): `revise <task>` command that returns running
   work with a structured `revised` message instead of cancel + re-add.
5. **Concurrent writers with different policies**: two processes opening
   the store with different configs race on the fingerprint. Make the
   daemon the only process allowed to switch policy; CLI calls refuse when
   their fingerprint differs.
6. **Simulator speed at scale**: `chaos -n 1000` runs at ~12k events/s
   versus 65k at n = 100; admission scans every queued task per batch.
   Index ready tasks by blocking reason (dependency, claim, pool) to make
   admission O(changed).
7. **Event log compaction**: archive events older than the snapshot.
8. **Host isolation, toolchain drift, shared caches** (C-F40, C-F43,
   W-F32): out of engine scope; a `host_check` effect before admission per
   pool could gate them.
9. **Project hygiene classes** (C-F45, W-F17, W-F18, W-F23, W-F35): rules in
   the brief includes; not engine work.
10. **Bind landings to the enqueued head in the queue** (C-F22): Locktender
    takes a branch and lands its tip. It needs `enqueue --head SHA` (refuse
    or eject when the tip differs) and the head in the ticket; the adapter
    then passes and reports it.
