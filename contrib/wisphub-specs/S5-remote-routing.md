# S5. Remote routing in the CLI

## Problem

An agent in a short-lived job wants `wisp cat`, `pack`, `search`, and `apply` against a hosted bundle without cloning it.

## Design

A global flag and environment variable select a remote instead of a local repository:

```sh
wisp --remote https://wisps.example/tim/notes cat tables/orders.md --json
WISP_REMOTE=https://wisps.example/tim/notes wisp apply batch.json --resolve
```

- Supported commands: `cat`, `pack`, `search`, `why`, `impact`, `tokens`, `log`, `apply`, `update`, `add-section`, `set`, `feed`. Others fail with exit 2 and name the commands that work remotely.
- Wire format: `POST {remote}/wisp/v2/rpc` with the runtime frame `{cmd, args}` (S4). The reply is the CLI envelope. Authentication is the host credential (`wisp login`).
- Exit codes come back through `error.code`, as with push.

## Files

- `crates/wisp-cli/src/cli.rs`, `run.rs` (dispatch before `open`), `crates/wisp-sync/src/transport.rs` (`rpc`), `docs/HUB.md`, man page.

## Tests

- `sync_http_v2`: `serve --http` exposes `/wisp/v2/rpc` backed by the runtime dispatcher; `cat` and `apply` through `--remote` match local results; a section conflict returns exit 3 with `theirs.version`.

## Acceptance

- An agent with only the `wisp` binary and a token can read and write a hosted bundle.
