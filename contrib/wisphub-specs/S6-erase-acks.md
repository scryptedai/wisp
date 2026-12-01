# S6. Erase acknowledgements

## Problem

An erase reaches a clone on its next pull, but the source never learns that. A hub cannot say which clones have applied an erase.

## Design

- Each replica gets a stable random `replica_id` in `manifest.toml` (`[repo] replica`), minted at `init` and `clone`. It is not the repository id.
- `GET /wisp/v2/pack.zst` accepts `&replica=<id>`. The server may record `(replica, time, heads sent)`.
- After a pull that shreds scopes, the client sends `POST /wisp/v2/ack` with `{ "replica": "<id>", "shredded": ["<scope id>", …], "tombstones": ["<erase change id>", …] }`. Failure to send is not an error; the next pull retries.
- `wisp pull --json` reports `acked: true|false`.
- The acknowledgement is a claim, not proof. Documentation says so.

## Files

- `crates/wisp-engine/src/manifest.rs`, `crates/wisp-sync/src/{transport,http,local}.rs`, `docs/HUB.md`, `docs/ERASE.md`, `docs/TRUST-BOUNDARY.md`.

## Tests

- `sync_http_v2`: erase on the server, pull on the clone, server's recorded acks include the scope.
- A v1-only remote ignores acks without failing the pull.

## Acceptance

- A server can list replicas that pulled content before an erase and have not acknowledged it.
