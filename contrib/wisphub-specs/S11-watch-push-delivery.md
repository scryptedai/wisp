# S11. Watch without polling

## Problem

`wisp watch` polls `query::feed` every 250 ms per watcher (`crates/wisp-cli/src/run.rs`, `run_watch`). That is simple and correct, and it stores no state, but a fleet of a hundred agents makes four hundred ledger reads a second while idle, and a hosted bundle needs the same filter on a server.

## Design

- **Runtime RPC `watch`.** Add `watch` to the runtime dispatcher: args `{targets: [{concept, section?}], since_seq, wait_ms}`. The runtime already knows when a commit lands (it bumps `seq` after apply); park the request on a condition variable and answer on the first commit whose events match, or at `wait_ms`. Reply shape: the `data` of `wisp watch --json`. The CLI uses it when `[runtime] enabled = true` and falls back to polling `feed` when the runtime answers `unknown command`.
- **Direct mode.** Keep polling, but back off: 250 ms for the first 5 s after a match, then 1 s. Document it in `docs/WATCH.md`.
- **Library filter stays the contract.** `wisp_engine::watch::{target_from_cat, select, label}` is what a hub calls to filter its own event stream by path and section, so local and hosted watches agree on what a target matches. Add `watch::Target::from_ids(concept, section)` for servers that already hold ids.
- **Resume across runtime restarts.** `since_seq` here is the ledger `seq` (durable), not the runtime publish counter; state that in `docs/RUNTIME.md` next to the existing note about `runtime_seq`.

## Files

- `crates/wisp-engine/src/runtime/*`, `crates/wisp-engine/src/watch.rs`, `crates/wisp-cli/src/run.rs`, `docs/WATCH.md`, `docs/RUNTIME.md`, `contrib/battery-runtime/cases.toml`, `crates/wisp-invariants/tests/battery_runtime.rs`.

## Tests

- Battery case: 50 parked watchers on distinct sections, one write; exactly one watcher returns, within 50 ms, and the runtime made no ledger read while idle.
- Battery case: a watcher parked across a runtime restart reconnects with its ledger cursor and receives the change made while it was away.
- CLI test: against a runtime without the RPC (simulated), `wisp watch --wait` still returns through the polling path.

## Acceptance

- `wisp watch --wait` under the runtime performs no periodic reads.
- The JSON a watcher receives is identical in direct, runtime, and polling-fallback modes.
