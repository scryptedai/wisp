# S3. Per-changeset negotiation

## Problem

A v2 pack always carries a complete ledger snapshot. Payload files are thin, but the snapshot grows with history. At about a million changes it reaches hundreds of megabytes per sync.

## Design

Add capability `thin-ledger`. With `have` set and the capability agreed, the sender builds the pack ledger with only:

- changesets not reachable from `have`, with their changes;
- the actor, scope, group, erasure-marker, and tombstone rows those changesets reference, plus **all** tombstones and erased-scope flags (deletions must always travel);
- every ref head.

`pack.json` gains `"thin_ledger": true`. Replay already checks that each transferred changeset's parents exist on the receiver, so a thin ledger that assumes too much fails with exit 8 and the client retries with a full pack.

Build the thin ledger by creating a fresh ledger in the staging directory and inserting rows through the same `Ledger::insert_*` calls replay uses, with the parent check skipped for the build step only.

## Files

- `crates/wisp-sync/src/v2.rs` (`build_pack`), `crates/wisp-sync/src/local.rs` (factor row copying so both directions share it), `docs/HUB.md`.

## Tests

- Round trip with 1,000 changesets: a pull after one new changeset moves a pack under 64 KiB.
- Erase after clone: the thin pack still shreds the scope on the receiver.
- A receiver that lies in `have` gets exit 8, then succeeds without `have`.

## Acceptance

- Pack size for an incremental sync is proportional to the new changesets, not to history.
