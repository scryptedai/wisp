# S4. Runtime over WebSocket

## Problem

`wisp runtime --serve` speaks JSON lines on `.wisp/runtime.sock`. Remote agents cannot reach it, and `seq` restarts at 0 with the process.

## Design

- Factor the runtime dispatcher (`ping`, `cat`, `apply`, `pack`, `search`, `why`, `impact`, `tokens`, `feed`) behind a transport-neutral function: `fn handle(&RuntimeState, actor: &str, request: Value) -> Value`.
- Every envelope gains `"epoch": "<ULID minted at process start>"`. A client that sends `since_seq` with a stale `epoch` gets a full reply (`fresh: true`), never a delta.
- New library entry point `wisp_engine::runtime::serve_stream(state, actor, reader, writer)` so an embedding server can attach an authenticated WebSocket (one JSON text frame per line). The actor comes from the server's authentication, not from the frame; a frame that names another actor is refused with exit 4.
- No WebSocket dependency in wisp itself. `wisp runtime --serve` keeps the Unix socket.

## Files

- `crates/wisp-engine/src/runtime/*`, `docs/RUNTIME.md`, `contrib/battery-runtime/cases.toml`, `crates/wisp-invariants/tests/battery_runtime.rs`.

## Tests

- Battery case: restart between two `pack` calls with `since_seq`; the second reply is full and carries a new `epoch`.
- Battery case: a frame whose `actor` differs from the bound actor returns exit 4.

## Acceptance

- The dispatcher runs unchanged behind a Unix socket and behind an in-memory duplex stream.
