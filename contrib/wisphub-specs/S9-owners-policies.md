# S9. Path-scoped policies (OWNERS)

## Problem

Manifest policies match on concept type, section heading, op, and key. They cannot say "only this agent writes under `units/`".

## Design

Extend `[[policies]]` matching with a concept-path glob and an actor glob:

```toml
[[policies]]
name = "units are written by the watcher"
match = { path = "units/**" }
allow = ["tim/pequal-watcher/*"]

[[policies]]
name = "strategy needs a person"
match = { path = "strategy/**", ops = ["update_section", "retract"] }
allow = ["human:*"]
```

- `path` is matched against the concept path at commit time; a move is checked against both the old and the new path.
- `allow` entries are actor globs (`*` within one segment of `/` or `:`).
- Refusal: exit 4 with `error.details.rule` set to the policy name, as today.
- The same policies run in `RequireSignatures`-style pre-receive through a new built-in check `EnforcePolicies`, which replays the manifest policies over the new changesets of a push.

## Files

- `crates/wisp-engine/src/manifest.rs` (`PolicyMatch`, `PolicySubject`), `commit.rs`, `crates/wisp-sync/src/v2.rs`, `docs/CLI.md`, `DECISIONS.md` §8.

## Tests

- Unit: glob matching table.
- Commit: an agent outside `allow` gets exit 4 for a path under the rule and succeeds elsewhere.
- Push: a pack that contains a refused change is rejected whole.

## Acceptance

- The same rule refuses a write locally and on push.
