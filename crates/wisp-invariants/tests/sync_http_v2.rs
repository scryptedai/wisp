//! `wisp/v2` replay over HTTP (docs/HUB.md): clone, fast-forward push and pull, thin packs,
//! divergence (exit 3, nothing overwritten), pre-receive refusal, erase propagation, and
//! host-scoped credentials.

use std::path::Path;
use std::sync::Mutex;
use wisp_engine::erase::{erase, EraseTarget};
use wisp_engine::record::{record, RecordOptions};
use wisp_engine::repo::{Repository, Unlock, MAIN_REF};
use wisp_model::{ExitCode, Reason};
use wisp_store::{Hot, Ledger};
use wisp_sync::v2::{
    apply_pack, build_pack, AcceptAll, Direction, PackOptions, PreReceive, ReceiveContext,
};
use wisp_sync::{
    clone_remote, parse_remote_url, pull_remote_named, push_remote, CloneOptions, HttpHandle,
    HttpOptions, HttpServer,
};

/// Tests here set process-wide environment variables; run them one at a time.
static ENV: Mutex<()> = Mutex::new(());

fn env_guard() -> std::sync::MutexGuard<'static, ()> {
    let g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    std::env::remove_var("WISP_MASTER_KEY");
    std::env::remove_var("WISP_HTTP_TOKEN");
    std::env::remove_var("WISP_CREDENTIAL_HELPER");
    std::env::remove_var("WISP_PACK_INCLUDE_KEYS");
    std::env::remove_var("WISP_CONFIG_DIR");
    std::env::set_var("WISP_ACTOR", "human:hub-test");
    g
}

fn doc(one: &str, two: &str) -> String {
    format!("---\ntype: Note\ntitle: Hub\n---\n\n## One\n\n{one}\n\n## Two\n\n{two}\n")
}

fn commit(repo: &mut Repository, message: &str) {
    record(
        repo,
        &RecordOptions {
            actor: Some("human:hub-test".into()),
            message: Some(message.into()),
            ..Default::default()
        },
    )
    .unwrap();
}

fn primary(dir: &Path) -> Repository {
    let root = dir.join("primary");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("note.md"), doc("alpha", "beta")).unwrap();
    let mut repo = Repository::init(&root, "0.2", &Unlock::default()).unwrap();
    commit(&mut repo, "init");
    repo
}

fn serve(root: &Path, options: HttpOptions) -> HttpHandle {
    HttpServer::bind("127.0.0.1:0", root, &Unlock::default(), options)
        .unwrap()
        .spawn()
}

/// Rewrite one section body in the working tree, keeping the anchors wisp wrote.
fn edit(root: &Path, from: &str, to: &str) {
    let path = root.join("note.md");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains(from), "{from:?} not in {text}");
    std::fs::write(&path, text.replace(from, to)).unwrap();
}

fn head(repo: &Repository) -> String {
    repo.head(MAIN_REF).unwrap().unwrap().to_string()
}

fn body(repo: &mut Repository) -> String {
    let dir = tempfile::tempdir().unwrap();
    wisp_engine::checkout::checkout(repo, MAIN_REF, Some(dir.path()), true, false).unwrap();
    std::fs::read_to_string(dir.path().join("note.md")).unwrap()
}

#[test]
fn clone_then_fast_forward_push_and_thin_pull() {
    let _g = env_guard();
    let dir = tempfile::tempdir().unwrap();
    let a = primary(dir.path());
    let a_root = a.root.clone();
    let a_head = head(&a);
    drop(a);
    let server = serve(&a_root, HttpOptions::default());

    let b_root = dir.path().join("clone");
    let out = clone_remote(
        &server.url(),
        &b_root,
        &Unlock::default(),
        &CloneOptions::default(),
    )
    .unwrap();
    assert_eq!(out["head"].as_str(), Some(a_head.as_str()));
    assert_eq!(out["sync"]["status"], "fast_forward");
    assert_eq!(out["remote"]["name"], "origin");
    assert!(b_root.join("note.md").is_file());

    let mut b = Repository::open(&b_root, &Unlock::default()).unwrap();
    assert_eq!(b.repo_id().to_string(), out["repo"].as_str().unwrap());
    assert_eq!(
        Ledger::head(b.ledger.conn(), "origin/main")
            .unwrap()
            .unwrap()
            .to_string(),
        a_head
    );
    assert!(body(&mut b).contains("alpha"));

    // Clone writes, then pushes: the server replays one changeset and fast-forwards.
    edit(&b_root, "alpha", "alpha from the clone");
    commit(&mut b, "clone edit");
    let target = parse_remote_url(&server.url()).unwrap();
    let pushed = push_remote(&mut b, &target, MAIN_REF, &Unlock::default()).unwrap();
    assert_eq!(pushed["transport"], "http-v2");
    assert_eq!(pushed["remote"]["status"], "fast_forward");
    assert_eq!(pushed["remote"]["changesets"], 1);
    assert_eq!(pushed["remote"]["thin"], true);
    let mut a = Repository::open(&a_root, &Unlock::default()).unwrap();
    assert_eq!(head(&a), head(&b));
    assert!(body(&mut a).contains("alpha from the clone"));

    // Primary writes; the clone's pull is thin and smaller than a full pack.
    edit(&a_root, "beta", "beta from the primary");
    commit(&mut a, "primary edit");
    let full = build_pack(&mut a, &PackOptions::default()).unwrap().len();
    let a_head = head(&a);
    drop(a);
    let pulled = pull_remote_named(
        &mut b,
        &target,
        MAIN_REF,
        &Unlock::default(),
        Some("origin"),
    )
    .unwrap();
    assert_eq!(pulled["status"], "fast_forward");
    assert_eq!(pulled["thin"], true);
    assert_eq!(pulled["tracking_ref"], "origin/main");
    assert!((pulled["bytes"].as_u64().unwrap() as usize) < full);
    assert_eq!(head(&b), a_head);
    drop(b);
    // The managed checkout follows the fast-forward.
    let on_disk = std::fs::read_to_string(b_root.join("note.md")).unwrap();
    assert!(on_disk.contains("beta from the primary"), "{on_disk}");
}

#[test]
fn diverged_push_is_refused_and_nothing_is_overwritten() {
    let _g = env_guard();
    let dir = tempfile::tempdir().unwrap();
    let a = primary(dir.path());
    let a_root = a.root.clone();
    drop(a);
    let server = serve(&a_root, HttpOptions::default());
    let b_root = dir.path().join("clone");
    clone_remote(
        &server.url(),
        &b_root,
        &Unlock::default(),
        &CloneOptions::default(),
    )
    .unwrap();

    let mut a = Repository::open(&a_root, &Unlock::default()).unwrap();
    edit(&a_root, "beta", "beta from the primary");
    commit(&mut a, "primary edit");
    let a_head = head(&a);
    drop(a);

    let mut b = Repository::open(&b_root, &Unlock::default()).unwrap();
    edit(&b_root, "alpha", "alpha from the clone");
    commit(&mut b, "clone edit");
    let b_head = head(&b);
    let target = parse_remote_url(&server.url()).unwrap();

    let err = push_remote(&mut b, &target, MAIN_REF, &Unlock::default()).unwrap_err();
    assert_eq!(err.code, ExitCode::Conflict);
    assert_eq!(err.details["code"], "non_fast_forward");
    let mut a = Repository::open(&a_root, &Unlock::default()).unwrap();
    assert_eq!(head(&a), a_head, "a refused push must not move the ref");
    assert!(body(&mut a).contains("beta from the primary"));
    assert!(
        Ledger::get_changeset(a.ledger.conn(), b_head.parse().unwrap())
            .unwrap()
            .is_none(),
        "a refused push must not write changesets"
    );
    drop(a);

    // Pull into the diverged clone: records arrive, the local ref stays, exit 3 names the fix.
    let err = pull_remote_named(
        &mut b,
        &target,
        MAIN_REF,
        &Unlock::default(),
        Some("origin"),
    )
    .unwrap_err();
    assert_eq!(err.code, ExitCode::Conflict);
    assert_eq!(err.details["code"], "diverged");
    assert_eq!(err.details["tracking_ref"], "origin/main");
    assert_eq!(head(&b), b_head);
    assert_eq!(
        Ledger::head(b.ledger.conn(), "origin/main")
            .unwrap()
            .unwrap()
            .to_string(),
        a_head
    );

    // Merge the tracking ref (disjoint sections replay), then the push fast-forwards.
    let merged =
        wisp_engine::merge::merge_refs(&mut b, "origin/main", MAIN_REF, None, false).unwrap();
    assert_ne!(merged["status"], "conflict", "{merged}");
    let pushed = push_remote(&mut b, &target, MAIN_REF, &Unlock::default()).unwrap();
    assert_eq!(pushed["remote"]["status"], "fast_forward");
    let mut a = Repository::open(&a_root, &Unlock::default()).unwrap();
    let text = body(&mut a);
    assert!(text.contains("alpha from the clone") && text.contains("beta from the primary"));
}

struct RefuseAll;

impl PreReceive for RefuseAll {
    fn check(&self, ctx: &ReceiveContext<'_>) -> wisp_model::Result<()> {
        assert_eq!(ctx.new_changesets.len(), 1);
        Err(wisp_model::WispError::refused("pushes are closed")
            .with_details(serde_json::json!({ "rule": "test" })))
    }
}

#[test]
fn pre_receive_refusal_leaves_the_target_untouched() {
    let _g = env_guard();
    let dir = tempfile::tempdir().unwrap();
    let a = primary(dir.path());
    let a_root = a.root.clone();
    drop(a);
    let b_root = dir.path().join("clone");
    clone_remote(
        a_root.to_str().unwrap(),
        &b_root,
        &Unlock::default(),
        &CloneOptions::default(),
    )
    .unwrap();
    let mut b = Repository::open(&b_root, &Unlock::default()).unwrap();
    edit(&b_root, "alpha", "alpha v2");
    commit(&mut b, "edit");
    let pack = build_pack(&mut b, &PackOptions::default()).unwrap();

    let mut a = Repository::open(&a_root, &Unlock::default()).unwrap();
    let before = head(&a);
    let err = apply_pack(
        &mut a,
        &pack,
        MAIN_REF,
        &Unlock::default(),
        &RefuseAll,
        &Direction::Receive,
    )
    .unwrap_err();
    assert_eq!(err.code, ExitCode::Refused);
    assert_eq!(head(&a), before);

    let ok = apply_pack(
        &mut a,
        &pack,
        MAIN_REF,
        &Unlock::default(),
        &AcceptAll,
        &Direction::Receive,
    )
    .unwrap();
    assert_eq!(ok["status"], "fast_forward");
    assert_eq!(head(&a), head(&b));
}

#[test]
fn unsigned_push_is_refused_when_signatures_are_required() {
    let _g = env_guard();
    let dir = tempfile::tempdir().unwrap();
    let a = primary(dir.path());
    let a_root = a.root.clone();
    drop(a);
    let server = serve(
        &a_root,
        HttpOptions {
            require_signatures: true,
            ..Default::default()
        },
    );
    let b_root = dir.path().join("clone");
    clone_remote(
        &server.url(),
        &b_root,
        &Unlock::default(),
        &CloneOptions::default(),
    )
    .unwrap();
    let mut b = Repository::open(&b_root, &Unlock::default()).unwrap();
    let target = parse_remote_url(&server.url()).unwrap();

    edit(&b_root, "alpha", "alpha unsigned");
    commit(&mut b, "unsigned");
    let err = push_remote(&mut b, &target, MAIN_REF, &Unlock::default()).unwrap_err();
    assert_eq!(err.code, ExitCode::Refused);
    assert_eq!(err.details["code"], "unsigned_changeset");

    // Register a key; the next changeset is signed. The unsigned one is still in the push,
    // so the server keeps refusing until history is signed from the last accepted head.
    wisp_engine::query::actor_gen_key(&mut b, MAIN_REF, "human:hub-test").unwrap();
    edit(&b_root, "beta", "beta signed");
    commit(&mut b, "signed");
    let err = push_remote(&mut b, &target, MAIN_REF, &Unlock::default()).unwrap_err();
    assert_eq!(err.details["code"], "unsigned_changeset");
}

#[test]
fn signed_push_is_accepted_when_signatures_are_required() {
    let _g = env_guard();
    let dir = tempfile::tempdir().unwrap();
    let mut a = primary(dir.path());
    let a_root = a.root.clone();
    // The actor registers its key on the primary before the server starts requiring it.
    wisp_engine::query::actor_gen_key(&mut a, MAIN_REF, "human:hub-test").unwrap();
    let seeds = a.wisp_dir.join("keys/signing");
    drop(a);
    let server = serve(
        &a_root,
        HttpOptions {
            require_signatures: true,
            ..Default::default()
        },
    );
    let b_root = dir.path().join("clone");
    clone_remote(
        &server.url(),
        &b_root,
        &Unlock::default(),
        &CloneOptions::default(),
    )
    .unwrap();
    // Signing seeds never travel in a pack; the writer brings its own.
    let b_seeds = b_root.join(".wisp/keys/signing");
    assert!(!b_seeds.exists());
    std::fs::create_dir_all(&b_seeds).unwrap();
    for e in std::fs::read_dir(&seeds).unwrap() {
        let e = e.unwrap();
        std::fs::copy(e.path(), b_seeds.join(e.file_name())).unwrap();
    }
    let mut b = Repository::open(&b_root, &Unlock::default()).unwrap();
    edit(&b_root, "alpha", "alpha signed");
    commit(&mut b, "signed");
    let target = parse_remote_url(&server.url()).unwrap();
    let pushed = push_remote(&mut b, &target, MAIN_REF, &Unlock::default()).unwrap();
    assert_eq!(pushed["remote"]["status"], "fast_forward");
}

#[test]
fn erase_on_the_remote_reaches_the_clone_on_pull() {
    let _g = env_guard();
    let dir = tempfile::tempdir().unwrap();
    let a = primary(dir.path());
    let a_root = a.root.clone();
    drop(a);
    let server = serve(&a_root, HttpOptions::default());
    let b_root = dir.path().join("clone");
    clone_remote(
        &server.url(),
        &b_root,
        &Unlock::default(),
        &CloneOptions::default(),
    )
    .unwrap();

    let mut a = Repository::open(&a_root, &Unlock::default()).unwrap();
    let conn = a.hot(MAIN_REF).unwrap().conn();
    let concept = Hot::concept_by_path(conn, "note").unwrap().unwrap();
    let sections = Hot::sections_of(conn, concept.concept).unwrap();
    let section = sections
        .iter()
        .map(|s| s.section)
        .find(|s| {
            let scope = Ledger::scope_of_section(a.ledger.conn(), *s).unwrap();
            scope.is_some()
        })
        .unwrap();
    let scope = Ledger::scope_of_section(a.ledger.conn(), section)
        .unwrap()
        .unwrap()
        .id;
    erase(
        &mut a,
        MAIN_REF,
        &EraseTarget::Path(format!("note#{section}")),
        Reason::Policy,
        true,
        true,
        "human:hub-test",
    )
    .unwrap();
    assert!(!a.keystore.has(scope).unwrap());
    drop(a);

    let mut b = Repository::open(&b_root, &Unlock::default()).unwrap();
    assert!(b.keystore.has(scope).unwrap());
    let target = parse_remote_url(&server.url()).unwrap();
    pull_remote_named(
        &mut b,
        &target,
        MAIN_REF,
        &Unlock::default(),
        Some("origin"),
    )
    .unwrap();
    assert!(!b.keystore.has(scope).unwrap());
    let row = Ledger::scope(b.ledger.conn(), scope).unwrap().unwrap();
    assert!(row.erased && row.shredded);
    let report = wisp_engine::query::fsck(&mut b).unwrap();
    assert_eq!(report["ok"], true, "{report}");
}

#[test]
fn stored_credentials_authenticate_and_stay_on_their_host() {
    let _g = env_guard();
    let dir = tempfile::tempdir().unwrap();
    let a = primary(dir.path());
    let a_root = a.root.clone();
    drop(a);
    let config = dir.path().join("config");
    std::env::set_var("WISP_CONFIG_DIR", &config);
    let server = serve(
        &a_root,
        HttpOptions {
            token: Some("s3cret".into()),
            ..Default::default()
        },
    );
    let b_root = dir.path().join("clone");

    // No credential: the server answers 401 and the error says how to sign in.
    let err = clone_remote(
        &server.url(),
        &b_root,
        &Unlock::default(),
        &CloneOptions::default(),
    )
    .unwrap_err();
    assert_eq!(err.code, ExitCode::Refused);
    assert_eq!(err.details["code"], "unauthenticated");
    assert!(!b_root.exists(), "a refused clone leaves nothing behind");

    // Stored credential, looked up by host.
    wisp_sync::credentials::store(
        &server.url(),
        wisp_sync::credentials::HostCredential {
            token: "s3cret".into(),
            user: Some("tim".into()),
        },
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(config.join("credentials.toml"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(
        wisp_sync::credentials::list().unwrap(),
        vec![(server.addr().to_string(), Some("tim".to_string()))]
    );
    clone_remote(
        &server.url(),
        &b_root,
        &Unlock::default(),
        &CloneOptions::default(),
    )
    .unwrap();
    assert_eq!(
        wisp_sync::credentials::token_for_url("https://elsewhere.example/x").unwrap(),
        None,
        "a stored token is never sent to another host"
    );

    // A helper takes precedence over the file; WISP_HTTP_TOKEN over both.
    std::env::set_var("WISP_CREDENTIAL_HELPER", "echo from-helper #");
    assert_eq!(
        wisp_sync::credentials::token_for_url(&server.url()).unwrap(),
        Some("from-helper".to_string())
    );
    std::env::set_var("WISP_HTTP_TOKEN", "from-env");
    assert_eq!(
        wisp_sync::credentials::token_for_url(&server.url()).unwrap(),
        Some("from-env".to_string())
    );
    std::env::remove_var("WISP_HTTP_TOKEN");
    std::env::remove_var("WISP_CREDENTIAL_HELPER");

    // A stored token is not sent over cleartext http to a non-loopback host.
    wisp_sync::credentials::store(
        "http://hub.example:8080",
        wisp_sync::credentials::HostCredential {
            token: "t".into(),
            user: None,
        },
    )
    .unwrap();
    let err = wisp_sync::credentials::token_for_url("http://hub.example:8080/x").unwrap_err();
    assert_eq!(err.details["code"], "insecure_transport");

    std::env::set_var("WISP_HTTP_TOKEN", "from-env");
    let err = wisp_sync::credentials::token_for_url("http://hub.example:8080/x").unwrap_err();
    assert_eq!(err.details["code"], "insecure_transport");
    std::env::remove_var("WISP_HTTP_TOKEN");

    assert!(wisp_sync::credentials::remove(&server.url()).unwrap());
    assert!(!wisp_sync::credentials::remove(&server.url()).unwrap());
    std::env::remove_var("WISP_CONFIG_DIR");
}

#[test]
fn a_plain_markdown_bundle_clones_and_syncs_over_http() {
    let _g = env_guard();
    let dir = tempfile::tempdir().unwrap();
    let a_root = dir.path().join("primary");
    std::fs::create_dir_all(&a_root).unwrap();
    let text = "# Design\n\nIntro.\n\n## Goals\n\nShip it.\n\n## Risks\n\nMany.\n";
    std::fs::write(a_root.join("DESIGN.md"), text).unwrap();
    std::fs::write(a_root.join("README.md"), "# Not part of the bundle\n").unwrap();
    let mut a = Repository::init_with(
        &a_root,
        "markdown",
        &Unlock::default(),
        wisp_engine::InitOptions::default(),
    )
    .unwrap();
    a.manifest.track.only = vec!["DESIGN.md".into()];
    a.manifest.save(&a.wisp_dir.join("manifest.toml")).unwrap();
    commit(&mut a, "init");
    let conn = a.hot(MAIN_REF).unwrap().conn();
    let concept = Hot::concept_by_path(conn, "DESIGN")
        .unwrap()
        .unwrap()
        .concept;
    let risks = Hot::sections_of(conn, concept)
        .unwrap()
        .into_iter()
        .find(|s| s.heading == "Risks")
        .unwrap()
        .section;
    drop(a);
    let server = serve(&a_root, HttpOptions::default());

    // The clone is the same kind of bundle: same profile, same files, nothing added to them.
    let b_root = dir.path().join("clone");
    clone_remote(
        &server.url(),
        &b_root,
        &Unlock::default(),
        &CloneOptions::default(),
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(b_root.join("DESIGN.md")).unwrap(),
        text
    );
    assert!(!b_root.join("README.md").exists() && !b_root.join("index.md").exists());
    let mut b = Repository::open(&b_root, &Unlock::default()).unwrap();
    assert_eq!(b.profile.id(), "markdown");
    assert_eq!(b.manifest.track.only, ["DESIGN.md"]);

    // An edit in the clone travels back as a change to the same section.
    std::fs::write(b_root.join("DESIGN.md"), text.replace("Many.", "Fewer.")).unwrap();
    commit(&mut b, "edit in the clone");
    let target = parse_remote_url(&server.url()).unwrap();
    let pushed = push_remote(&mut b, &target, MAIN_REF, &Unlock::default()).unwrap();
    assert_eq!(pushed["remote"]["status"], "fast_forward", "{pushed}");
    drop(server);
    let mut a = Repository::open(&a_root, &Unlock::default()).unwrap();
    let now = Hot::section(a.hot(MAIN_REF).unwrap().conn(), risks)
        .unwrap()
        .unwrap();
    assert!(now.body.contains("Fewer."), "{}", now.body);
}

#[test]
fn stalled_pack_upload_times_out_and_keeps_serving() {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;

    let _g = env_guard();
    std::env::set_var("WISP_HTTP_BODY_READ_SECS", "1");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("primary");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("note.md"), doc("alpha", "beta")).unwrap();
    let _repo = Repository::init(&root, "0.2", &Unlock::default()).unwrap();
    let server = serve(&root, HttpOptions::default());

    let mut slow = TcpStream::connect(server.addr()).unwrap();
    let host = server.addr();
    slow.write_all(
        format!(
            "POST /wisp/v2/push?ref=main HTTP/1.1\r\nHost: {host}\r\nContent-Length: 65536\r\n\r\n"
        )
        .as_bytes(),
    )
    .unwrap();
    slow.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut resp = Vec::new();
    let _ = slow.read(&mut resp);

    // A GET must still work while the stalled upload is being rejected.
    let mut ok = TcpStream::connect(server.addr()).unwrap();
    ok.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    ok.write_all(
        format!("GET /wisp/v2/info HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n")
            .as_bytes(),
    )
    .unwrap();
    let mut body = String::new();
    ok.read_to_string(&mut body).unwrap();
    assert!(body.contains("200"), "{body}");
    assert!(body.contains("protocol"), "{body}");

    std::env::remove_var("WISP_HTTP_BODY_READ_SECS");
}
