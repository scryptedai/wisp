# S2. Actor binding and `wisp keys`

## Problem

`RequireSignatures` (shipped in the patch) proves that a changeset was signed by the key registered for its actor **inside the pack**. It does not prove that the pusher owns that actor name, and there is no way to rotate or revoke a key.

## Design

**Local commands**

```sh
wisp keys list [--json]                       # actors, key fingerprints (SHA-256 of the public key), state
wisp keys add <actor> [--public-key-file F]   # alias of `actor gen-key` / `actor key`
wisp keys revoke <actor> --fingerprint <fp> -m "<reason>"
wisp keys export <actor>                      # public key, base64, for pasting into a hub profile
```

- A revocation is a ledger change (`key_revoke`, covered by the digest) that records the fingerprint and time. Signatures made before the revocation changeset stay valid; later ones by that key fail verification.
- Rotation is `revoke` plus `add`. An actor may have several live keys.

**Manifest policy**

```toml
[signatures]
require = "agents"        # "none" | "agents" | "all"
```

`agents` means every actor that is not `human:*`. The commit path refuses (exit 4, `rule = "signatures.require"`) a commit by such an actor when no seed is available. `RequireSignatures` reads the same setting when the embedding server passes `RequireSignatures::from_manifest`.

**Hub binding (server side, via `PreReceive`)**

`ReceiveContext` gains `fn actor_names(&self) -> Vec<(ActorId, String, Option<[u8;32]>)>` so a hub check can compare each new changeset's actor name and key fingerprint with the account that authenticated the push. Refusal: exit 4, `details.code = "actor_not_owned"`.

## Files

- `crates/wisp-model/src/ops.rs` (new op), `crates/wisp-engine/src/signing.rs`, `query.rs` (fsck honors revocations), `manifest.rs`, `crates/wisp-sync/src/v2.rs`, `crates/wisp-cli`.
- `DECISIONS.md` §10.3, `docs/HUB.md`, man page.

## Tests

- fsck: a signature after revocation is `bad_signature`; before it is fine.
- Policy: unsigned agent commit refused locally with `signatures.require = "agents"`.
- `sync_http_v2`: a hub-style check refuses a push whose actor name is not in the allowed set.

## Acceptance

- A bundle with `require = "agents"` cannot gain an unsigned agent changeset by commit or by push.
- Key rotation leaves `wisp fsck` passing on old history.
