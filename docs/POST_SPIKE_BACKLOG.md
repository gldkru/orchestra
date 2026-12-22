# Post-spike backlog

Ordered by expected value. Each item names the failure classes (RFC 0005)
it addresses.

1. **Workers on another machine.** State and reports are local to the
   project; a remote worker would need `ORCHESTRA_BIN="ssh host orchestra"`
   and an adapter that creates workspaces there.
2. **Spec revisions** (C-F16): `revise <task>` command that returns running
   work with a structured `revised` message instead of cancel + re-add.
3. **Concurrent writers with different policies**: for up to two rounds
   after an edit `run` still uses the old policy while a CLI call may
   record the new one. Make `run` the only process allowed to switch
   policy; CLI calls refuse when their fingerprint differs.
4. **Simulator speed at scale**: `chaos -n 1000` runs at ~12k events/s
   versus 65k at n = 100; admission scans every queued task per batch.
   Index ready tasks by blocking reason (dependency, claim, pool) to make
   admission O(changed).
5. **Event log compaction**: nothing reads the log back; drop or archive old
   events.
6. **Host isolation, toolchain drift, shared caches** (C-F40, C-F43,
   W-F32): out of engine scope; a `host_check` effect before admission per
   pool could gate them.
7. **Simulator calibration**: derive a `--behavior` file from
   `orchestra stats` of real runs instead of guessed probabilities.
8. **Project hygiene classes** (C-F45, W-F17, W-F18, W-F23, W-F35): rules in
   the brief includes; not engine work.
