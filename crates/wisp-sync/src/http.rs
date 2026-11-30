//! HTTP replica server: the `wisp/v2` replay routes (`info`, `pack.zst`, `push`) and the v1
//! whole-pack routes (`GET`/`PUT` `/wisp/v1/pack.zst`).

use crate::pack::{apply_pack_bytes, pack_bytes, pack_includes_keys};
use crate::v2::{
    apply_pack, build_pack, remote_info, Direction, PackLimits, PackOptions, PreReceive,
    RequireSignatures,
};
use serde_json::{json, Value};
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wisp_engine::apply;
use wisp_engine::repo::{Repository, Unlock};
use wisp_engine::PayloadStorage;
use wisp_model::*;
use wisp_store::Ledger;

const PACK_PATH: &str = "/wisp/v1/pack.zst";
pub(crate) const V2_INFO_PATH: &str = "/wisp/v2/info";
pub(crate) const V2_PACK_PATH: &str = "/wisp/v2/pack.zst";
pub(crate) const V2_PUSH_PATH: &str = "/wisp/v2/push";

/// Bearer token from `WISP_HTTP_TOKEN` (shared by server and HTTP sync client).
pub fn http_bearer_token() -> Option<String> {
    std::env::var("WISP_HTTP_TOKEN")
        .ok()
        .filter(|s| !s.is_empty())
}

pub fn bind_looks_loopback(bind: &str) -> bool {
    let host = bind.rsplit_once(':').map(|(h, _)| h).unwrap_or(bind);
    host == "127.0.0.1" || host == "localhost" || host == "[::1]" || host == "::1"
}

const PACK_KEYS_INSECURE_MSG: &str = "WISP_PACK_INCLUDE_KEYS=1 with a non-loopback bind would send keystore material over cleartext HTTP; use TLS in front, bind loopback, omit keys from packs, or set WISP_PACK_INCLUDE_KEYS_INSECURE=1 to override (unsafe)";

/// Refuse cleartext HTTP pack export of keystore material on non-loopback binds.
pub fn validate_http_serve_bind(bind: &str, root: &Path) -> Result<()> {
    let insecure_override = std::env::var("WISP_PACK_INCLUDE_KEYS_INSECURE")
        .ok()
        .as_deref()
        == Some("1");
    let mut keys_in_pack = pack_includes_keys();
    if !keys_in_pack {
        if let Ok(repo) = Repository::open(root, &Unlock::default()) {
            if repo.payload_storage() == PayloadStorage::Plain {
                keys_in_pack = true;
            }
        }
    }
    validate_http_serve_bind_policy(bind, keys_in_pack, insecure_override)
}

fn validate_http_serve_bind_policy(
    bind: &str,
    pack_includes_keys: bool,
    insecure_override: bool,
) -> Result<()> {
    if pack_includes_keys && !bind_looks_loopback(bind) && !insecure_override {
        return Err(WispError::usage(PACK_KEYS_INSECURE_MSG));
    }
    Ok(())
}

/// Options for the HTTP replica server.
#[derive(Clone, Default)]
pub struct HttpOptions {
    /// Refuse pushes that carry unsigned or badly signed changesets.
    pub require_signatures: bool,
    /// Bearer token clients must present. `None` falls back to `WISP_HTTP_TOKEN`; when
    /// neither is set the server accepts every request.
    pub token: Option<String>,
}

/// A bound HTTP replica server: the v1 pack routes plus the `wisp/v2` replay routes.
pub struct HttpServer {
    server: Arc<tiny_http::Server>,
    state: Arc<Mutex<HttpState>>,
    addr: String,
}

/// A server running on a background thread; it stops when the handle is dropped.
pub struct HttpHandle {
    addr: String,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl HttpHandle {
    /// The bound address as `host:port`.
    pub fn addr(&self) -> &str {
        &self.addr
    }
    /// `http://host:port`, usable as a remote URL.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for HttpHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let _ = t.join();
                let _ = tx.send(());
            });
            let _ = rx.recv_timeout(Duration::from_secs(3));
        }
    }
}

impl HttpServer {
    /// Bind `bind` (use port `0` for an ephemeral port) for the bundle at `root`.
    pub fn bind(bind: &str, root: &Path, unlock: &Unlock, options: HttpOptions) -> Result<Self> {
        validate_http_serve_bind(bind, root)?;
        tiny_http::set_client_read_timeout(Duration::from_secs(body_read_limit_secs()));
        let server = tiny_http::Server::http(bind)
            .map_err(|e| WispError::internal(format!("http bind {bind}: {e}")))?;
        let addr = server
            .server_addr()
            .to_ip()
            .map(|a| a.to_string())
            .unwrap_or_else(|| bind.to_string());
        Ok(HttpServer {
            server: Arc::new(server),
            state: Arc::new(Mutex::new(HttpState {
                root: root.to_path_buf(),
                unlock: unlock.clone(),
                options,
                stop: None,
            })),
            addr,
        })
    }

    /// The bound address as `host:port`.
    pub fn addr(&self) -> &str {
        &self.addr
    }

    /// Serve until the process exits.
    pub fn serve_forever(self) -> Result<()> {
        for request in self.server.incoming_requests() {
            let url = request.url().to_string();
            let method = request.method().clone();
            if request_uploads_body(&method, &url) {
                let state = self.state.clone();
                std::thread::spawn(move || {
                    if let Err(e) = dispatch(&state, request) {
                        eprintln!("wisp http: {e}");
                    }
                });
            } else if let Err(e) = dispatch(&self.state, request) {
                eprintln!("wisp http: {e}");
            }
        }
        Ok(())
    }

    /// Serve on a background thread until the returned handle is dropped.
    pub fn spawn(self) -> HttpHandle {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        if let Ok(mut guard) = self.state.lock() {
            guard.stop = Some(flag.clone());
        }
        let addr = self.addr.clone();
        let thread = std::thread::spawn(move || {
            while !flag.load(Ordering::SeqCst) {
                match self
                    .server
                    .recv_timeout(std::time::Duration::from_millis(50))
                {
                    Ok(Some(request)) => {
                        let url = request.url().to_string();
                        let method = request.method().clone();
                        if request_uploads_body(&method, &url) {
                            let state = self.state.clone();
                            std::thread::spawn(move || {
                                if let Err(e) = dispatch(&state, request) {
                                    eprintln!("wisp http: {e}");
                                }
                            });
                        } else if let Err(e) = dispatch(&self.state, request) {
                            eprintln!("wisp http: {e}");
                        }
                    }
                    Ok(None) => {}
                    Err(_) => break,
                }
            }
        });
        HttpHandle {
            addr,
            stop,
            thread: Some(thread),
        }
    }
}

/// Block serving the replica routes on `http://{bind}` until the process exits.
pub fn serve_http(bind: &str, root: &Path, unlock: &Unlock) -> Result<()> {
    serve_http_with(bind, root, unlock, HttpOptions::default())
}

/// [`serve_http`] with explicit options.
pub fn serve_http_with(
    bind: &str,
    root: &Path,
    unlock: &Unlock,
    options: HttpOptions,
) -> Result<()> {
    if http_bearer_token().is_some() && !bind_looks_loopback(bind) {
        eprintln!(
            "wisp http: warning: WISP_HTTP_TOKEN is set but bind address {bind} is not loopback; use TLS or terminate TLS in front"
        );
    }
    let server = HttpServer::bind(bind, root, unlock, options)?;
    eprintln!(
        "wisp http: serving http://{addr}/wisp/v2/{{info,pack.zst,push}} and {PACK_PATH} (set WISP_HTTP_TOKEN for Bearer auth)",
        addr = server.addr()
    );
    server.serve_forever()
}

struct HttpState {
    root: std::path::PathBuf,
    unlock: Unlock,
    options: HttpOptions,
    /// Set when the server runs on a background thread (`spawn`); upload reads abort when set.
    stop: Option<Arc<AtomicBool>>,
}

fn authorize(request: &tiny_http::Request, configured: Option<&str>) -> bool {
    match configured.map(str::to_string).or_else(http_bearer_token) {
        None => true,
        Some(expected) => request
            .headers()
            .iter()
            .find(|h| h.field.equiv("Authorization"))
            .and_then(|h| h.value.as_str().strip_prefix("Bearer "))
            .map(|t| t == expected)
            .unwrap_or(false),
    }
}

fn respond_text(request: tiny_http::Request, status: u16, body: &str) -> Result<()> {
    request
        .respond(tiny_http::Response::from_string(body).with_status_code(status))
        .map_err(|e| WispError::internal(e.to_string()))
}

fn respond_json(request: tiny_http::Request, status: u16, body: &Value) -> Result<()> {
    request
        .respond(
            tiny_http::Response::from_string(body.to_string())
                .with_status_code(status)
                .with_header(
                    tiny_http::Header::from_bytes(&b"Content-Type"[..], b"application/json")
                        .unwrap(),
                ),
        )
        .map_err(|e| WispError::internal(e.to_string()))
}

/// HTTP status for a wisp error, keeping the exit-code meaning (`docs/HUB.md`).
pub fn http_status_for(code: ExitCode) -> u16 {
    match code {
        ExitCode::Success => 200,
        ExitCode::Usage => 400,
        ExitCode::Conflict => 409,
        ExitCode::Refused => 403,
        ExitCode::Validation => 422,
        ExitCode::NotFound => 404,
        ExitCode::WriteTimeout => 503,
        ExitCode::ErasePending => 423,
        _ => 500,
    }
}

fn respond_error(request: tiny_http::Request, command: &str, e: &WispError) -> Result<()> {
    respond_json(
        request,
        http_status_for(e.code),
        &json!({ "ok": false, "command": command, "error": e }),
    )
}

fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| v.to_string())
    })
}

fn body_read_limit_secs() -> u64 {
    std::env::var("WISP_HTTP_BODY_READ_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(600)
}

fn read_body(request: &mut tiny_http::Request, stop: Option<&AtomicBool>) -> Result<Vec<u8>> {
    let max = PackLimits::default().max_bytes;
    let deadline = std::time::Instant::now() + Duration::from_secs(body_read_limit_secs());
    let mut reader = request.as_reader().take(max + 1);
    let mut body = Vec::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        if let Some(s) = stop {
            if s.load(Ordering::SeqCst) {
                return Err(WispError::timeout(
                    "http upload body read interrupted during shutdown",
                ));
            }
        }
        if std::time::Instant::now() >= deadline {
            return Err(WispError::timeout("http upload body read timed out"));
        }
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                body.extend_from_slice(&buf[..n]);
                if body.len() as u64 > max {
                    return Err(WispError::new(
                        ExitCode::Validation,
                        "pack exceeds the size limit",
                    )
                    .with_details(json!({ "code": "pack_too_large", "max_bytes": max })));
                }
            }
            Err(e) if e.kind() == ErrorKind::TimedOut => {
                return Err(WispError::timeout("http upload body read timed out"));
            }
            Err(e) => return Err(WispError::internal(e.to_string())),
        }
    }
    Ok(body)
}

fn request_uploads_body(method: &tiny_http::Method, url: &str) -> bool {
    let path = url.split_once('?').map(|(p, _)| p).unwrap_or(url);
    matches!(
        (method, path),
        (tiny_http::Method::Post, V2_PUSH_PATH) | (tiny_http::Method::Put, PACK_PATH)
    )
}

fn v2_info(state: &HttpState) -> Result<Value> {
    let repo = Repository::open(&state.root, &state.unlock)?;
    Ok(serde_json::to_value(remote_info(&repo)?)?)
}

fn v2_pack(state: &HttpState, query: &str) -> Result<Vec<u8>> {
    let mut repo = Repository::open(&state.root, &state.unlock)?;
    if let Some(r) = query_param(query, "ref") {
        if Ledger::head(repo.ledger.conn(), &r)?.is_none() {
            return Err(WispError::not_found(format!("ref {r} has no head")));
        }
    }
    let have = query_param(query, "have")
        .unwrap_or_default()
        .split(',')
        .filter_map(|s| s.parse::<ChangesetId>().ok())
        .collect();
    build_pack(&mut repo, &PackOptions { have })
}

fn v2_push(state: &HttpState, query: &str, body: &[u8]) -> Result<Value> {
    let ref_name =
        query_param(query, "ref").ok_or_else(|| WispError::usage("push requires ?ref=<name>"))?;
    let mut repo = Repository::open(&state.root, &state.unlock)?;
    let mut hooks: Vec<Box<dyn PreReceive + Send + Sync>> = Vec::new();
    if state.options.require_signatures {
        hooks.push(Box::new(RequireSignatures));
    }
    apply_pack(
        &mut repo,
        body,
        &ref_name,
        &state.unlock,
        &hooks,
        &Direction::Receive,
    )
}

fn dispatch(state: &Arc<Mutex<HttpState>>, mut request: tiny_http::Request) -> Result<()> {
    let guard = state.lock().map_err(|_| WispError::internal("http lock"))?;
    if !authorize(&request, guard.options.token.as_deref()) {
        return respond_text(request, 401, "unauthorized");
    }
    let url = request.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((url.as_str(), ""));
    let method = request.method().clone();
    match (&method, path) {
        (tiny_http::Method::Get, V2_INFO_PATH) => match v2_info(&guard) {
            Ok(v) => respond_json(request, 200, &v),
            Err(e) => respond_error(request, "info", &e),
        },
        (tiny_http::Method::Get, V2_PACK_PATH) => match v2_pack(&guard, query) {
            Ok(body) => request
                .respond(
                    tiny_http::Response::from_data(body).with_header(
                        tiny_http::Header::from_bytes(&b"Content-Type"[..], b"application/zstd")
                            .unwrap(),
                    ),
                )
                .map_err(|e| WispError::internal(e.to_string())),
            Err(e) => respond_error(request, "pull", &e),
        },
        (tiny_http::Method::Post, V2_PUSH_PATH) => {
            let stop = guard.stop.as_deref();
            let result =
                read_body(&mut request, stop).and_then(|body| v2_push(&guard, query, &body));
            match result {
                Ok(v) => respond_json(
                    request,
                    200,
                    &json!({ "ok": true, "command": "push", "data": v }),
                ),
                Err(e) => respond_error(request, "push", &e),
            }
        }
        (tiny_http::Method::Get, PACK_PATH) => {
            let mut repo = Repository::open(&guard.root, &guard.unlock)?;
            let body = pack_bytes(&mut repo)?;
            request
                .respond(
                    tiny_http::Response::from_data(body).with_header(
                        tiny_http::Header::from_bytes(&b"Content-Type"[..], b"application/zstd")
                            .unwrap(),
                    ),
                )
                .map_err(|e| WispError::internal(e.to_string()))
        }
        (tiny_http::Method::Put, PACK_PATH) => {
            if guard.options.require_signatures {
                return respond_text(
                    request,
                    403,
                    "v1 pack upload is disabled when signatures are required; use POST /wisp/v2/push",
                );
            }
            let body = read_body(&mut request, guard.stop.as_deref())?;
            let mut repo = Repository::open(&guard.root, &guard.unlock)?;
            apply_pack_bytes(&mut repo, &body, &guard.unlock)?;
            if Ledger::head(repo.ledger.conn(), wisp_engine::MAIN_REF)?.is_some() {
                apply::rebuild_hot(&mut repo, wisp_engine::MAIN_REF)?;
            }
            respond_text(request, 200, "ok")
        }
        (_, PACK_PATH) | (_, V2_INFO_PATH) | (_, V2_PACK_PATH) | (_, V2_PUSH_PATH) => {
            respond_text(request, 405, "method not allowed")
        }
        _ => respond_text(request, 404, "not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_http_serve_bind_blocks_keys_on_lan() {
        assert!(!bind_looks_loopback("0.0.0.0:8080"));
        assert!(bind_looks_loopback("127.0.0.1:8080"));
        assert!(validate_http_serve_bind_policy("0.0.0.0:8080", true, false).is_err());
        assert!(validate_http_serve_bind_policy("127.0.0.1:8080", true, false).is_ok());
        assert!(validate_http_serve_bind_policy("0.0.0.0:8080", true, true).is_ok());
        assert!(validate_http_serve_bind_policy("0.0.0.0:8080", false, false).is_ok());
    }
}
