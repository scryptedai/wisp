# S10. OS keychain helper

## Problem

`wisp login` writes the token to `credentials.toml` (mode 0600). Laptops have a keychain.

## Design

Ship helper programs that implement the existing contract (`<helper> get <host>` prints the token; add `store <host>` reading the token on stdin, and `erase <host>`):

- `wisp-credential-osxkeychain` (macOS `security`), `wisp-credential-libsecret` (Linux `secret-tool`), `wisp-credential-wincred`.
- `wisp login` uses `WISP_CREDENTIAL_HELPER` for `store` when it is set and writes nothing to `credentials.toml`.
- `wisp login --helper auto` picks the platform helper when it is on `PATH`.

## Files

- `contrib/credential-helpers/*`, `crates/wisp-sync/src/credentials.rs` (`store`/`erase` through the helper), `docs/HUB.md`.

## Tests

- A fake helper script records its arguments; `login --token-stdin` with the helper set leaves no `credentials.toml`.

## Acceptance

- With a helper configured, no token is written to disk in plaintext.
