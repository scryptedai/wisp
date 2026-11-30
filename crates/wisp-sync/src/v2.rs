//! Replay exchange (`wisp/v2`): a pack is staged as a replica and replayed, never copied over
//! the destination's cold tier.
//!
//! A v2 pack is a `.tar.zst` with four kinds of member under `wisp-cold/`:
//! `pack.json` ([`PackMeta`]), `ledger.db` (a `VACUUM INTO` snapshot), `payloads/ab/<id>`, and,
//! for plain repositories only, `keys/keystore.db` (scope keys; never signing seeds).
//!
//! The receiver extracts the pack into a temporary replica, checks it, and runs the same
//! changeset replay as trusted local-path sync ([`crate::pull`]). Refs move by fast-forward
//! only. See `docs/HUB.md`.

use crate::local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use tar::{Archive, Builder};
use wisp_engine::repo::{Repository, Unlock};
use wisp_engine::PayloadStorage;
use wisp_model::*;
use wisp_store::Ledger;
use zstd::stream::{read::Decoder, write::Encoder};

/// Protocol number advertised by `GET /wisp/v2/info` and written into every v2 pack.
pub const V2_PROTOCOL: u32 = 2;

const PACK_ROOT: &str = "wisp-cold";
const META_NAME: &str = "pack.json";
const DEFAULT_MAX_PACK_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const DEFAULT_MAX_PACK_ENTRIES: usize = 2_000_000;
const MAX_META_BYTES: u64 = 1024 * 1024;

/// What a replica says about itself before any pack moves (`GET /wisp/v2/info`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteInfo {
    /// Always [`V2_PROTOCOL`] for this build.
    pub protocol: u32,
    /// Repository identity; replicas of one bundle share it.
    pub repo_id: String,
    /// The repository scope id recorded at `wisp init`.
    pub repo_scope: String,
    /// Profile id (for example `okf-0.2`).
    pub profile: String,
    /// On-disk format marker from the manifest.
    pub format: u32,
    /// `plain` or `encrypted`.
    pub storage: String,
    /// Ref name to head changeset id.
    pub refs: BTreeMap<String, String>,
    /// Feature names a client may rely on (`thin-pack`, `replay`, `fast-forward-only`).
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// The sender's `[track] only` globs: the files the bundle is made of when it lives
    /// inside a larger directory. A clone adopts them. Empty when every markdown file
    /// under the root belongs to the bundle.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub track_only: Vec<String>,
}

/// `pack.json`: the header of a v2 pack.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackMeta {
    /// Always `2`.
    pub pack_version: u32,
    /// The sender's identity and ref heads when the pack was built.
    #[serde(flatten)]
    pub info: RemoteInfo,
    /// True when `keys/keystore.db` is in the pack (plain repositories).
    pub keys_included: bool,
    /// True when payload files were limited to what the receiver lacks.
    pub thin: bool,
    /// The receiver heads the sender built the pack against.
    #[serde(default)]
    pub have: Vec<String>,
    /// Number of payload files in the pack.
    pub payload_files: usize,
}

/// Inputs to [`build_pack`].
#[derive(Clone, Debug, Default)]
pub struct PackOptions {
    /// Heads the receiver already holds. Payloads of changesets reachable from them are left
    /// out (a thin pack). Empty means a full pack.
    pub have: Vec<ChangesetId>,
}

/// Size limits applied while a pack is extracted.
#[derive(Clone, Copy, Debug)]
pub struct PackLimits {
    /// Largest total of extracted bytes (`WISP_MAX_PACK_BYTES`, default 4 GiB).
    pub max_bytes: u64,
    /// Largest number of archive members.
    pub max_entries: usize,
}

impl Default for PackLimits {
    fn default() -> Self {
        let max_bytes = std::env::var("WISP_MAX_PACK_BYTES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_MAX_PACK_BYTES);
        PackLimits {
            max_bytes,
            max_entries: DEFAULT_MAX_PACK_ENTRIES,
        }
    }
}

/// What a receiver knows about an incoming push before any record is written.
pub struct ReceiveContext<'a> {
    /// The staged pack, opened as a replica.
    pub incoming: &'a Repository,
    /// The repository that would be updated.
    pub target: &'a Repository,
    /// The ref being pushed.
    pub ref_name: &'a str,
    /// The target's head for the ref, if it has one.
    pub old_head: Option<ChangesetId>,
    /// The head the push would move the ref to.
    pub new_head: ChangesetId,
    /// Changesets reachable from `new_head` that the target does not hold.
    pub new_changesets: &'a [ChangesetId],
    /// Size of the pack as received.
    pub pack_bytes: usize,
}

/// A check run on every push before it is replayed. Returning an error refuses the push and
/// leaves the target untouched.
pub trait PreReceive {
    /// Inspect the push; `Err` refuses it.
    fn check(&self, ctx: &ReceiveContext<'_>) -> Result<()>;
}

/// Accepts every push that passes the built-in checks.
pub struct AcceptAll;

impl PreReceive for AcceptAll {
    fn check(&self, _ctx: &ReceiveContext<'_>) -> Result<()> {
        Ok(())
    }
}

/// Refuses a push unless every new changeset carries a signature that verifies against the
/// public key registered for its actor (exit 4, `error.details.code = "unsigned_changeset"` or
/// `"bad_signature"`).
pub struct RequireSignatures;

impl PreReceive for RequireSignatures {
    fn check(&self, ctx: &ReceiveContext<'_>) -> Result<()> {
        let conn = ctx.incoming.ledger.conn();
        for id in ctx.new_changesets {
            let Some(row) = Ledger::get_changeset(conn, *id)? else {
                continue;
            };
            let cs = row.changeset;
            let refuse = |code: &str, msg: &str| {
                WispError::refused(format!("{msg} ({})", cs.id)).with_details(json!({
                    "code": code,
                    "rule": "require_signatures",
                    "changeset": cs.id.to_string(),
                }))
            };
            let Some(sig) = &cs.sig else {
                return Err(refuse("unsigned_changeset", "changeset is not signed"));
            };
            let pk = Ledger::actor(conn, cs.actor_id)?
                .and_then(|a| a.public_key.map(|k| (a.scope, k)))
                .and_then(|(scope, k)| ctx.incoming.read_payload(scope, &k).ok().flatten());
            let Some(pk) = pk else {
                return Err(refuse(
                    "bad_signature",
                    "actor has no registered public key",
                ));
            };
            if !wisp_crypto::sig::verify(&pk, &cs.digest, sig) {
                return Err(refuse("bad_signature", "signature does not verify"));
            }
        }
        Ok(())
    }
}

impl PreReceive for Vec<Box<dyn PreReceive + Send + Sync>> {
    fn check(&self, ctx: &ReceiveContext<'_>) -> Result<()> {
        for h in self {
            h.check(ctx)?;
        }
        Ok(())
    }
}

/// How an applied pack treats the destination ref.
#[derive(Clone, Debug)]
pub enum Direction {
    /// A client applying a pack it pulled. `tracking` names a ref (for example `origin/main`)
    /// that records the remote head even when the local ref has diverged.
    Pull {
        /// Remote-tracking ref to update, when the remote has a configured name.
        tracking: Option<String>,
    },
    /// A server applying a pack a client pushed.
    Receive,
}

fn storage_name(s: PayloadStorage) -> &'static str {
    match s {
        PayloadStorage::Plain => "plain",
        PayloadStorage::Encrypted => "encrypted",
    }
}

/// Describe `repo` for a peer: identity, storage mode, and ref heads.
pub fn remote_info(repo: &Repository) -> Result<RemoteInfo> {
    let refs = Ledger::refs(repo.ledger.conn())?
        .into_iter()
        .map(|(n, h)| (n, h.to_string()))
        .collect();
    Ok(RemoteInfo {
        protocol: V2_PROTOCOL,
        repo_id: repo.repo_id().to_string(),
        repo_scope: repo.repo_scope().to_string(),
        profile: repo.profile.id().to_string(),
        format: repo.manifest.repo.format,
        storage: storage_name(repo.payload_storage()).to_string(),
        refs,
        capabilities: vec![
            "replay".to_string(),
            "thin-pack".to_string(),
            "fast-forward-only".to_string(),
        ],
        track_only: repo.manifest.track.only.clone(),
    })
}

fn internal(e: impl std::fmt::Display) -> WispError {
    WispError::internal(e.to_string())
}

fn invalid_pack(msg: impl Into<String>) -> WispError {
    WispError::new(ExitCode::Validation, msg).with_details(json!({ "code": "invalid_pack" }))
}

/// Ids reachable from any of `heads` that this ledger holds.
fn closure_ids(conn: &rusqlite::Connection, heads: &[ChangesetId]) -> Result<HashSet<ChangesetId>> {
    let mut seen = HashSet::new();
    let mut stack: Vec<ChangesetId> = heads.to_vec();
    while let Some(id) = stack.pop() {
        if seen.contains(&id) {
            continue;
        }
        let Some(row) = Ledger::get_changeset(conn, id)? else {
            continue;
        };
        seen.insert(id);
        if let Some(b) = row.changeset.based_on {
            stack.push(b);
        }
        stack.extend(row.changeset.parents.iter().copied());
    }
    Ok(seen)
}

/// Relative payload paths a thin pack must carry, or `None` for all of them.
fn wanted_payloads(repo: &Repository, have: &[ChangesetId]) -> Result<Option<HashSet<String>>> {
    if have.is_empty() {
        return Ok(None);
    }
    let conn = repo.ledger.conn();
    let known = closure_ids(conn, have)?;
    if known.is_empty() {
        return Ok(None);
    }
    let mut out = HashSet::new();
    let mut want = |p: &PayloadRef| {
        out.insert(Ledger::payload_rel_path(p.id));
    };
    for a in Ledger::actors(conn)? {
        want(&a.name);
        if let Some(pk) = &a.public_key {
            want(pk);
        }
    }
    for (_, label) in Ledger::groups(conn)? {
        want(&label);
    }
    for row in Ledger::changesets(conn)? {
        if known.contains(&row.changeset.id) {
            continue;
        }
        if let Some(m) = &row.changeset.message {
            want(m);
        }
        for c in Ledger::changes_of(conn, row.changeset.id)? {
            if let Some(p) = &c.payload {
                want(p);
            }
            if let Some(p) = &c.note {
                want(p);
            }
        }
    }
    Ok(Some(out))
}

fn append_bytes<W: Write>(tar: &mut Builder<W>, rel: &str, bytes: &[u8]) -> Result<()> {
    let mut h = tar::Header::new_gnu();
    h.set_size(bytes.len() as u64);
    h.set_mode(0o600);
    h.set_cksum();
    tar.append_data(&mut h, format!("{PACK_ROOT}/{rel}"), bytes)
        .map_err(internal)
}

fn append_file<W: Write>(tar: &mut Builder<W>, rel: &str, abs: &Path) -> Result<()> {
    tar.append_path_with_name(abs, format!("{PACK_ROOT}/{rel}"))
        .map_err(internal)
}

/// Build a v2 pack of `repo`. With `opts.have` set, payload files the receiver already holds
/// are left out.
pub fn build_pack(repo: &mut Repository, opts: &PackOptions) -> Result<Vec<u8>> {
    repo.flush_cold_payloads()?;
    repo.flush_materialize()?;
    let tmp = tempfile::tempdir()?;

    let snapshot = tmp.path().join("ledger.db");
    repo.ledger
        .conn()
        .execute("VACUUM INTO ?1", [snapshot.to_string_lossy().as_ref()])
        .map_err(|e| WispError::internal(format!("ledger snapshot: {e}")))?;

    let plain = repo.payload_storage() == PayloadStorage::Plain;
    let keys_snapshot = tmp.path().join("keystore.db");
    if plain {
        let ks = wisp_crypto::Keystore::open_plain(&keys_snapshot)?;
        for s in Ledger::all_scopes(repo.ledger.conn())? {
            if s.shredded {
                continue;
            }
            if let Some(w) = repo.keystore.wrapped_blob(s.id)? {
                ks.put_wrapped(s.id, &w)?;
            }
        }
        ks.checkpoint()?;
    }

    let wanted = wanted_payloads(repo, &opts.have)?;
    let payloads_dir = repo.ledger.payloads_dir();
    let mut payload_files: Vec<(String, PathBuf)> = Vec::new();
    if payloads_dir.is_dir() {
        for shard in std::fs::read_dir(&payloads_dir)? {
            let shard = shard?;
            if !shard.path().is_dir() {
                continue;
            }
            for f in std::fs::read_dir(shard.path())? {
                let f = f?;
                let rel = format!(
                    "{}/{}",
                    shard.file_name().to_string_lossy(),
                    f.file_name().to_string_lossy()
                );
                if wanted.as_ref().map(|w| w.contains(&rel)).unwrap_or(true) {
                    payload_files.push((rel, f.path()));
                }
            }
        }
    }
    payload_files.sort();

    let meta = PackMeta {
        pack_version: V2_PROTOCOL,
        info: remote_info(repo)?,
        keys_included: plain,
        thin: wanted.is_some(),
        have: opts.have.iter().map(|h| h.to_string()).collect(),
        payload_files: payload_files.len(),
    };

    let out = tmp.path().join("pack.tar.zst");
    {
        let enc = Encoder::new(File::create(&out)?, 3)?;
        let mut tar = Builder::new(enc);
        append_bytes(&mut tar, META_NAME, &serde_json::to_vec(&meta)?)?;
        append_file(&mut tar, "ledger.db", &snapshot)?;
        if plain {
            append_file(&mut tar, "keys/keystore.db", &keys_snapshot)?;
        }
        for (rel, abs) in &payload_files {
            append_file(&mut tar, &format!("payloads/{rel}"), abs)?;
        }
        let enc = tar.into_inner().map_err(internal)?;
        enc.finish().map_err(internal)?;
    }
    let mut buf = Vec::new();
    File::open(&out)?.read_to_end(&mut buf)?;
    Ok(buf)
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The only member paths a v2 pack may contain.
fn allowed_member(rel: &Path) -> bool {
    let parts: Vec<String> = rel
        .components()
        .map(|c| match c {
            Component::Normal(s) => s.to_string_lossy().to_string(),
            _ => "\u{0}".to_string(),
        })
        .collect();
    match parts.as_slice() {
        [one] => one == META_NAME || one == "ledger.db",
        [k, f] if k == "keys" => f == "keystore.db",
        [p, shard, id] if p == "payloads" => {
            is_hex(shard, 2) && is_hex(id, 32) && id.starts_with(shard.as_str())
        }
        _ => false,
    }
}

/// Extract a v2 pack into `wisp_dir` (a staging `.wisp/`), enforcing member names and limits.
fn extract_pack(bytes: &[u8], wisp_dir: &Path, limits: PackLimits) -> Result<PackMeta> {
    let dec = Decoder::new(bytes).map_err(|e| invalid_pack(format!("pack is not zstd: {e}")))?;
    let mut archive = Archive::new(dec);
    let mut total: u64 = 0;
    let mut count: usize = 0;
    let mut meta: Option<PackMeta> = None;
    let entries = archive
        .entries()
        .map_err(|e| invalid_pack(format!("pack is not a tar archive: {e}")))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| invalid_pack(format!("pack member: {e}")))?;
        count += 1;
        if count > limits.max_entries {
            return Err(invalid_pack("pack has too many members"));
        }
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            continue;
        }
        if !kind.is_file() {
            return Err(invalid_pack("pack members must be regular files"));
        }
        let path = entry
            .path()
            .map_err(|e| invalid_pack(format!("pack member path: {e}")))?
            .to_path_buf();
        let rel = path
            .strip_prefix(PACK_ROOT)
            .map_err(|_| invalid_pack(format!("illegal pack member {}", path.display())))?
            .to_path_buf();
        if !allowed_member(&rel) {
            return Err(invalid_pack(format!(
                "illegal pack member {}",
                path.display()
            )));
        }
        let remaining = limits.max_bytes.saturating_sub(total);
        if rel == Path::new(META_NAME) {
            if remaining < MAX_META_BYTES {
                return Err(
                    invalid_pack("pack exceeds the size limit").with_details(json!({
                        "code": "pack_too_large",
                        "max_bytes": limits.max_bytes,
                    })),
                );
            }
            let mut buf = Vec::new();
            (&mut entry)
                .take(remaining.min(MAX_META_BYTES) + 1)
                .read_to_end(&mut buf)
                .map_err(internal)?;
            if buf.len() as u64 > MAX_META_BYTES {
                return Err(invalid_pack("pack.json is too large"));
            }
            if buf.len() as u64 > remaining {
                return Err(
                    invalid_pack("pack exceeds the size limit").with_details(json!({
                        "code": "pack_too_large",
                        "max_bytes": limits.max_bytes,
                    })),
                );
            }
            total += buf.len() as u64;
            meta = Some(
                serde_json::from_slice(&buf)
                    .map_err(|e| invalid_pack(format!("pack.json: {e}")))?,
            );
            continue;
        }
        let out = wisp_dir.join(&rel);
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut f = File::create(&out)?;
        let n = std::io::copy(&mut (&mut entry).take(remaining + 1), &mut f).map_err(internal)?;
        if n > remaining {
            return Err(
                invalid_pack("pack exceeds the size limit").with_details(json!({
                    "code": "pack_too_large",
                    "max_bytes": limits.max_bytes,
                })),
            );
        }
        total += n;
    }
    let meta = meta.ok_or_else(|| invalid_pack("pack has no pack.json (not a v2 pack)"))?;
    if meta.pack_version != V2_PROTOCOL {
        return Err(invalid_pack(format!(
            "pack version {} is not supported",
            meta.pack_version
        )));
    }
    if !wisp_dir.join("ledger.db").is_file() {
        return Err(invalid_pack("pack has no ledger.db"));
    }
    Ok(meta)
}

fn normalize_sql(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Refuse a staged ledger that carries code this build did not write: any view, or any
/// trigger whose text differs from the destination's own.
fn guard_ledger_schema(staged: &Path, reference: &rusqlite::Connection) -> Result<()> {
    let refuse = |what: String| {
        WispError::new(ExitCode::Validation, what).with_details(json!({ "code": "pack_schema" }))
    };
    let conn =
        rusqlite::Connection::open_with_flags(staged, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| refuse(format!("pack ledger does not open: {e}")))?;
    let _ = conn.execute_batch("PRAGMA trusted_schema = OFF;");
    let check: String = conn
        .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
        .map_err(|e| refuse(format!("pack ledger failed its integrity check: {e}")))?;
    if check != "ok" {
        return Err(refuse(format!(
            "pack ledger failed its integrity check: {check}"
        )));
    }
    let load = |c: &rusqlite::Connection| -> Result<Vec<(String, String, String)>> {
        let mut st = c
            .prepare(
                "SELECT type, name, COALESCE(sql, '') FROM sqlite_master \
                 WHERE type IN ('view', 'trigger')",
            )
            .map_err(internal)?;
        let rows = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(internal)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(internal)?;
        Ok(rows)
    };
    let ours: HashSet<(String, String)> = load(reference)?
        .into_iter()
        .filter(|(t, _, _)| t == "trigger")
        .map(|(_, n, s)| (n, normalize_sql(&s)))
        .collect();
    for (kind, name, sql) in load(&conn)? {
        if kind == "view" {
            return Err(refuse(format!("pack ledger defines a view ({name})")));
        }
        if !ours.contains(&(name.clone(), normalize_sql(&sql))) {
            return Err(refuse(format!(
                "pack ledger trigger {name} does not match this build of wisp"
            )));
        }
    }
    Ok(())
}

struct Staging {
    _dir: tempfile::TempDir,
    root: PathBuf,
    meta: PackMeta,
}

/// Copy the destination keystore (not signing seeds) so the staged replica opens with the
/// same keys. Used when the pack carries none (encrypted repositories).
fn copy_keys(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        if e.path().is_file() {
            std::fs::copy(e.path(), dst.join(e.file_name()))?;
        }
    }
    Ok(())
}

fn stage_pack(dst: &Repository, bytes: &[u8]) -> Result<Staging> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("bundle");
    let wisp = root.join(".wisp");
    for d in ["payloads", "keys", "cache", "worktrees"] {
        std::fs::create_dir_all(wisp.join(d))?;
    }
    let meta = extract_pack(bytes, &wisp, PackLimits::default())?;
    if meta.info.repo_id != dst.repo_id().to_string() {
        return Err(WispError::usage(format!(
            "repo id mismatch (pack {}, this repository {}); a pack applies only to replicas of the same bundle",
            meta.info.repo_id,
            dst.repo_id()
        ))
        .with_details(json!({ "code": "repo_id_mismatch" })));
    }
    let storage = storage_name(dst.payload_storage());
    if meta.info.storage != storage {
        return Err(WispError::usage(format!(
            "storage mode mismatch (pack {}, this repository {storage})",
            meta.info.storage
        ))
        .with_details(json!({ "code": "storage_mismatch" })));
    }
    guard_ledger_schema(&wisp.join("ledger.db"), dst.ledger.conn())?;
    if !wisp.join("keys/keystore.db").is_file() {
        dst.keystore.checkpoint()?;
        copy_keys(&dst.wisp_dir.join("keys"), &wisp.join("keys"))?;
    }
    let mut manifest = dst.manifest.clone();
    manifest.repo.format = meta.info.format;
    manifest.runtime.enabled = false;
    manifest.materialize.enabled = false;
    manifest.remotes.clear();
    manifest.subscribers.clear();
    manifest.save(&wisp.join("manifest.toml"))?;
    Ok(Staging {
        _dir: dir,
        root,
        meta,
    })
}

fn non_fast_forward(ref_name: &str, ours: ChangesetId, theirs: ChangesetId) -> WispError {
    WispError::new(
        ExitCode::Conflict,
        format!("non-fast-forward update of {ref_name} (pull and merge first)"),
    )
    .with_details(json!({
        "code": "non_fast_forward",
        "ref": ref_name,
        "remote_head": ours.to_string(),
        "pushed_head": theirs.to_string(),
    }))
}

/// Apply a v2 pack to `dst` for `ref_name` by replay.
///
/// The ref moves only by fast-forward. A push ([`Direction::Receive`]) that is not a
/// fast-forward is refused with exit 3 before anything is written. A pull into a diverged ref
/// still fetches the remote's records, records the remote head in the tracking ref, and
/// returns exit 3 with `error.details.code = "diverged"`.
pub fn apply_pack(
    dst: &mut Repository,
    bytes: &[u8],
    ref_name: &str,
    unlock: &Unlock,
    hooks: &dyn PreReceive,
    direction: &Direction,
) -> Result<Value> {
    let staging = stage_pack(dst, bytes)?;
    let old_head = Ledger::head(dst.ledger.conn(), ref_name)?;
    let (new_head, fast_forward, behind) = {
        let src = Repository::open(&staging.root, unlock)?;
        let conn = src.ledger.conn();
        let new_head = Ledger::head(conn, ref_name)?.ok_or_else(|| {
            WispError::not_found(format!("ref {ref_name} has no head in the pack"))
        })?;
        let incoming = closure_ids(conn, &[new_head])?;
        let fast_forward = match old_head {
            None => true,
            Some(h) => incoming.contains(&h),
        };
        // The destination already holds the incoming head and is ahead of it.
        let behind = !fast_forward
            && old_head
                .map(|h| local::is_ancestor(dst.ledger.conn(), new_head, h))
                .transpose()?
                .unwrap_or(false);
        if matches!(direction, Direction::Receive) {
            if !fast_forward {
                return Err(non_fast_forward(
                    ref_name,
                    old_head.unwrap_or(new_head),
                    new_head,
                ));
            }
            let mut new_changesets = Vec::new();
            for row in Ledger::changesets(src.ledger.conn())? {
                let id = row.changeset.id;
                if Ledger::get_changeset(dst.ledger.conn(), id)?.is_none() {
                    new_changesets.push(id);
                }
            }
            new_changesets.sort();
            hooks.check(&ReceiveContext {
                incoming: &src,
                target: dst,
                ref_name,
                old_head,
                new_head,
                new_changesets: &new_changesets,
                pack_bytes: bytes.len(),
            })?;
        }
        (new_head, fast_forward, behind)
    };

    let tracking = match direction {
        Direction::Pull { tracking } => tracking.clone(),
        Direction::Receive => None,
    };
    let mut result = if fast_forward {
        local::pull(dst, &staging.root, ref_name, unlock)?
    } else {
        local::fetch(dst, &staging.root, unlock)?
    };
    if let Some(t) = &tracking {
        Ledger::set_head(dst.ledger.conn(), t, new_head)?;
    }
    if result["ref_updated"].as_bool() == Some(true) {
        // Refresh managed checkouts of this ref, as a fast-forward merge does.
        dst.schedule_materialize_full(ref_name)?;
    }
    let status = if !fast_forward && !behind {
        "diverged"
    } else if behind {
        "local_ahead"
    } else if result["ref_updated"].as_bool() == Some(true) {
        "fast_forward"
    } else {
        "up_to_date"
    };
    if let Some(o) = result.as_object_mut() {
        o.insert("protocol".into(), json!(V2_PROTOCOL));
        o.insert("ref".into(), json!(ref_name));
        o.insert("status".into(), json!(status));
        o.insert("remote_head".into(), json!(new_head.to_string()));
        o.insert("thin".into(), json!(staging.meta.thin));
        o.insert("payload_files".into(), json!(staging.meta.payload_files));
        o.insert("bytes".into(), json!(bytes.len()));
        if let Some(t) = &tracking {
            o.insert("tracking_ref".into(), json!(t));
        }
    }
    if status == "diverged" {
        let local_head = old_head.map(|h| h.to_string());
        let hint = match &tracking {
            Some(t) => format!("run `wisp merge {t}` and push again"),
            None => format!("merge changeset {new_head} into {ref_name} and push again"),
        };
        return Err(WispError::new(
            ExitCode::Conflict,
            format!("{ref_name} has diverged from the remote; the remote's records were fetched"),
        )
        .with_details(json!({
            "code": "diverged",
            "ref": ref_name,
            "local_head": local_head,
            "remote_head": new_head.to_string(),
            "tracking_ref": tracking,
            "hint": hint,
            "fetch": result,
        })));
    }
    Ok(result)
}

/// Read `pack.json` from a v2 pack without extracting the rest.
pub fn read_pack_meta(bytes: &[u8]) -> Result<PackMeta> {
    let dec = Decoder::new(bytes).map_err(|e| invalid_pack(format!("pack is not zstd: {e}")))?;
    let mut archive = Archive::new(dec);
    for entry in archive
        .entries()
        .map_err(|e| invalid_pack(format!("pack is not a tar archive: {e}")))?
    {
        let mut entry = entry.map_err(|e| invalid_pack(format!("pack member: {e}")))?;
        let path = entry.path().map_err(internal)?.to_path_buf();
        if path == Path::new(PACK_ROOT).join(META_NAME) {
            let mut buf = Vec::new();
            (&mut entry)
                .take(MAX_META_BYTES)
                .read_to_end(&mut buf)
                .map_err(internal)?;
            return serde_json::from_slice(&buf)
                .map_err(|e| invalid_pack(format!("pack.json: {e}")));
        }
    }
    Err(invalid_pack("pack has no pack.json (not a v2 pack)"))
}

/// Replace `dst`'s keystore with the one carried by a plain v2 pack. Used once, by clone,
/// before the first replay.
pub(crate) fn adopt_pack_keys(dst_wisp_dir: &Path, bytes: &[u8]) -> Result<bool> {
    let dir = tempfile::tempdir()?;
    let wisp = dir.path().join("wisp");
    for d in ["payloads", "keys", "cache", "worktrees"] {
        std::fs::create_dir_all(wisp.join(d))?;
    }
    let meta = extract_pack(bytes, &wisp, PackLimits::default())?;
    if !meta.keys_included {
        return Ok(false);
    }
    let src = wisp.join("keys/keystore.db");
    let keys = dst_wisp_dir.join("keys");
    if keys.exists() {
        std::fs::remove_dir_all(&keys)?;
    }
    std::fs::create_dir_all(&keys)?;
    std::fs::copy(src, keys.join("keystore.db"))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wisp_engine::record::{record, RecordOptions};
    use wisp_engine::repo::MAIN_REF;

    fn bundle(dir: &Path, name: &str, body: &str) -> Repository {
        let root = dir.join(name);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("doc.md"),
            format!("---\ntype: Note\ntitle: T\n---\n\n## One\n\n{body}\n"),
        )
        .unwrap();
        let mut repo = Repository::init(&root, "0.2", &Unlock::default()).unwrap();
        record(
            &mut repo,
            &RecordOptions {
                actor: Some("human:t".into()),
                message: Some("r".into()),
                ..Default::default()
            },
        )
        .unwrap();
        repo
    }

    #[test]
    fn allowed_members_are_exact() {
        assert!(allowed_member(Path::new("pack.json")));
        assert!(allowed_member(Path::new("ledger.db")));
        assert!(allowed_member(Path::new("keys/keystore.db")));
        assert!(allowed_member(Path::new(
            "payloads/01/01a15c89a6e6f98267fb6689057699c7"
        )));
        assert!(!allowed_member(Path::new("keys/master.key")));
        assert!(!allowed_member(Path::new("keys/signing/x.seed")));
        assert!(!allowed_member(Path::new("manifest.toml")));
        assert!(!allowed_member(Path::new("../ledger.db")));
        assert!(!allowed_member(Path::new("payloads/zz/nothex")));
        assert!(!allowed_member(Path::new(
            "payloads/02/01a15c89a6e6f98267fb6689057699c7"
        )));
    }

    #[test]
    fn pack_carries_meta_and_no_seeds() {
        std::env::remove_var("WISP_MASTER_KEY");
        let dir = tempfile::tempdir().unwrap();
        let mut a = bundle(dir.path(), "a", "x");
        std::fs::create_dir_all(a.wisp_dir.join("keys/signing")).unwrap();
        std::fs::write(a.wisp_dir.join("keys/signing/actor.seed"), "00").unwrap();
        let bytes = build_pack(&mut a, &PackOptions::default()).unwrap();
        let meta = read_pack_meta(&bytes).unwrap();
        assert_eq!(meta.pack_version, 2);
        assert!(meta.keys_included);
        assert!(!meta.thin);
        assert!(meta.info.refs.contains_key(MAIN_REF));
        let mut archive = Archive::new(Decoder::new(&bytes[..]).unwrap());
        let names: Vec<String> = archive
            .entries()
            .unwrap()
            .filter_map(|e| e.ok())
            .filter_map(|e| e.path().ok().map(|p| p.to_string_lossy().to_string()))
            .collect();
        assert!(names.iter().any(|n| n == "wisp-cold/keys/keystore.db"));
        assert!(!names.iter().any(|n| n.contains("signing")));
    }

    #[test]
    fn pack_for_another_bundle_is_refused() {
        std::env::remove_var("WISP_MASTER_KEY");
        let dir = tempfile::tempdir().unwrap();
        let mut a = bundle(dir.path(), "a", "x");
        let mut b = bundle(dir.path(), "b", "y");
        let head_b = b.head(MAIN_REF).unwrap();
        let bytes = build_pack(&mut a, &PackOptions::default()).unwrap();
        let err = apply_pack(
            &mut b,
            &bytes,
            MAIN_REF,
            &Unlock::default(),
            &AcceptAll,
            &Direction::Receive,
        )
        .unwrap_err();
        assert_eq!(err.details["code"], "repo_id_mismatch");
        assert_eq!(b.head(MAIN_REF).unwrap(), head_b);
    }

    #[test]
    fn staged_ledger_with_a_view_is_refused() {
        std::env::remove_var("WISP_MASTER_KEY");
        let dir = tempfile::tempdir().unwrap();
        let a = bundle(dir.path(), "a", "x");
        let staged = dir.path().join("evil.db");
        a.ledger
            .conn()
            .execute("VACUUM INTO ?1", [staged.to_string_lossy().as_ref()])
            .unwrap();
        guard_ledger_schema(&staged, a.ledger.conn()).unwrap();
        let evil = rusqlite::Connection::open(&staged).unwrap();
        evil.execute_batch("CREATE VIEW sneaky AS SELECT 1;")
            .unwrap();
        drop(evil);
        let err = guard_ledger_schema(&staged, a.ledger.conn()).unwrap_err();
        assert_eq!(err.details["code"], "pack_schema");
    }
}
