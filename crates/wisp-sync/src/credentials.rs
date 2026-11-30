//! Host-scoped bearer tokens for HTTP remotes, and the device sign-in used by `wisp login`.
//!
//! A token is looked up for the host of the remote URL, in this order:
//! `WISP_HTTP_TOKEN`, the command in `WISP_CREDENTIAL_HELPER` (`<helper> get <host>` prints the
//! token), then the credentials file. A stored token is sent only to the host it was stored
//! for, and never over cleartext `http://` to a non-loopback host unless
//! `WISP_ALLOW_INSECURE_HTTP=1`.

use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use wisp_model::*;

const FILE_NAME: &str = "credentials.toml";
const DISCOVERY_PATH: &str = "/.well-known/wisp-hub.json";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// One stored sign-in.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostCredential {
    /// Bearer token sent as `Authorization: Bearer <token>`.
    pub token: String,
    /// Account name the host reported at sign-in, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct CredentialFile {
    #[serde(default)]
    hosts: BTreeMap<String, HostCredential>,
}

/// Directory holding wisp's per-user configuration: `WISP_CONFIG_DIR`, else
/// `$XDG_CONFIG_HOME/wisp`, else `~/.config/wisp` (`%APPDATA%\wisp` on Windows).
pub fn config_dir() -> Option<PathBuf> {
    let env = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(d) = env("WISP_CONFIG_DIR") {
        return Some(d);
    }
    if let Some(d) = env("XDG_CONFIG_HOME") {
        return Some(d.join("wisp"));
    }
    if cfg!(windows) {
        if let Some(d) = env("APPDATA") {
            return Some(d.join("wisp"));
        }
    }
    env("HOME").map(|h| h.join(".config").join("wisp"))
}

/// Path of the credentials file, when a configuration directory can be resolved.
pub fn credentials_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join(FILE_NAME))
}

/// Split `scheme://host[:port]/path` into scheme and lowercase `host[:port]`. A bare host is
/// treated as `https`.
pub fn origin_of(url_or_host: &str) -> Result<(String, String)> {
    let s = url_or_host.trim();
    let (scheme, rest) = match s.split_once("://") {
        Some((sch, rest)) => (sch.to_ascii_lowercase(), rest),
        None => ("https".to_string(), s),
    };
    if scheme != "https" && scheme != "http" {
        return Err(WispError::usage(format!(
            "credentials apply to http(s) hosts, not {scheme}://"
        )));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority)
        .to_ascii_lowercase();
    let ok = !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'));
    if !ok {
        return Err(WispError::usage(format!("not a host: {url_or_host:?}")));
    }
    Ok((scheme, host))
}

fn is_loopback(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host)
    };
    name == "localhost" || name == "127.0.0.1" || name == "::1"
}

fn load() -> Result<CredentialFile> {
    let Some(path) = credentials_path() else {
        return Ok(CredentialFile::default());
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            toml::from_str(&text).map_err(|e| WispError::usage(format!("{}: {e}", path.display())))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(CredentialFile::default()),
        Err(e) => Err(e.into()),
    }
}

struct CredentialFileLock {
    path: PathBuf,
}

impl CredentialFileLock {
    fn acquire() -> Result<Self> {
        let dir = config_dir().ok_or_else(|| {
            WispError::usage("no configuration directory: set WISP_CONFIG_DIR or HOME")
        })?;
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(".credentials.lock");
        for _ in 0..600 {
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Err(e.into()),
            }
        }
        Err(WispError::timeout(
            "could not acquire the credentials file lock",
        ))
    }
}

impl Drop for CredentialFileLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.path);
    }
}

fn with_credential_lock<R>(f: impl FnOnce() -> Result<R>) -> Result<R> {
    let _lock = CredentialFileLock::acquire()?;
    f()
}

fn save(file: &CredentialFile) -> Result<PathBuf> {
    let path = credentials_path().ok_or_else(|| {
        WispError::usage("no configuration directory: set WISP_CONFIG_DIR or HOME")
    })?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = toml::to_string_pretty(file).map_err(|e| WispError::internal(e.to_string()))?;
    let tmp = path.with_extension(format!("toml.{}.tmp", std::process::id()));
    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// Store a credential for `host` (a host or any URL on it). Returns the file written.
pub fn store(host: &str, credential: HostCredential) -> Result<PathBuf> {
    let (_, host) = origin_of(host)?;
    with_credential_lock(|| {
        let mut file = load()?;
        file.hosts.insert(host, credential);
        save(&file)
    })
}

/// Forget the credential for `host`. Returns whether one was stored.
pub fn remove(host: &str) -> Result<bool> {
    let (_, host) = origin_of(host)?;
    with_credential_lock(|| {
        let mut file = load()?;
        let had = file.hosts.remove(&host).is_some();
        if had {
            save(&file)?;
        }
        Ok(had)
    })
}

/// The stored credential for `host`, if any.
pub fn lookup(host: &str) -> Result<Option<HostCredential>> {
    let (_, host) = origin_of(host)?;
    Ok(load()?.hosts.get(&host).cloned())
}

/// Hosts with a stored credential, with the account name where known. Tokens are not returned.
pub fn list() -> Result<Vec<(String, Option<String>)>> {
    Ok(load()?
        .hosts
        .into_iter()
        .map(|(h, c)| (h, c.user))
        .collect())
}

fn helper_token(host: &str) -> Option<String> {
    let helper = std::env::var("WISP_CREDENTIAL_HELPER").ok()?;
    if helper.trim().is_empty() {
        return None;
    }
    let line = format!("{helper} get {host}");
    let out = if cfg!(windows) {
        std::process::Command::new("cmd")
            .args(["/C", &line])
            .output()
    } else {
        std::process::Command::new("sh")
            .args(["-c", &line])
            .output()
    }
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let token = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!token.is_empty()).then_some(token)
}

/// The bearer token to send with a request to `url`, or `None` to send none.
///
/// `WISP_HTTP_TOKEN` applies to every host. A helper or stored token applies only to its own
/// host and is refused (exit 4) for cleartext `http://` to a non-loopback host.
pub fn token_for_url(url: &str) -> Result<Option<String>> {
    let (scheme, host) = origin_of(url)?;
    let token = if let Some(t) = std::env::var("WISP_HTTP_TOKEN")
        .ok()
        .filter(|s| !s.is_empty())
    {
        Some(t)
    } else {
        match helper_token(&host) {
            Some(t) => Some(t),
            None => load()?.hosts.get(&host).map(|c| c.token.clone()),
        }
    };
    let Some(token) = token else {
        return Ok(None);
    };
    let insecure_ok = std::env::var("WISP_ALLOW_INSECURE_HTTP").ok().as_deref() == Some("1");
    if scheme == "http" && !is_loopback(&host) && !insecure_ok {
        return Err(WispError::refused(format!(
            "refusing to send credentials for {host} over cleartext http; use https"
        ))
        .with_details(json!({ "code": "insecure_transport", "host": host })));
    }
    Ok(Some(token))
}

/// Sign-in endpoints a host publishes at `/.well-known/wisp-hub.json`.
#[derive(Clone, Debug, Deserialize)]
pub struct HubDiscovery {
    /// RFC 8628 device authorization endpoint.
    pub device_authorization_endpoint: String,
    /// OAuth token endpoint polled with the device code.
    pub token_endpoint: String,
    /// Client id the host expects from the CLI.
    #[serde(default = "default_client_id")]
    pub client_id: String,
}

fn default_client_id() -> String {
    "wisp-cli".to_string()
}

/// What the person must do to finish signing in.
#[derive(Clone, Debug, Deserialize)]
pub struct DeviceStart {
    /// Secret the CLI polls with; never shown.
    pub device_code: String,
    /// Short code the person types on the host's page.
    pub user_code: String,
    /// Page to open.
    pub verification_uri: String,
    /// The same page with the code filled in, when the host offers it.
    #[serde(default)]
    pub verification_uri_complete: Option<String>,
    /// Seconds until the codes expire.
    #[serde(default = "default_expires")]
    pub expires_in: u64,
    /// Seconds to wait between polls.
    #[serde(default = "default_interval")]
    pub interval: u64,
}

fn default_expires() -> u64 {
    900
}

fn default_interval() -> u64 {
    5
}

#[derive(Deserialize)]
struct TokenReply {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    login: Option<String>,
}

fn http_err(what: &str, e: impl std::fmt::Display) -> WispError {
    WispError::internal(format!("{what}: {e}"))
}

fn read_json<T: serde::de::DeserializeOwned>(what: &str, resp: ureq::Response) -> Result<T> {
    let text = resp.into_string().map_err(|e| http_err(what, e))?;
    serde_json::from_str(&text).map_err(|e| http_err(what, e))
}

/// Fetch a host's sign-in endpoints. Both endpoints must be on the host itself.
pub fn discover(base: &str) -> Result<HubDiscovery> {
    let (scheme, host) = origin_of(base)?;
    if scheme == "http" && !is_loopback(&host) {
        return Err(WispError::usage("sign-in requires https"));
    }
    let origin = format!("{scheme}://{host}");
    let url = format!("{origin}{DISCOVERY_PATH}");
    let resp = match ureq::get(&url).call() {
        Ok(r) => r,
        Err(ureq::Error::Status(404, _)) => {
            return Err(WispError::not_found(format!(
            "{host} does not offer wisp sign-in; pipe a token to `wisp login {host} --token-stdin`"
        )))
        }
        Err(e) => return Err(http_err(&url, e)),
    };
    let d: HubDiscovery = read_json(&url, resp)?;
    for endpoint in [&d.device_authorization_endpoint, &d.token_endpoint] {
        if !endpoint.starts_with(&format!("{origin}/")) {
            return Err(WispError::refused(format!(
                "{host} names a sign-in endpoint on another origin ({endpoint})"
            ))
            .with_details(json!({ "code": "cross_origin_endpoint" })));
        }
    }
    Ok(d)
}

/// Begin a device sign-in: ask the host for a device code and a user code.
pub fn device_start(d: &HubDiscovery, scope: &str) -> Result<DeviceStart> {
    let resp = ureq::post(&d.device_authorization_endpoint)
        .set("Accept", "application/json")
        .send_form(&[("client_id", d.client_id.as_str()), ("scope", scope)])
        .map_err(|e| http_err(&d.device_authorization_endpoint, e))?;
    read_json(&d.device_authorization_endpoint, resp)
}

/// Poll until the person approves, declines, or the code expires. `sleep` is called between
/// polls.
pub fn device_poll(
    d: &HubDiscovery,
    start: &DeviceStart,
    sleep: &dyn Fn(Duration),
) -> Result<HostCredential> {
    let mut interval = start.interval.max(1);
    let deadline = std::time::Instant::now() + Duration::from_secs(start.expires_in);
    loop {
        if std::time::Instant::now() >= deadline {
            return Err(
                WispError::refused("the sign-in code expired; run wisp login again")
                    .with_details(json!({ "code": "expired_token" })),
            );
        }
        if std::time::Instant::now() + Duration::from_secs(interval) > deadline {
            return Err(
                WispError::refused("the sign-in code expired; run wisp login again")
                    .with_details(json!({ "code": "expired_token" })),
            );
        }
        let reply = ureq::post(&d.token_endpoint)
            .set("Accept", "application/json")
            .send_form(&[
                ("grant_type", DEVICE_GRANT),
                ("device_code", start.device_code.as_str()),
                ("client_id", d.client_id.as_str()),
            ]);
        let reply: TokenReply = match reply {
            Ok(r) => read_json(&d.token_endpoint, r)?,
            Err(ureq::Error::Status(_, r)) => read_json(&d.token_endpoint, r)?,
            Err(e) => return Err(http_err(&d.token_endpoint, e)),
        };
        if let Some(token) = reply.access_token.filter(|t| !t.is_empty()) {
            return Ok(HostCredential {
                token,
                user: reply.login,
            });
        }
        match reply.error.as_deref() {
            Some("authorization_pending") => {}
            Some("slow_down") => interval += 5,
            Some("access_denied") => {
                return Err(WispError::refused("sign-in was declined")
                    .with_details(json!({ "code": "access_denied" })))
            }
            Some("expired_token") => {
                return Err(
                    WispError::refused("the sign-in code expired; run wisp login again")
                        .with_details(json!({ "code": "expired_token" })),
                )
            }
            other => {
                return Err(WispError::internal(format!(
                    "sign-in failed: {}",
                    other.unwrap_or("no token in reply")
                )))
            }
        }
        sleep(Duration::from_secs(interval));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_parsing() {
        assert_eq!(
            origin_of("https://Wisps.AI/tim/notes").unwrap(),
            ("https".into(), "wisps.ai".into())
        );
        assert_eq!(
            origin_of("wisps.ai").unwrap(),
            ("https".into(), "wisps.ai".into())
        );
        assert_eq!(
            origin_of("http://127.0.0.1:8731/x").unwrap(),
            ("http".into(), "127.0.0.1:8731".into())
        );
        assert_eq!(
            origin_of("https://user@wisps.ai/x").unwrap().1,
            "wisps.ai".to_string()
        );
        assert!(origin_of("ssh://host/x").is_err());
        assert!(origin_of("https://bad host/").is_err());
        assert!(origin_of("https://a;rm -rf/").is_err());
    }

    #[test]
    fn loopback_detection() {
        assert!(is_loopback("127.0.0.1:80"));
        assert!(is_loopback("localhost"));
        assert!(is_loopback("[::1]:8731"));
        assert!(!is_loopback("wisps.ai"));
        assert!(!is_loopback("10.0.0.5:8731"));
    }

    /// A host that answers discovery, issues a device code, says "pending" once, then a token.
    fn mock_hub(cross_origin: bool) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr().to_ip().unwrap());
        let origin = base.clone();
        let handle = std::thread::spawn(move || {
            let mut seen = Vec::new();
            let mut polls = 0;
            while let Ok(Some(mut req)) = server.recv_timeout(Duration::from_secs(2)) {
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                let url = req.url().to_string();
                seen.push(format!("{} {} {}", req.method(), url, body));
                let token_host = if cross_origin {
                    "http://127.0.0.1:1".to_string()
                } else {
                    origin.clone()
                };
                let (status, reply) = match url.as_str() {
                    "/.well-known/wisp-hub.json" => (
                        200,
                        json!({
                            "device_authorization_endpoint": format!("{origin}/login/device/code"),
                            "token_endpoint": format!("{token_host}/login/oauth/access_token"),
                        }),
                    ),
                    "/login/device/code" => (
                        200,
                        json!({
                            "device_code": "dev-123",
                            "user_code": "WISP-7Q2K",
                            "verification_uri": format!("{origin}/login/device"),
                            "expires_in": 60,
                            "interval": 1,
                        }),
                    ),
                    "/login/oauth/access_token" => {
                        polls += 1;
                        if polls == 1 {
                            (400, json!({ "error": "authorization_pending" }))
                        } else {
                            (200, json!({ "access_token": "wh_pat_abc", "login": "tim" }))
                        }
                    }
                    _ => (404, json!({})),
                };
                let done = status == 200 && url == "/login/oauth/access_token";
                let _ = req.respond(
                    tiny_http::Response::from_string(reply.to_string()).with_status_code(status),
                );
                if done {
                    break;
                }
            }
            seen
        });
        (base, handle)
    }

    #[test]
    fn device_sign_in_polls_until_approved() {
        let (base, hub) = mock_hub(false);
        let d = discover(&base).unwrap();
        assert_eq!(d.client_id, "wisp-cli");
        let start = device_start(&d, "bundles:read").unwrap();
        assert_eq!(start.user_code, "WISP-7Q2K");
        let slept = std::cell::Cell::new(0u64);
        let cred = device_poll(&d, &start, &|t| slept.set(slept.get() + t.as_secs())).unwrap();
        assert_eq!(cred.token, "wh_pat_abc");
        assert_eq!(cred.user.as_deref(), Some("tim"));
        assert_eq!(slept.get(), 1, "one pending reply, one wait");
        let seen = hub.join().unwrap();
        assert!(seen[1].contains("client_id=wisp-cli") && seen[1].contains("scope=bundles%3Aread"));
        assert!(seen[2].contains("device_code=dev-123"));
        assert!(
            seen[2].contains("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code")
        );
    }

    #[test]
    fn discovery_refuses_endpoints_on_another_origin() {
        let (base, hub) = mock_hub(true);
        let err = discover(&base).unwrap_err();
        assert_eq!(err.details["code"], "cross_origin_endpoint");
        drop(hub);
    }
}
