//! Remote URL parsing and transports (git-remote-shaped).

use crate::local::{init_trusted_replica, pull, push};
use crate::pack::{apply_pack_bytes, pack_bytes};
use crate::stdio_transport::{stdio_pull, stdio_push, StdioRemote};
use crate::v2::{
    apply_pack, build_pack, AcceptAll, Direction, PackLimits, PackOptions, RemoteInfo, V2_PROTOCOL,
};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use wisp_engine::apply;
use wisp_engine::repo::{Repository, Unlock};
use wisp_model::*;
use wisp_store::Ledger;

#[derive(Clone, Debug)]
pub enum RemoteTarget {
    Local(PathBuf),
    Http(HttpRemote),
    Ssh(SshRemote),
    Stdio(StdioRemote),
}

#[derive(Clone, Debug)]
pub struct HttpRemote {
    pub base: String,
}

#[derive(Clone, Debug)]
pub struct SshRemote {
    pub user: Option<String>,
    pub host: String,
    pub path: PathBuf,
}

/// Parse `file://`, plain paths, `https://`, `http://`, and `ssh://user@host/path`.
pub fn parse_remote_url(url: &str) -> Result<RemoteTarget> {
    let url = url.trim();
    if let Some(rest) = url.strip_prefix("stdio://") {
        let shell = rest.trim();
        if shell.is_empty() {
            return Err(WispError::usage(
                "stdio URL must be stdio://<shell command> (remote runs `wisp serve --stdio`)",
            ));
        }
        return Ok(RemoteTarget::Stdio(StdioRemote {
            shell: shell.to_string(),
        }));
    }
    if let Some(rest) = url.strip_prefix("stdio:") {
        let shell = rest.trim();
        if shell.is_empty() {
            return Err(WispError::usage(
                "stdio URL must be stdio:<shell command> (remote runs `wisp serve --stdio`)",
            ));
        }
        return Ok(RemoteTarget::Stdio(StdioRemote {
            shell: shell.to_string(),
        }));
    }
    if let Some(rest) = url.strip_prefix("https://") {
        return Ok(RemoteTarget::Http(HttpRemote {
            base: format!("https://{}", rest.trim_end_matches('/')),
        }));
    }
    if let Some(rest) = url.strip_prefix("http://") {
        return Ok(RemoteTarget::Http(HttpRemote {
            base: format!("http://{}", rest.trim_end_matches('/')),
        }));
    }
    if let Some(rest) = url.strip_prefix("ssh://") {
        return parse_ssh(rest);
    }
    Ok(RemoteTarget::Local(crate::local::parse_local_url(url)?))
}

fn parse_ssh(rest: &str) -> Result<RemoteTarget> {
    let (auth, path) = rest
        .split_once('/')
        .ok_or_else(|| WispError::usage("ssh URL must be ssh://[user@]host/path"))?;
    let (user, host) = if let Some((u, h)) = auth.split_once('@') {
        (Some(u.to_string()), h)
    } else {
        (None, auth)
    };
    Ok(RemoteTarget::Ssh(SshRemote {
        user,
        host: host.to_string(),
        path: PathBuf::from(format!("/{path}")),
    }))
}

/// Push `ref_name` to `target`.
pub fn push_remote(
    local: &mut Repository,
    target: &RemoteTarget,
    ref_name: &str,
    unlock: &Unlock,
) -> Result<Value> {
    match target {
        RemoteTarget::Local(p) => push(local, p, ref_name, unlock),
        RemoteTarget::Http(h) => http_push(local, h, ref_name),
        RemoteTarget::Ssh(s) => ssh_sync(local, s, ref_name, unlock, true),
        RemoteTarget::Stdio(s) => stdio_push(local, ref_name, s),
    }
}

/// Pull `ref_name` from `target`.
pub fn pull_remote(
    local: &mut Repository,
    target: &RemoteTarget,
    ref_name: &str,
    unlock: &Unlock,
) -> Result<Value> {
    pull_remote_named(local, target, ref_name, unlock, None)
}

/// Pull `ref_name` from `target`. When `remote_name` is a configured remote and the remote
/// speaks `wisp/v2`, the remote head is also recorded in the tracking ref
/// `<remote_name>/<ref_name>`.
pub fn pull_remote_named(
    local: &mut Repository,
    target: &RemoteTarget,
    ref_name: &str,
    unlock: &Unlock,
    remote_name: Option<&str>,
) -> Result<Value> {
    match target {
        RemoteTarget::Local(p) => pull(local, p, ref_name, unlock),
        RemoteTarget::Http(h) => http_pull(local, h, ref_name, unlock, remote_name),
        RemoteTarget::Ssh(s) => ssh_sync(local, s, ref_name, unlock, false),
        RemoteTarget::Stdio(s) => stdio_pull(local, ref_name, s, unlock),
    }
}

fn pack_url(base: &str) -> String {
    format!("{}/wisp/v1/pack.zst", base.trim_end_matches('/'))
}

fn with_http_auth(mut req: ureq::Request, url: &str) -> Result<ureq::Request> {
    if let Some(token) = crate::credentials::token_for_url(url)? {
        req = req.set("Authorization", &format!("Bearer {token}"));
    }
    Ok(req)
}

/// Turn a `wisp/v2` error response back into the error the server raised.
fn remote_error(what: &str, url: &str, status: u16, resp: ureq::Response) -> WispError {
    let text = resp.into_string().unwrap_or_default();
    if let Ok(v) = serde_json::from_str::<Value>(&text) {
        let e = &v["error"];
        if let (Some(code), Some(msg)) = (e["code"].as_str(), e["message"].as_str()) {
            if let Some(code) = ExitCode::from_name(code) {
                return WispError::new(code, format!("remote: {msg}"))
                    .with_details(e["details"].clone());
            }
        }
    }
    match status {
        401 => WispError::refused(format!(
            "{what} {url}: not signed in (run `wisp login <host>` or set WISP_HTTP_TOKEN)"
        ))
        .with_details(json!({ "code": "unauthenticated", "status": 401 })),
        403 => WispError::refused(format!("{what} {url}: forbidden"))
            .with_details(json!({ "code": "forbidden", "status": 403 })),
        404 => WispError::not_found(format!("{what} {url}: not found")),
        _ => WispError::internal(format!("{what} {url}: status {status}")),
    }
}

/// `GET /wisp/v2/info`. `Ok(None)` means the remote only speaks the v1 whole-pack routes.
pub fn http_info(base: &str) -> Result<Option<RemoteInfo>> {
    let url = format!(
        "{}{}",
        base.trim_end_matches('/'),
        crate::http::V2_INFO_PATH
    );
    match with_http_auth(ureq::get(&url), &url)?.call() {
        Ok(resp) => {
            let text = resp
                .into_string()
                .map_err(|e| WispError::internal(format!("http info {url}: {e}")))?;
            let info: RemoteInfo = serde_json::from_str(&text)
                .map_err(|e| WispError::internal(format!("http info {url}: {e}")))?;
            if info.protocol != V2_PROTOCOL {
                return Err(WispError::usage(format!(
                    "remote speaks wisp protocol {}; this build speaks {V2_PROTOCOL}",
                    info.protocol
                )));
            }
            Ok(Some(info))
        }
        Err(ureq::Error::Status(404, _)) | Err(ureq::Error::Status(405, _)) => Ok(None),
        Err(ureq::Error::Status(status, resp)) => {
            Err(remote_error("http info", &url, status, resp))
        }
        Err(e) => Err(WispError::internal(format!("http info {url}: {e}"))),
    }
}

fn http_fetch_pack(base: &str, ref_name: &str, have: &[String]) -> Result<Vec<u8>> {
    let mut url = format!(
        "{}{}?ref={}",
        base.trim_end_matches('/'),
        crate::http::V2_PACK_PATH,
        ref_name
    );
    if !have.is_empty() {
        url.push_str("&have=");
        url.push_str(&have.join(","));
    }
    let resp = match with_http_auth(ureq::get(&url), &url)?.call() {
        Ok(r) => r,
        Err(ureq::Error::Status(status, resp)) => {
            return Err(remote_error("http pull", &url, status, resp))
        }
        Err(e) => return Err(WispError::internal(format!("http pull {url}: {e}"))),
    };
    let mut body = Vec::new();
    resp.into_reader()
        .take(PackLimits::default().max_bytes + 1)
        .read_to_end(&mut body)
        .map_err(|e| WispError::internal(e.to_string()))?;
    Ok(body)
}

fn validate_ref_name(ref_name: &str) -> Result<()> {
    let ok = !ref_name.is_empty()
        && ref_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'));
    if ok {
        Ok(())
    } else {
        Err(WispError::usage(format!(
            "ref name {ref_name:?} cannot be sent to an http remote (use letters, digits, / - _ .)"
        )))
    }
}

fn http_push(local: &mut Repository, remote: &HttpRemote, ref_name: &str) -> Result<Value> {
    if let Some(info) = http_info(&remote.base)? {
        return http_push_v2(local, remote, ref_name, &info);
    }
    let body = pack_bytes(local)?;
    let url = pack_url(&remote.base);
    let resp = with_http_auth(
        ureq::put(&url).set("Content-Type", "application/zstd"),
        &url,
    )?
    .send_bytes(&body)
    .map_err(|e| WispError::internal(format!("http push {url}: {e}")))?;
    if !(200..300).contains(&resp.status()) {
        return Err(WispError::internal(format!(
            "http push {}: status {}",
            url,
            resp.status()
        )));
    }
    let head = Ledger::head(local.ledger.conn(), ref_name)?
        .ok_or_else(|| WispError::usage("ref has no head"))?;
    Ok(json!({
        "direction": "push",
        "transport": "https",
        "url": url,
        "ref": ref_name,
        "head": head.to_string(),
        "bytes": body.len(),
    }))
}

fn http_push_v2(
    local: &mut Repository,
    remote: &HttpRemote,
    ref_name: &str,
    info: &RemoteInfo,
) -> Result<Value> {
    validate_ref_name(ref_name)?;
    if info.repo_id != local.repo_id().to_string() {
        return Err(WispError::usage(format!(
            "repo id mismatch (local {}, remote {}); push only to a replica of this bundle",
            local.repo_id(),
            info.repo_id
        ))
        .with_details(json!({ "code": "repo_id_mismatch" })));
    }
    let head = Ledger::head(local.ledger.conn(), ref_name)?
        .ok_or_else(|| WispError::usage(format!("ref {ref_name} has no head")))?;
    let have: Vec<ChangesetId> = info.refs.values().filter_map(|h| h.parse().ok()).collect();
    let body = build_pack(local, &PackOptions { have })?;
    let url = format!(
        "{}{}?ref={}",
        remote.base.trim_end_matches('/'),
        crate::http::V2_PUSH_PATH,
        ref_name
    );
    let resp = match with_http_auth(
        ureq::post(&url).set("Content-Type", "application/zstd"),
        &url,
    )?
    .send_bytes(&body)
    {
        Ok(r) => r,
        Err(ureq::Error::Status(status, resp)) => {
            return Err(remote_error("http push", &url, status, resp))
        }
        Err(e) => return Err(WispError::internal(format!("http push {url}: {e}"))),
    };
    let text = resp
        .into_string()
        .map_err(|e| WispError::internal(format!("http push {url}: {e}")))?;
    let reply: Value = serde_json::from_str(&text)
        .map_err(|e| WispError::internal(format!("http push {url}: {e}")))?;
    Ok(json!({
        "direction": "push",
        "transport": "http-v2",
        "url": remote.base,
        "ref": ref_name,
        "head": head.to_string(),
        "bytes": body.len(),
        "remote": reply["data"],
    }))
}

fn http_pull(
    local: &mut Repository,
    remote: &HttpRemote,
    ref_name: &str,
    unlock: &Unlock,
    remote_name: Option<&str>,
) -> Result<Value> {
    if let Some(info) = http_info(&remote.base)? {
        validate_ref_name(ref_name)?;
        if info.repo_id != local.repo_id().to_string() {
            return Err(WispError::usage(format!(
                "repo id mismatch (local {}, remote {}); pull only from a replica of this bundle",
                local.repo_id(),
                info.repo_id
            ))
            .with_details(json!({ "code": "repo_id_mismatch" })));
        }
        let have: Vec<String> = Ledger::refs(local.ledger.conn())?
            .into_iter()
            .map(|(_, h)| h.to_string())
            .collect();
        let body = http_fetch_pack(&remote.base, ref_name, &have)?;
        let mut result = apply_pack(
            local,
            &body,
            ref_name,
            unlock,
            &AcceptAll,
            &Direction::Pull {
                tracking: remote_name.map(|n| format!("{n}/{ref_name}")),
            },
        )?;
        if let Some(o) = result.as_object_mut() {
            o.insert("direction".into(), json!("pull"));
            o.insert("transport".into(), json!("http-v2"));
            o.insert("url".into(), json!(remote.base));
        }
        return Ok(result);
    }
    let url = pack_url(&remote.base);
    let resp = with_http_auth(ureq::get(&url), &url)?
        .call()
        .map_err(|e| WispError::internal(format!("http pull {url}: {e}")))?;
    if resp.status() != 200 {
        return Err(WispError::internal(format!(
            "http pull {}: status {}",
            url,
            resp.status()
        )));
    }
    let mut body = Vec::new();
    resp.into_reader()
        .read_to_end(&mut body)
        .map_err(|e| WispError::internal(e.to_string()))?;
    apply_pack_bytes(local, &body, unlock)?;
    if Ledger::head(local.ledger.conn(), ref_name)?.is_some() {
        apply::rebuild_hot(local, ref_name)?;
    }
    let head = Ledger::head(local.ledger.conn(), ref_name)?;
    Ok(json!({
        "direction": "pull",
        "transport": "https",
        "url": url,
        "ref": ref_name,
        "head": head.map(|h| h.to_string()),
        "bytes": body.len(),
    }))
}

/// Inputs to [`clone_remote`].
#[derive(Clone, Debug)]
pub struct CloneOptions {
    /// Ref to pull and check out.
    pub ref_name: String,
    /// Name recorded for the source in the new bundle's remotes.
    pub origin: String,
    /// Keys directory for an encrypted bundle (as written by `wisp backup --with-keys`).
    pub keys: Option<PathBuf>,
}

impl Default for CloneOptions {
    fn default() -> Self {
        CloneOptions {
            ref_name: wisp_engine::MAIN_REF.to_string(),
            origin: "origin".to_string(),
            keys: None,
        }
    }
}

/// Directory name `wisp clone` uses when none is given: the last path segment of the URL.
pub fn default_clone_dir(url: &str) -> Result<PathBuf> {
    let trimmed = url.trim().trim_end_matches('/');
    let last = trimmed
        .rsplit(['/', ':'])
        .next()
        .unwrap_or("")
        .trim_end_matches(".wisp");
    if last.is_empty() || last == "." || last == ".." || last.contains("//") {
        return Err(WispError::usage(
            "cannot derive a directory name from the URL; pass one",
        ));
    }
    Ok(PathBuf::from(last))
}

fn ensure_empty_dest(dest: &Path) -> Result<()> {
    if dest.exists() {
        let empty = dest.is_dir() && std::fs::read_dir(dest)?.next().is_none();
        if !empty {
            return Err(WispError::usage(format!(
                "destination {} exists and is not an empty directory",
                dest.display()
            )));
        }
    }
    std::fs::create_dir_all(dest)?;
    Ok(())
}

fn replace_keys(wisp_dir: &Path, from: &Path) -> Result<()> {
    if !from.join("keystore.db").is_file() {
        return Err(WispError::usage(format!(
            "{} has no keystore.db",
            from.display()
        )));
    }
    let keys = wisp_dir.join("keys");
    if keys.exists() {
        std::fs::remove_dir_all(&keys)?;
    }
    std::fs::create_dir_all(&keys)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        if e.path().is_file() {
            std::fs::copy(e.path(), keys.join(e.file_name()))?;
        }
    }
    Ok(())
}

/// `wisp clone`: create a new replica of the bundle at `url` in `dest`, pull `ref_name`,
/// check it out, and record the source as a remote.
///
/// Works with local paths and `file://` (keys are copied from the source) and with
/// `http(s)://` remotes that speak `wisp/v2`. A plain bundle's pack carries its scope keys; an
/// encrypted bundle needs `options.keys`.
pub fn clone_remote(
    url: &str,
    dest: &Path,
    unlock: &Unlock,
    options: &CloneOptions,
) -> Result<Value> {
    let target = parse_remote_url(url)?;
    let ref_name = options.ref_name.as_str();
    let (mut repo, sync, recorded_url) = match &target {
        RemoteTarget::Local(src) => {
            ensure_empty_dest(dest)?;
            let mut repo = init_trusted_replica(dest, src, unlock)?;
            let sync = pull(&mut repo, src, ref_name, unlock)?;
            (repo, sync, src.display().to_string())
        }
        RemoteTarget::Http(h) => {
            let info = http_info(&h.base)?.ok_or_else(|| {
                WispError::usage(
                    "this remote only serves whole packs (wisp/v1); clone needs a wisp/v2 remote",
                )
            })?;
            validate_ref_name(ref_name)?;
            let profile = wisp_profile::by_id(&info.profile).ok_or_else(|| {
                WispError::usage(format!("remote uses unknown profile {}", info.profile))
            })?;
            let encrypt = info.storage == "encrypted";
            if encrypt && options.keys.is_none() {
                return Err(WispError::new(
                    ExitCode::KeyUnavailable,
                    "this bundle is encrypted and the remote does not hold its keys; pass --keys <dir>",
                )
                .with_details(json!({ "code": "keys_required" })));
            }
            let repo_id: RepoId = info
                .repo_id
                .parse()
                .map_err(|_| WispError::internal("remote sent a bad repo id"))?;
            let repo_scope: ScopeId = info
                .repo_scope
                .parse()
                .map_err(|_| WispError::internal("remote sent a bad repo scope"))?;
            let body = http_fetch_pack(&h.base, ref_name, &[])?;

            if let Some(k) = &options.keys {
                if !k.join("keystore.db").is_file() {
                    return Err(WispError::usage(format!(
                        "{} has no keystore.db",
                        k.display()
                    )));
                }
            }
            ensure_empty_dest(dest)?;
            // Create the skeleton as a plain repository and close it before the identity and
            // storage mode are rewritten, so no background worker sees a half-made replica.
            let fresh = Repository::init_with(
                dest,
                profile.okf_version(),
                &Unlock::default(),
                wisp_engine::InitOptions { encrypt: false },
            )?;
            let wisp_dir = fresh.wisp_dir.clone();
            drop(fresh);
            let manifest_path = wisp_dir.join("manifest.toml");
            let mut manifest = wisp_engine::manifest::Manifest::load(&manifest_path)?;
            manifest.repo.id = repo_id;
            manifest.repo.scope = Some(repo_scope);
            manifest.track.only = info.track_only.clone();
            manifest.repo.storage = Some(if encrypt {
                wisp_engine::PayloadStorage::Encrypted
            } else {
                wisp_engine::PayloadStorage::Plain
            });
            manifest.save(&manifest_path)?;
            match &options.keys {
                Some(k) => replace_keys(&wisp_dir, k)?,
                None => {
                    if !crate::v2::adopt_pack_keys(&wisp_dir, &body)? {
                        return Err(WispError::new(
                            ExitCode::KeyUnavailable,
                            "the remote's pack carries no scope keys; pass --keys <dir>",
                        )
                        .with_details(json!({ "code": "keys_required" })));
                    }
                }
            }
            let mut repo = Repository::open(dest, unlock)?;
            let sync = apply_pack(
                &mut repo,
                &body,
                ref_name,
                unlock,
                &AcceptAll,
                &Direction::Pull {
                    tracking: Some(format!("{}/{ref_name}", options.origin)),
                },
            )?;
            (repo, sync, h.base.clone())
        }
        RemoteTarget::Ssh(_) | RemoteTarget::Stdio(_) => {
            return Err(WispError::usage(
                "clone supports local paths, file:// and http(s):// remotes",
            ))
        }
    };
    let idx = wisp_engine::checkout::checkout(&mut repo, ref_name, None, false, false)?;
    repo.manifest.remotes.retain(|r| r.name != options.origin);
    repo.manifest
        .remotes
        .push(wisp_engine::manifest::RemoteSection {
            name: options.origin.clone(),
            url: recorded_url.clone(),
            trusted: matches!(target, RemoteTarget::Local(_)),
        });
    repo.manifest.save(&repo.wisp_dir.join("manifest.toml"))?;
    Ok(json!({
        "root": dest.display().to_string(),
        "repo": repo.repo_id().to_string(),
        "ref": ref_name,
        "head": idx.head.map(|h| h.to_string()),
        "files": idx.files.len(),
        "remote": { "name": options.origin, "url": recorded_url },
        "storage": if repo.payloads_encrypted() { "encrypted" } else { "plain" },
        "sync": sync,
    }))
}

fn ssh_dest(s: &SshRemote) -> String {
    match &s.user {
        Some(u) => format!("{}@{}", u, s.host),
        None => s.host.clone(),
    }
}

/// Rsync the bundle directory to/from a remote path (requires `rsync` and `ssh` on PATH).
fn ssh_sync(
    local: &mut Repository,
    remote: &SshRemote,
    ref_name: &str,
    unlock: &Unlock,
    is_push: bool,
) -> Result<Value> {
    let staging = tempfile::tempdir()?;
    let bundle = staging.path().join("bundle");
    std::fs::create_dir_all(&bundle)?;
    let dest = ssh_dest(remote);
    let remote_spec = format!(
        "{}:{}/",
        dest,
        remote.path.to_string_lossy().trim_end_matches('/')
    );
    if is_push {
        init_trusted_replica(&bundle, &local.root, unlock)?;
        push(local, &bundle, ref_name, unlock)?;
        rsync(&bundle, &remote_spec, true)?;
        Ok(json!({
            "direction": "push",
            "transport": "ssh",
            "host": remote.host,
            "path": remote.path.display().to_string(),
            "ref": ref_name,
        }))
    } else {
        rsync(&bundle, &remote_spec, false)?;
        pull(local, &bundle, ref_name, unlock)?;
        Ok(json!({
            "direction": "pull",
            "transport": "ssh",
            "host": remote.host,
            "path": remote.path.display().to_string(),
            "ref": ref_name,
        }))
    }
}

fn rsync(local_bundle: &Path, remote_spec: &str, to_remote: bool) -> Result<()> {
    let mut cmd = Command::new("rsync");
    cmd.arg("-az").arg("-e").arg("ssh");
    if to_remote {
        cmd.arg(format!("{}/", local_bundle.display()))
            .arg(remote_spec);
    } else {
        cmd.arg(remote_spec)
            .arg(format!("{}/", local_bundle.display()));
    }
    let out = cmd
        .output()
        .map_err(|e| WispError::internal(format!("rsync: {e}")))?;
    if !out.status.success() {
        return Err(WispError::internal(format!(
            "rsync failed: {}",
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_stdio_remote_url() {
        let t = parse_remote_url("stdio://ssh host wisp serve --stdio").unwrap();
        match t {
            RemoteTarget::Stdio(s) => assert_eq!(s.shell, "ssh host wisp serve --stdio"),
            _ => panic!("expected stdio"),
        }
        let t = parse_remote_url("stdio:./wisp serve --stdio").unwrap();
        match t {
            RemoteTarget::Stdio(s) => assert_eq!(s.shell, "./wisp serve --stdio"),
            _ => panic!("expected stdio"),
        }
    }
}
