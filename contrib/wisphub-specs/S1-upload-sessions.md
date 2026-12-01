# S1. Large-pack upload sessions

## Problem

`POST /wisp/v2/push` sends the pack in one request body. Serverless front ends cap request bodies (Cloud Run: 32 MiB on HTTP/1). A first push of a large bundle fails.

## Design

Add an optional capability `upload-session` to `GET /wisp/v2/info`.

1. Client builds the pack. If `len > WISP_PUSH_INLINE_MAX` (default 24 MiB) and the remote lists `upload-session`:
   `POST /wisp/v2/push/session?ref=<name>` with JSON `{ "bytes": <len>, "sha256": "<hex>" }`.
2. Remote replies `{ "upload_url": "<https url>", "method": "PUT", "headers": {…}, "session": "<opaque>", "expires_in": 900 }`. The URL may be on another host (object storage). The client sends **no** `Authorization` header to `upload_url`; the URL is the capability.
3. Client `PUT`s the pack to `upload_url` with the given headers.
4. Client `POST /wisp/v2/push?ref=<name>&session=<opaque>` with an empty body. The reply is the normal push envelope.

`wisp serve --http` does not need to offer the capability.

## Files

- `crates/wisp-sync/src/transport.rs`: `http_push_v2` branches on size and capability.
- `crates/wisp-sync/src/v2.rs`: `RemoteInfo.capabilities` already carries names.
- `docs/HUB.md`: route table and flow.

## Tests

- Unit: mock remote with `upload-session`; assert the pack goes to `upload_url` without an `Authorization` header and the final push carries `session`.
- Unit: without the capability a large pack still posts inline.

## Acceptance

- A 100 MiB pack pushes through a remote that offers sessions.
- The bearer token is never sent to the upload host.
