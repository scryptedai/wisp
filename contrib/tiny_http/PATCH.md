# tiny_http (wisp fork)

Vendored from **tiny_http 0.12.0** (MIT OR Apache-2.0).

## Patch

- **`set_client_read_timeout`**: each accepted TCP/UNIX client gets `TcpStream::set_read_timeout` so stalled pack uploads return `TimedOut` instead of blocking the listener indefinitely.

Upstream: https://github.com/tiny-http/tiny-http