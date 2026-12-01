# S7. Embedding hardening

## Problem

A hub process opens many bundles written by strangers. `Repository::open` has side effects (erase recovery, hot rebuild, background threads) and no resource bounds.

## Design

`Repository::open_with(root, unlock, OpenOptions)`:

| Option | Effect |
|--------|--------|
| `background: false` | No cold-flush or materialize threads; the caller drives barriers |
| `recover: Deferred` | Do not run erase recovery or hot rebuild on open; return `needs_recovery` |
| `subscribers: false` | Never start manifest subscribers (they are commands) |
| `remotes: false` | Refuse `stdio://` and `ssh://` remotes from the manifest |
| `sqlite_limits` | `SQLITE_LIMIT_LENGTH`, `SQLITE_LIMIT_SQL_LENGTH`, page cache cap, `trusted_schema = OFF`, `cell_size_check = ON` |
| `max_payload_bytes` | Refuse to read or write a single payload above the cap |

Also: a fuzz target for `wisp_sync::v2::extract_pack` and for the frontmatter and section parsers (`cargo fuzz`), run in CI for a fixed budget.

## Files

- `crates/wisp-engine/src/repo.rs`, `crates/wisp-store/src/ledger.rs`, `crates/wisp-sync/src/v2.rs` (use `open_with` for the staged replica), `fuzz/`.

## Tests

- A manifest with a subscriber command does not spawn it under `subscribers: false`.
- Opening a repository with a pending erase under `recover: Deferred` performs no writes.
- Fuzz corpus seeded from the pack tests.

## Acceptance

- Opening a hostile bundle with the hub options starts no process and no thread, and writes nothing.
