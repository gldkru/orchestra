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

```
cp orchestra.example.toml orchestra.toml      # pools, profiles, lanes, adapters
orchestra add tasks.toml                      # [[tasks]] key, tier, claims, after, lanes...
orchestra run                                 # daemon: ticks, outbox, polls (deploy/orchestra@.service)
orchestra status | board | effects
orchestra resolve 7 retry --profile builder-strong
orchestra sim --policy orchestra.toml --tasks tasks.toml --seeds 1..50
```

Agents report with `orchestra report done|ask|verdict|heartbeat` (session id
in `ORCHESTRA_SESSION`); the merge queue with `orchestra queue
landed|rejected|flake` or raw JSONL into `orchestra event`. Without
adapters every effect waits in `orchestra effects` for `orchestra ack`, so
a person or an LLM can drive it by hand.

Design: `docs/rfc/`. Agent instructions: `AGENTS.md`.
