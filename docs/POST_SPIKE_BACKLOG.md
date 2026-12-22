# Post-spike backlog

Ordered by expected value. Each item names the failure classes (RFC 0005)
it addresses.

1. **Workers on another machine.** State and reports are local to the
   project; a remote worker would need `ORCHESTRA_BIN="ssh host orchestra"`
   and an adapter that creates workspaces there.
2. **Spec revisions** (C-F16): `revise <task>` command that returns running
   work with a structured `revised` message instead of cancel + re-add.
3. **Host isolation, toolchain drift, shared caches** (C-F40, C-F43,
   W-F32): out of engine scope; a `host_check` effect before admission per
   pool could gate them.
4. **Simulator calibration**: derive a `--behavior` file from
   `orchestra stats` of real runs instead of guessed probabilities.
5. **Project hygiene classes** (C-F45, W-F17, W-F18, W-F23, W-F35): rules in
   the brief includes; not engine work.
