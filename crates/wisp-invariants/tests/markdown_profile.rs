//! The `markdown` profile (docs/MARKDOWN.md): plain markdown outside the OKF layout is tracked
//! section by section, files are left exactly as written, several writers work on one
//! document without locks, and `watch` selects changes by document or section.

use serde_json::{json, Value};
use std::path::Path;
use wisp_engine::headless::{self, ApplyBatch};
use wisp_engine::record::{record, RecordOptions};
use wisp_engine::repo::{Repository, Unlock, MAIN_REF};
use wisp_engine::{query, watch, InitOptions};
use wisp_model::{ExitCode, Reason};
use wisp_store::Ledger;

const DOC: &str = "# Design notes\n\nIntro paragraph.\n\n## Goals\n\nShip it.\n\n## Risks\n\nMany.\n\n## Timeline\n\nSoon.\n";

fn init(root: &Path) -> Repository {
    std::env::remove_var("WISP_MASTER_KEY");
    std::fs::create_dir_all(root).unwrap();
    Repository::init_with(root, "markdown", &Unlock::default(), InitOptions::default()).unwrap()
}

fn commit(repo: &mut Repository, message: &str) -> Value {
    serde_json::to_value(
        record(
            repo,
            &RecordOptions {
                actor: Some("human:author".into()),
                message: Some(message.into()),
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .unwrap()
}

/// (section id, heading, version) in document order.
fn sections(repo: &mut Repository, path: &str) -> Vec<(String, String, String)> {
    let cat = headless::cat(repo, MAIN_REF, path, None).unwrap();
    cat["sections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["section"].as_str().unwrap().to_string(),
                s["heading"].as_str().unwrap_or_default().to_string(),
                s["version"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn id_of(all: &[(String, String, String)], heading: &str) -> String {
    all.iter().find(|s| s.1 == heading).unwrap().0.clone()
}

fn version_of(all: &[(String, String, String)], heading: &str) -> String {
    all.iter().find(|s| s.1 == heading).unwrap().2.clone()
}

fn apply(repo: &mut Repository, batch: Value) -> wisp_model::Result<Value> {
    let batch: ApplyBatch = serde_json::from_value(batch).unwrap();
    headless::apply(repo, batch, Some(MAIN_REF))
}

fn update(
    repo: &mut Repository,
    actor: &str,
    section: &str,
    base: &str,
    content: &str,
) -> wisp_model::Result<Value> {
    apply(
        repo,
        json!({ "actor": actor, "message": "edit", "ops": [
            { "op": "update_section", "path": "design", "section": section, "base_version": base, "content": content }
        ]}),
    )
}

fn update_at(repo: &mut Repository, actor: &str, target: &str, base: &str, content: &str) {
    apply(
        repo,
        json!({ "actor": actor, "message": "edit", "ops": [
            { "op": "update_section", "path": target, "base_version": base, "content": content }
        ]}),
    )
    .unwrap();
}

#[test]
fn plain_markdown_is_tracked_by_section_and_left_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("doc");
    let mut repo = init(&root);
    std::fs::write(root.join("design.md"), DOC).unwrap();
    let out = commit(&mut repo, "first");
    assert!(
        out["status"]["nonconformant"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{out}"
    );
    assert!(out["warnings"].as_array().unwrap().is_empty(), "{out}");

    // Nothing was written into the file and no OKF views were generated.
    assert_eq!(
        std::fs::read_to_string(root.join("design.md")).unwrap(),
        DOC
    );
    assert!(!root.join("index.md").exists());
    assert!(!root.join("log.md").exists());

    let all = sections(&mut repo, "design");
    let headings: Vec<&str> = all.iter().map(|s| s.1.as_str()).collect();
    assert_eq!(headings, ["", "Design notes", "Goals", "Risks", "Timeline"]);
    let v = query::validate(&mut repo, MAIN_REF, None, false).unwrap();
    assert!(v["findings"].as_array().unwrap().is_empty(), "{v}");
    assert_eq!(v["profile"], "markdown");
    assert_eq!(query::fsck(&mut repo).unwrap()["ok"], true);
}

#[test]
fn disk_edits_keep_section_identity_without_anchors() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("doc");
    let mut repo = init(&root);
    std::fs::write(root.join("design.md"), DOC).unwrap();
    commit(&mut repo, "first");
    let before = sections(&mut repo, "design");
    let since = Ledger::max_seq(repo.ledger.conn()).unwrap();

    // Edit a body, rename a heading (same body), move a section, add a section.
    let edited = "# Design notes\n\nIntro paragraph.\n\n## Timeline\n\nSoon.\n\n## Goals\n\nShip it twice.\n\n## Hazards\n\nMany.\n\n## New\n\nAdded.\n";
    std::fs::write(root.join("design.md"), edited).unwrap();
    let out = commit(&mut repo, "second");
    assert_eq!(
        std::fs::read_to_string(root.join("design.md")).unwrap(),
        edited
    );

    // The inferred pairings are reported as explanations, not as warnings.
    assert!(out["warnings"].as_array().unwrap().is_empty(), "{out}");
    let how = |heading: &str| -> Option<Value> {
        out["explanations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["heading"] == heading && e["rule"].as_str().unwrap().starts_with("7.5.8"))
            .cloned()
    };
    let hazards = how("Hazards").expect("retitle explained");
    assert_eq!(hazards["how"], "retitled");
    assert_eq!(hazards["was"], "Risks");
    assert!(
        how("Design notes").is_none(),
        "an unchanged heading needs no explanation"
    );

    let after = sections(&mut repo, "design");
    assert_eq!(id_of(&after, "Goals"), id_of(&before, "Goals"));
    assert_eq!(id_of(&after, "Timeline"), id_of(&before, "Timeline"));
    assert_eq!(
        id_of(&after, "Hazards"),
        id_of(&before, "Risks"),
        "a rename keeps the section"
    );
    assert_eq!(
        id_of(&after, "Design notes"),
        id_of(&before, "Design notes")
    );
    assert_eq!(
        version_of(&after, "Design notes"),
        version_of(&before, "Design notes")
    );
    assert_ne!(version_of(&after, "Goals"), version_of(&before, "Goals"));
    assert!(before.iter().all(|s| s.1 != "New"));

    let ops: Vec<String> = query::feed(&repo, since)
        .unwrap()
        .iter()
        .map(|e| e["op"].as_str().unwrap().to_string())
        .collect();
    assert!(!ops.iter().any(|o| o == "remove_section"), "{ops:?}");
    assert_eq!(
        ops.iter().filter(|o| *o == "add_section").count(),
        1,
        "{ops:?}"
    );
}

#[test]
fn several_writers_share_one_document_without_locks() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("doc");
    let mut repo = init(&root);
    std::fs::write(root.join("design.md"), DOC).unwrap();
    commit(&mut repo, "first");
    let all = sections(&mut repo, "design");
    let (goals, risks) = (id_of(&all, "Goals"), id_of(&all, "Risks"));
    let (goals_v, risks_v) = (version_of(&all, "Goals"), version_of(&all, "Risks"));

    // Two agents, two sections, both against the versions they read: no conflict.
    update(
        &mut repo,
        "agent-a/1",
        &goals,
        &goals_v,
        "\nShip it, says A.\n\n",
    )
    .unwrap();
    update(
        &mut repo,
        "agent-b/1",
        &risks,
        &risks_v,
        "\nFewer, says B.\n\n",
    )
    .unwrap();

    // A third writer still holding the old Goals version collides: exit 3 with theirs.
    let err = update(
        &mut repo,
        "agent-c/1",
        &goals,
        &goals_v,
        "\nC overwrites.\n\n",
    )
    .unwrap_err();
    assert_eq!(err.code, ExitCode::Conflict);
    let theirs = &err.details["conflicts"][0]["theirs"];
    assert_eq!(theirs["actor"], "agent-a/1");
    let fresh = theirs["version"].as_str().unwrap().to_string();
    update(
        &mut repo,
        "agent-c/1",
        &goals,
        &fresh,
        "\nShip it, say A and C.\n\n",
    )
    .unwrap();

    // Log lines from several writers append without a version precondition.
    let timeline = id_of(&all, "Timeline");
    for who in ["agent-a/1", "agent-b/1"] {
        apply(
            &mut repo,
            json!({ "actor": who, "message": "tick", "ops": [
                { "op": "append_section", "path": "design", "section": timeline, "content": format!("- {who} was here\n") }
            ]}),
        )
        .unwrap();
    }

    // The file on disk follows, still with nothing added to it.
    repo.flush_materialize().unwrap();
    let text = std::fs::read_to_string(root.join("design.md")).unwrap();
    assert!(text.contains("Ship it, say A and C."), "{text}");
    assert!(text.contains("Fewer, says B."));
    assert!(text.contains("- agent-a/1 was here\n- agent-b/1 was here\n"));
    assert!(
        !text.contains("<!--") && !text.contains("wisp_id"),
        "{text}"
    );
    assert!(text.starts_with("# Design notes\n"));

    // A person editing that file afterwards is matched to the same sections.
    let after_agents = sections(&mut repo, "design");
    std::fs::write(
        root.join("design.md"),
        text.replace("Fewer, says B.", "Fewer still."),
    )
    .unwrap();
    commit(&mut repo, "human edit");
    let after_human = sections(&mut repo, "design");
    assert_eq!(id_of(&after_human, "Risks"), risks);
    assert_eq!(
        version_of(&after_human, "Goals"),
        version_of(&after_agents, "Goals")
    );
}

#[test]
fn watch_selects_changes_to_one_section() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("doc");
    let mut repo = init(&root);
    std::fs::write(root.join("design.md"), DOC).unwrap();
    commit(&mut repo, "first");
    let all = sections(&mut repo, "design");
    let cat = headless::cat(&mut repo, MAIN_REF, "design", None).unwrap();
    let risks = watch::target_from_cat("design.md#Risks", &cat).unwrap();
    let whole = watch::target_from_cat("design.md", &cat).unwrap();
    let mut cursor = Ledger::max_seq(repo.ledger.conn()).unwrap();

    update(
        &mut repo,
        "agent-a/1",
        &id_of(&all, "Goals"),
        &version_of(&all, "Goals"),
        "\nOther section.\n\n",
    )
    .unwrap();
    let events = query::feed(&repo, cursor).unwrap();
    assert!(watch::select(&events, std::slice::from_ref(&risks)).is_empty());
    assert_eq!(
        watch::select(&events, std::slice::from_ref(&whole)).len(),
        1
    );
    cursor = watch::cursor_after(&events, cursor);

    let out = update(
        &mut repo,
        "agent-b/1",
        &id_of(&all, "Risks"),
        &version_of(&all, "Risks"),
        "\nWatched.\n\n",
    )
    .unwrap();
    let events = query::feed(&repo, cursor).unwrap();
    let hits = watch::select(&events, std::slice::from_ref(&risks));
    assert_eq!(hits.len(), 1, "{events:?}");
    assert_eq!(hits[0]["heading"], "Risks");
    assert_eq!(hits[0]["path"], "design");
    assert_eq!(hits[0]["actor"], "agent-b/1");
    assert_eq!(hits[0]["op"], "update_section");
    assert!(hits[0]["at"].as_str().unwrap().ends_with('Z'));
    // The event's version is the base for the watcher's next write.
    let now = sections(&mut repo, "design");
    assert_eq!(
        hits[0]["version"].as_str().unwrap(),
        version_of(&now, "Risks")
    );
    assert!(
        out["changeset"].is_string() || out["data"]["changeset"].is_string(),
        "{out}"
    );
}

#[test]
fn track_only_limits_what_is_recorded_and_index_md_is_ordinary() {
    let dir = tempfile::tempdir().unwrap();

    // One document inside a source tree.
    let root = dir.path().join("project");
    let mut repo = init(&root);
    repo.manifest.track.only = vec!["DESIGN.md".into()];
    repo.manifest
        .save(&repo.wisp_dir.join("manifest.toml"))
        .unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(root.join("README.md"), "# Readme\n").unwrap();
    std::fs::write(root.join("DESIGN.md"), DOC).unwrap();
    let out = commit(&mut repo, "first");
    assert_eq!(out["status"]["new"], json!(["DESIGN.md"]), "{out}");
    let conn = repo.hot(MAIN_REF).unwrap().conn();
    assert_eq!(wisp_store::Hot::concepts(conn).unwrap().len(), 1);

    // Without OKF there are no reserved names: index.md and log.md are documents.
    let root = dir.path().join("plain");
    let mut repo = init(&root);
    std::fs::write(root.join("index.md"), "# Index\n\nHand written.\n").unwrap();
    std::fs::write(root.join("log.md"), "# Log\n\n## Monday\n\nDid things.\n").unwrap();
    commit(&mut repo, "first");
    let conn = repo.hot(MAIN_REF).unwrap().conn();
    let paths: Vec<String> = wisp_store::Hot::concepts(conn)
        .unwrap()
        .into_iter()
        .map(|c| c.path)
        .collect();
    assert!(
        paths.contains(&"index".to_string()) && paths.contains(&"log".to_string()),
        "{paths:?}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("index.md")).unwrap(),
        "# Index\n\nHand written.\n"
    );
}

#[test]
fn a_stale_checkout_based_on_an_append_still_merges() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("doc");
    let mut repo = init(&root);
    std::fs::write(root.join("design.md"), DOC).unwrap();
    commit(&mut repo, "first");
    let all = sections(&mut repo, "design");
    let timeline = id_of(&all, "Timeline");

    // The checkout's base for Timeline becomes an append (a fragment, not a whole section).
    apply(
        &mut repo,
        json!({ "actor": "agent-a/1", "message": "tick", "ops": [
            { "op": "append_section", "path": "design", "section": timeline, "content": "- first tick\n" }
        ]}),
    )
    .unwrap();
    repo.flush_materialize().unwrap();
    let on_disk = std::fs::read_to_string(root.join("design.md")).unwrap();
    assert!(on_disk.contains("Soon.\n- first tick\n"), "{on_disk}");

    // The ledger moves on while the person edits the copy they have.
    let now = sections(&mut repo, "design");
    update(
        &mut repo,
        "agent-b/1",
        &id_of(&now, "Goals"),
        &version_of(&now, "Goals"),
        "\nShip it, says B.\n\n",
    )
    .unwrap();
    std::fs::write(
        root.join("design.md"),
        on_disk.replace("Many.", "Many, says the author."),
    )
    .unwrap();
    commit(&mut repo, "author edit over a stale checkout");

    let cat = headless::cat(&mut repo, MAIN_REF, "design", None).unwrap();
    let body = |h: &str| {
        cat["sections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["heading"] == h)
            .unwrap()["content"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert!(
        body("Goals").contains("says B"),
        "the agent's edit survives: {cat}"
    );
    assert!(body("Risks").contains("says the author"), "{cat}");
    assert!(body("Timeline").contains("- first tick"), "{cat}");
}

#[test]
fn a_file_renamed_on_disk_is_the_same_document() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("doc");
    let mut repo = init(&root);
    std::fs::write(root.join("design.md"), DOC).unwrap();
    std::fs::write(root.join("other.md"), "# Other\n\nUnrelated.\n").unwrap();
    commit(&mut repo, "first");
    let before = sections(&mut repo, "design");
    let concept = headless::cat(&mut repo, MAIN_REF, "design", None).unwrap()["concept"].clone();

    // Moved into a folder and edited in the same step: the outline still identifies it.
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::rename(root.join("design.md"), root.join("docs/architecture.md")).unwrap();
    let moved = DOC.replace("Ship it.", "Ship it, from its new home.");
    std::fs::write(root.join("docs/architecture.md"), &moved).unwrap();
    let out = commit(&mut repo, "moved by hand");
    assert!(
        out["explanations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["rule"].as_str().unwrap().starts_with("7.4.4")),
        "{out}"
    );

    let cat = headless::cat(&mut repo, MAIN_REF, "docs/architecture", None).unwrap();
    assert_eq!(cat["concept"], concept);
    let after = sections(&mut repo, "docs/architecture");
    for h in ["Design notes", "Goals", "Risks", "Timeline"] {
        assert_eq!(id_of(&after, h), id_of(&before, h));
    }
    assert_ne!(version_of(&after, "Goals"), version_of(&before, "Goals"));
    assert_eq!(version_of(&after, "Risks"), version_of(&before, "Risks"));
    assert_eq!(
        std::fs::read_to_string(root.join("docs/architecture.md")).unwrap(),
        moved
    );
    // The old name still resolves, as it does after `wisp mv`.
    assert_eq!(
        headless::cat(&mut repo, MAIN_REF, "design", None).unwrap()["concept"],
        concept
    );
}

#[test]
fn a_heading_names_a_section_in_writes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("doc");
    let mut repo = init(&root);
    std::fs::write(root.join("design.md"), DOC).unwrap();
    commit(&mut repo, "first");
    let all = sections(&mut repo, "design");

    let out = apply(
        &mut repo,
        json!({ "actor": "agent-a/1", "message": "by heading", "ops": [
            { "op": "update_section", "path": "design.md#risks", "base_version": version_of(&all, "Risks"), "content": "\nNamed by heading.\n\n" },
            { "op": "append_section", "path": "design#Timeline", "content": "- noted\n" },
            { "op": "add_section", "path": "design", "after": "Risks", "heading": "Mitigations", "content": "\nNone.\n\n" }
        ]}),
    )
    .unwrap();
    let changed: Vec<&str> = out["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["section"].as_str().unwrap())
        .collect();
    assert_eq!(changed[0], id_of(&all, "Risks"));
    assert_eq!(changed[1], id_of(&all, "Timeline"));
    let now = sections(&mut repo, "design");
    let headings: Vec<&str> = now.iter().map(|s| s.1.as_str()).collect();
    assert_eq!(
        headings,
        [
            "",
            "Design notes",
            "Goals",
            "Risks",
            "Mitigations",
            "Timeline"
        ]
    );

    // A stale base named by heading is the same conflict as one named by id.
    let err = apply(
        &mut repo,
        json!({ "actor": "agent-b/1", "message": "stale", "ops": [
            { "op": "update_section", "path": "design#Risks", "base_version": version_of(&all, "Risks"), "content": "x" }
        ]}),
    )
    .unwrap_err();
    assert_eq!(err.code, ExitCode::Conflict);
    assert_eq!(err.details["conflicts"][0]["section"], id_of(&all, "Risks"));

    // A heading that is not there, and one that is there twice.
    let err = apply(
        &mut repo,
        json!({ "actor": "agent-b/1", "message": "nope", "ops": [
            { "op": "append_section", "path": "design#Nowhere", "content": "x" }
        ]}),
    )
    .unwrap_err();
    assert_eq!(err.code, ExitCode::NotFound);
    apply(
        &mut repo,
        json!({ "actor": "agent-b/1", "message": "dup", "ops": [
            { "op": "add_section", "path": "design", "heading": "Risks", "content": "again\n" }
        ]}),
    )
    .unwrap();
    let err = apply(
        &mut repo,
        json!({ "actor": "agent-b/1", "message": "which", "ops": [
            { "op": "append_section", "path": "design#Risks", "content": "x" }
        ]}),
    )
    .unwrap_err();
    assert_eq!(err.code, ExitCode::Usage);
    assert_eq!(err.details["code"], "ambiguous_section");
    assert_eq!(err.details["sections"].as_array().unwrap().len(), 2);
}

#[test]
fn a_clone_is_a_markdown_bundle_of_the_same_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    let mut repo = init(&root);
    repo.manifest.track.only = vec!["DESIGN.md".into()];
    repo.manifest
        .save(&repo.wisp_dir.join("manifest.toml"))
        .unwrap();
    std::fs::write(root.join("README.md"), "# Readme\n").unwrap();
    std::fs::write(root.join("DESIGN.md"), DOC).unwrap();
    commit(&mut repo, "first");
    drop(repo);

    let dest = dir.path().join("copy");
    wisp_sync::clone_remote(
        root.to_str().unwrap(),
        &dest,
        &Unlock::default(),
        &wisp_sync::CloneOptions::default(),
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(dest.join("DESIGN.md")).unwrap(),
        DOC
    );
    assert!(!dest.join("README.md").exists());
    assert!(!dest.join("index.md").exists());
    let mut copy = Repository::open(&dest, &Unlock::default()).unwrap();
    assert_eq!(copy.profile.id(), "markdown");
    assert_eq!(copy.manifest.track.only, ["DESIGN.md"]);

    // A file the bundle does not name stays out of the copy's history too.
    std::fs::write(dest.join("NOTES.md"), "# Notes\n").unwrap();
    std::fs::write(dest.join("DESIGN.md"), DOC.replace("Many.", "Some.")).unwrap();
    let out = commit(&mut copy, "edit in the copy");
    assert_eq!(out["status"]["changed"], json!(["DESIGN.md"]), "{out}");
    assert!(out["status"]["new"].as_array().unwrap().is_empty(), "{out}");
}

#[test]
fn create_makes_a_plain_document_with_addressable_sections() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("doc");
    let mut repo = init(&root);
    let text = "# Plan\n\nIntro.\n\n## Steps\n\nOne.\n";
    apply(
        &mut repo,
        json!({ "actor": "agent-a/1", "message": "new document", "ops": [
            { "op": "create_concept", "path": "notes/plan.md", "content": text }
        ]}),
    )
    .unwrap();

    // No type was asked for and none was written; each heading is a section at once.
    let all = sections(&mut repo, "notes/plan");
    let headings: Vec<&str> = all.iter().map(|s| s.1.as_str()).collect();
    assert_eq!(headings, ["", "Plan", "Steps"]);
    let cat = headless::cat(&mut repo, MAIN_REF, "notes/plan", None).unwrap();
    assert!(cat["frontmatter"].as_array().unwrap().is_empty(), "{cat}");
    repo.flush_materialize().unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("notes/plan.md")).unwrap(),
        text
    );

    // Another agent writes one of them by heading; a later edit on disk keeps the ids.
    update_at(
        &mut repo,
        "agent-b/1",
        "notes/plan#Steps",
        &version_of(&all, "Steps"),
        "\nOne, two.\n",
    );
    repo.flush_materialize().unwrap();
    let on_disk = std::fs::read_to_string(root.join("notes/plan.md")).unwrap();
    std::fs::write(
        root.join("notes/plan.md"),
        on_disk.replace("Intro.", "Intro, edited."),
    )
    .unwrap();
    commit(&mut repo, "by hand");
    let after = sections(&mut repo, "notes/plan");
    assert_eq!(id_of(&after, "Steps"), id_of(&all, "Steps"));
    assert_eq!(id_of(&after, "Plan"), id_of(&all, "Plan"));
}

#[test]
fn okf_create_still_requires_a_type() {
    std::env::remove_var("WISP_MASTER_KEY");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("okf");
    std::fs::create_dir_all(&root).unwrap();
    let mut repo = Repository::init(&root, "0.2", &Unlock::default()).unwrap();
    let err = apply(
        &mut repo,
        json!({ "actor": "agent-a/1", "message": "new", "ops": [
            { "op": "create_concept", "path": "notes/plan.md", "content": "x\n" }
        ]}),
    )
    .unwrap_err();
    assert_eq!(err.code, ExitCode::Usage);
}

#[test]
fn okf_bundles_still_require_frontmatter() {
    std::env::remove_var("WISP_MASTER_KEY");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("okf");
    std::fs::create_dir_all(&root).unwrap();
    let mut repo = Repository::init(&root, "0.2", &Unlock::default()).unwrap();
    std::fs::write(root.join("design.md"), DOC).unwrap();
    let err = record(
        &mut repo,
        &RecordOptions {
            actor: Some("human:author".into()),
            message: Some("first".into()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(err.code, ExitCode::Validation);
}

#[test]
fn comment_only_frontmatter_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("notes");
    let mut repo = init(&root);
    let body = "---\n# author note\n---\n\n# Title\n\nBody.\n";
    std::fs::write(root.join("note.md"), body).unwrap();
    commit(&mut repo, "first");
    wisp_engine::checkout::checkout(&mut repo, MAIN_REF, None, false, false).unwrap();
    assert_eq!(std::fs::read_to_string(root.join("note.md")).unwrap(), body);
}

#[test]
fn erase_resolves_a_removed_section_by_id() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("doc");
    let mut repo = init(&root);
    std::fs::write(root.join("design.md"), DOC).unwrap();
    commit(&mut repo, "first");
    let risks = id_of(&sections(&mut repo, "design"), "Risks");
    apply(
        &mut repo,
        json!({ "actor": "human:author", "message": "drop", "ops": [
            { "op": "remove_section", "path": "design", "section": risks }
        ]}),
    )
    .unwrap();
    wisp_engine::erase::erase(
        &mut repo,
        MAIN_REF,
        &wisp_engine::erase::EraseTarget::Path(format!("design#{risks}")),
        Reason::Policy,
        true,
        true,
        "human:author",
    )
    .unwrap();
}

#[test]
fn track_only_excluded_indexed_files_are_not_missing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    let mut repo = init(&root);
    std::fs::write(root.join("DESIGN.md"), DOC).unwrap();
    std::fs::write(root.join("README.md"), "# Readme\n\nHello.\n").unwrap();
    commit(&mut repo, "both");
    repo.manifest.track.only = vec!["DESIGN.md".into()];
    repo.manifest
        .save(&repo.wisp_dir.join("manifest.toml"))
        .unwrap();
    let out = commit(&mut repo, "narrow track");
    let conn = repo.hot(MAIN_REF).unwrap().conn();
    let paths: Vec<String> = wisp_store::Hot::concepts(conn)
        .unwrap()
        .into_iter()
        .map(|c| c.path)
        .collect();
    assert!(
        paths.contains(&"DESIGN".to_string()) && paths.contains(&"README".to_string()),
        "track.only must not retract indexed files outside the glob: {paths:?} {out}"
    );
}
