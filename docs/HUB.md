# Hosted remotes: `wisp/v2` replay, `clone`, and `login`

How a wisp bundle syncs with an HTTP remote such as a hub: what crosses the wire, what the receiver checks, and how the CLI signs in. Trust limits are in [TRUST-BOUNDARY.md](./TRUST-BOUNDARY.md); the stdio and v1 whole-pack transports are in [EXTENSIONS.md](./EXTENSIONS.md).

## The model

A push or pull moves a **pack**. The receiver never copies a pack over its own store. It extracts the pack into a temporary replica, checks it, and **replays** the changesets it lacks, using the same code as trusted local-path sync. Refs move by **fast-forward only**.

| Situation | Result |
|-----------|--------|
| Receiver's head is an ancestor of the incoming head | Ref moves; `status: "fast_forward"` |
| Heads are equal | Nothing moves; `status: "up_to_date"` |
| Pull, local head is ahead of the remote | Nothing moves; `status: "local_ahead"` |
| Push, heads have diverged | Refused, **exit 3**, `error.details.code = "non_fast_forward"`; the remote is unchanged |
| Pull, heads have diverged | Remote records are fetched, the local ref stays, **exit 3**, `error.details.code = "diverged"` |

After a diverged pull, the remote head is in the tracking ref `<remote>/<ref>` (for example `origin/main`). Merge it and push:

```sh
wisp pull origin            # exit 3, details.hint names the next command
wisp merge origin/main      # section-level replay; see MERGE.md
wisp push origin
```

Erasures on the sender apply on the receiver during replay (deletions win), as with local-path sync.

## Commands

```sh
wisp clone <url> [dir] [--ref main] [--origin origin] [--keys <dir>]
wisp push [remote] [ref]        # remote defaults to origin
wisp pull [remote] [ref]
wisp login <host> [--token-stdin] [--user <name>] [--scope "<scopes>"]
wisp logout <host>
wisp serve --http <addr> [--require-signatures]
```

`wisp clone` creates a replica with the source's repository identity, pulls `--ref`, checks it out, and records the source as the remote `--origin`. The destination must be missing or empty. Sources: a bundle path, `file://`, or an `http(s)://` remote that speaks `wisp/v2`.

- **Plain bundles** (the default at `wisp init`): the pack carries the scope keys, so a clone can read and write at once.
- **Encrypted bundles** (`wisp init --encrypt`): the remote does not hold the keys. Pass `--keys <dir>` with a keys directory from `wisp backup --with-keys`; without it clone fails with exit 9 and `error.details.code = "keys_required"`.

A fast-forward pull or push refreshes managed checkouts of the ref on the receiving side.

## Routes

All routes sit under the remote URL. Errors use the CLI envelope `{ok:false, command, error:{code, message, details}}`.

| Route | Purpose |
|-------|---------|
| `GET /wisp/v2/info` | Identity and ref heads |
| `GET /wisp/v2/pack.zst?ref=<name>[&have=<id>,<id>]` | A pack; with `have`, a thin pack |
| `POST /wisp/v2/push?ref=<name>` | Body is a pack; reply is `{ok:true, command:"push", data}` |
| `GET`, `PUT /wisp/v1/pack.zst` | v1 whole-pack exchange (overwrites; trusted peers only) |

A client asks for `info` first. A remote that answers 404 or 405 is treated as v1-only: `push` and `pull` use the v1 route, and `clone` refuses.

`POST /wisp/v2/push` and v1 `PUT` uploads enforce a byte cap (`WISP_MAX_PACK_BYTES`, default 4 GiB) and a wall-clock body read limit (`WISP_HTTP_BODY_READ_SECS`, default 600) on the client socket. Exceeding either limit fails with exit 7 (`write_timeout`; HTTP 503). Pack uploads are handled off the accept loop so a stalled body does not block `info` or `pack`.

`info` reply:

```json
{
  "protocol": 2,
  "repo_id": "01J…",
  "repo_scope": "01J…",
  "profile": "okf-0.2",
  "format": 1,
  "storage": "plain",
  "refs": { "main": "01J…" },
  "capabilities": ["replay", "thin-pack", "fast-forward-only"]
}
```

`profile` is `okf-0.2`, `okf-0.1`, or `markdown` (plain markdown outside the OKF layout, [MARKDOWN.md](./MARKDOWN.md)); a clone is created with the same profile. A bundle that tracks only some files of a directory also sends `"track_only": ["DESIGN.md", ...]` (the globs from `[track] only`), and the clone adopts them.

### Exit codes over HTTP

| wisp exit | Meaning | HTTP status |
|-----------|---------|-------------|
| 2 | Usage (bad ref, repo id mismatch) | 400 |
| 3 | Conflict (`non_fast_forward`) | 409 |
| 4 | Refused (pre-receive check, policy) | 403 |
| 5 | Validation (`invalid_pack`, `pack_schema`, `pack_too_large`) | 422 |
| 6 | Not found (ref) | 404 |
| 7 | Retryable write timeout | 503 |
| 10 | Erase pending | 423 |
| other | Internal | 500 |

A 401 without an envelope means the request carried no acceptable token; the CLI reports exit 4 with `error.details.code = "unauthenticated"`.

## Pack format

A v2 pack is a `.tar.zst` whose members all sit under `wisp-cold/`:

| Member | Content |
|--------|---------|
| `pack.json` | Header: `pack_version: 2`, the sender's `info`, `keys_included`, `thin`, `have`, `payload_files` |
| `ledger.db` | A `VACUUM INTO` snapshot of the sender's ledger |
| `payloads/ab/<id>` | Payload files |
| `keys/keystore.db` | Scope keys. Present for plain bundles only |

Signing seeds (`.wisp/keys/signing/`) and `master.key` are never packed.

**Thin packs.** With `have` (the receiver's ref heads), the sender leaves out payload files of changesets reachable from those heads. The ledger snapshot is always complete. A receiver that lacks a payload the sender left out gets exit 8 and should retry without `have`.

## What the receiver checks

Before any record is written:

1. Member names are exactly the four kinds above; anything else, and any link or device member, is refused (`invalid_pack`).
2. Extracted bytes stay under `WISP_MAX_PACK_BYTES` (default 4 GiB); beyond it `pack_too_large`.
3. `pack.json` names this repository's id and storage mode.
4. The staged ledger passes `PRAGMA quick_check`, defines no view, and defines no trigger other than this build's own (`pack_schema`).
5. For a push: the update is a fast-forward, and every registered pre-receive check passes.

Then replay runs: actors, scopes, groups, changesets with their payloads, tombstones, and scope keys the receiver lacks. A changeset whose parent the receiver does not hold fails with exit 8.

### Pre-receive checks

An embedding server passes checks to `wisp_sync::v2::apply_pack` as a `PreReceive` implementation. Each check sees the staged replica, the target, the ref, the old and new heads, and the list of new changesets, and returns an error to refuse the push.

`wisp serve --http <addr> --require-signatures` enables the built-in `RequireSignatures` check: every new changeset must carry an Ed25519 signature that verifies against the public key registered for its actor (`wisp actor gen-key`). Refusals are exit 4 with `error.details.code` `unsigned_changeset` or `bad_signature`. The check verifies the signature against the key in the pack; binding an actor name to an account is the server's job.

## Signing in

`wisp login <host>` stores a bearer token for the host. Lookup order for a request:

1. `WISP_HTTP_TOKEN` (applies to every host).
2. `WISP_CREDENTIAL_HELPER`: wisp runs `<helper> get <host>` and uses its stdout.
3. `credentials.toml` in `WISP_CONFIG_DIR`, else `$XDG_CONFIG_HOME/wisp`, else `~/.config/wisp` (mode 0600).

A helper or stored token is sent only to the host it belongs to, and not over cleartext `http://` unless the host is loopback or `WISP_ALLOW_INSECURE_HTTP=1` (otherwise exit 4, `insecure_transport`).

**Browser sign-in** follows the OAuth 2.0 device authorization grant (RFC 8628). The host publishes its endpoints:

```json
GET https://<host>/.well-known/wisp-hub.json
{
  "device_authorization_endpoint": "https://<host>/login/device/code",
  "token_endpoint": "https://<host>/login/oauth/access_token",
  "client_id": "wisp-cli"
}
```

Both endpoints must be on the host itself. wisp prints the verification page and the user code, then polls the token endpoint (`authorization_pending`, `slow_down`, `access_denied`, `expired_token`). The token reply may include `login`, which is stored as the account name.

**Token from stdin** (CI, agents): `printf %s "$TOKEN" | wisp login <host> --token-stdin`.

## Tests

`wisp-invariants/tests/sync_http_v2.rs` (clone, fast-forward, thin pull, divergence, pre-receive refusal, signatures, erase on pull, credentials) and unit tests in `wisp-sync` (`v2`, `credentials`).

## Wisphub follow-ups

Unimplemented specs sized for future wisp pull requests (upload sessions, actor binding, remote routing, and others) live in [`contrib/wisphub-specs/`](../contrib/wisphub-specs/README.md). The Wisphub application scaffold is a separate tree; this repository holds the engine and CLI contracts above.
