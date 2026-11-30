//! The `wisp` binary on a plain markdown document: `init --markdown`, writes that name a
//! section by its heading, and `watch` / `subscribe` (docs/MARKDOWN.md, docs/WATCH.md).

use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DOC: &str = "# Design\n\nIntro.\n\n## Goals\n\nShip it.\n\n## Risks\n\nMany.\n";

fn wisp(root: &Path, actor: &str) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_wisp"));
    c.current_dir(root)
        .arg("--actor")
        .arg(actor)
        .env_remove("WISP_MASTER_KEY")
        .env_remove("WISP_ACTOR");
    c
}

/// Run to completion; the parsed `--json` envelope and the exit code.
fn run(root: &Path, actor: &str, args: &[&str]) -> (Value, i32) {
    let out = wisp(root, actor).args(args).arg("--json").output().unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{args:?}: {e}: {} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (v, out.status.code().unwrap_or(-1))
}

fn bundle() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/lib.md"), "# Not tracked\n").unwrap();
    std::fs::write(dir.path().join("DESIGN.md"), DOC).unwrap();
    let (v, code) = run(
        dir.path(),
        "human:author",
        &["init", "--markdown", "--only", "DESIGN.md"],
    );
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["profile"], "markdown");
    let (v, code) = run(dir.path(), "human:author", &["record", "-m", "first"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["status"]["new"], serde_json::json!(["DESIGN.md"]));
    dir
}

fn version(root: &Path, target: &str) -> String {
    let (v, code) = run(root, "agent-a/1", &["cat", target]);
    assert_eq!(code, 0, "{v}");
    v["data"]["version"].as_str().unwrap().to_string()
}

#[test]
fn subscribe_waits_for_a_change_to_its_section() {
    let dir = bundle();
    let root = dir.path();
    assert_eq!(
        std::fs::read_to_string(root.join("DESIGN.md")).unwrap(),
        DOC
    );

    // Nothing has happened: a short wait times out with an empty batch and a cursor.
    let (v, code) = run(
        root,
        "agent-w/1",
        &["watch", "DESIGN.md#Risks", "--wait", "0"],
    );
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["timed_out"], true);
    let cursor = v["data"]["cursor"].as_i64().unwrap();

    let watcher = wisp(root, "agent-w/1")
        .args(["subscribe", "DESIGN.md#Risks", "--wait", "30", "--json"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));

    // Another section changes; the watcher keeps waiting. Then its own section changes.
    let goals = version(root, "DESIGN.md#Goals");
    let (v, code) = run(
        root,
        "agent-a/1",
        &[
            "update",
            "DESIGN.md#Goals",
            "--base",
            &goals,
            "--content",
            "\nShip it, says A.\n\n",
            "-m",
            "goals",
        ],
    );
    assert_eq!(code, 0, "{v}");
    let risks = version(root, "DESIGN.md#Risks");
    let (v, code) = run(
        root,
        "agent-b/1",
        &[
            "update",
            "DESIGN.md#risks",
            "--base",
            &risks,
            "--content",
            "\nFewer, says B.\n\n",
            "-m",
            "risks",
        ],
    );
    assert_eq!(code, 0, "{v}");

    let started = Instant::now();
    let out = watcher.wait_with_output().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "the watcher returned on the change"
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["data"]["timed_out"], false, "{v}");
    let events = v["data"]["events"].as_array().unwrap();
    assert_eq!(events.len(), 1, "{v}");
    assert_eq!(events[0]["heading"], "Risks");
    assert_eq!(events[0]["actor"], "agent-b/1");
    assert_eq!(events[0]["op"], "update_section");
    assert_eq!(events[0]["watch"], "DESIGN.md#Risks");
    assert!(v["data"]["cursor"].as_i64().unwrap() > cursor);

    // The event's version is the base for the watcher's own write; a stale base is exit 3.
    let next = events[0]["version"].as_str().unwrap();
    let (v, code) = run(
        root,
        "agent-w/1",
        &[
            "update",
            "DESIGN.md#Risks",
            "--base",
            &risks,
            "--content",
            "\nStale.\n",
            "-m",
            "stale",
        ],
    );
    assert_eq!(code, 3, "{v}");
    let (v, code) = run(
        root,
        "agent-w/1",
        &[
            "update",
            "DESIGN.md#Risks",
            "--base",
            next,
            "--content",
            "\nFewer, say B and W.\n\n",
            "-m",
            "next",
        ],
    );
    assert_eq!(code, 0, "{v}");

    // Replaying from the first cursor, the whole document shows all three writers in order.
    let since = cursor.to_string();
    let (v, _) = run(
        root,
        "agent-w/1",
        &["watch", "DESIGN.md", "--since", &since],
    );
    let actors: Vec<&str> = v["data"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["actor"].as_str().unwrap())
        .collect();
    assert_eq!(actors, ["agent-a/1", "agent-b/1", "agent-w/1"]);

    // The file follows and holds nothing but what was written.
    let (_, code) = run(root, "human:author", &["materialize", "--wait"]);
    assert_eq!(code, 0);
    let text = std::fs::read_to_string(root.join("DESIGN.md")).unwrap();
    assert!(
        text.contains("Ship it, says A.") && text.contains("Fewer, say B and W."),
        "{text}"
    );
    assert!(
        !text.contains("<!--") && !text.contains("wisp_id"),
        "{text}"
    );
    assert!(!root.join("index.md").exists() && !root.join("log.md").exists());
}

#[test]
fn follow_streams_one_json_line_per_change_and_names_new_sections() {
    let dir = bundle();
    let root = dir.path();
    let (v, _) = run(root, "agent-w/1", &["watch", "DESIGN.md", "--wait", "0"]);
    let since = v["data"]["cursor"].as_i64().unwrap();
    let mut watcher = wisp(root, "agent-w/1")
        .args([
            "watch",
            "DESIGN.md",
            "--follow",
            "--since",
            &since.to_string(),
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let (v, code) = run(
        root,
        "agent-a/1",
        &[
            "add-section",
            "DESIGN.md",
            "--after",
            "Risks",
            "--heading",
            "Mitigations",
            "--content",
            "\nNone yet.\n",
            "-m",
            "add",
        ],
    );
    assert_eq!(code, 0, "{v}");

    let mut line = String::new();
    BufReader::new(watcher.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    watcher.kill().unwrap();
    let _ = watcher.wait();
    let e: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(e["op"], "add_section", "{e}");
    assert_eq!(e["heading"], "Mitigations");
    assert_eq!(e["actor"], "agent-a/1");
    assert_eq!(e["path"], "DESIGN");
}

#[test]
fn a_heading_names_a_section_only_when_it_is_unique_and_never_for_erase() {
    let dir = bundle();
    let root = dir.path();
    let (v, code) = run(root, "agent-a/1", &["cat", "DESIGN.md#Nope"]);
    assert_eq!(code, 6, "{v}");
    let (v, code) = run(
        root,
        "agent-a/1",
        &[
            "add-section",
            "DESIGN.md",
            "--heading",
            "Risks",
            "--content",
            "\nAgain.\n",
            "-m",
            "dup",
        ],
    );
    assert_eq!(code, 0, "{v}");
    let (v, code) = run(root, "agent-a/1", &["cat", "DESIGN.md#Risks"]);
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["error"]["details"]["code"], "ambiguous_section");
    assert_eq!(
        v["error"]["details"]["sections"].as_array().unwrap().len(),
        2
    );
    let (v, code) = run(root, "agent-a/1", &["watch", "DESIGN.md#Risks"]);
    assert_eq!(code, 2, "{v}");
    // Erasure names what it destroys by id.
    let (v, code) = run(
        root,
        "human:author",
        &["erase", "DESIGN.md#Goals", "--reason", "other"],
    );
    assert_eq!(code, 2, "{v}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("bad section id"),
        "{v}"
    );
}
