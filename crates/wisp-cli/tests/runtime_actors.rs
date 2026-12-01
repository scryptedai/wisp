//! With `[runtime] enabled = true`, every actor reaches the runtime through the socket
//! (docs/RUNTIME.md). Only commands that open the store directly are reserved for `human:*`.
#![cfg(unix)]

use serde_json::Value;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const DOC: &str = "# Design\n\nIntro.\n\n## Goals\n\nShip it.\n\n## Risks\n\nMany.\n";

fn wisp(root: &Path, actor: &str) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_wisp"));
    c.current_dir(root)
        .arg("--actor")
        .arg(actor)
        .env_remove("WISP_MASTER_KEY")
        .env_remove("WISP_ACTOR")
        .env_remove("WISP_RUNTIME_DIRECT");
    c
}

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

/// Kills the runtime when the test ends, pass or fail.
struct Runtime(Child);

impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn serve(root: &Path) -> Runtime {
    let child = wisp(root, "process:runtime/0.1")
        .args(["runtime", "--serve"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let runtime = Runtime(child);
    let sock = root.join(".wisp/runtime.sock");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !sock.exists() {
        assert!(Instant::now() < deadline, "runtime did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    runtime
}

fn bundle() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("DESIGN.md"), DOC).unwrap();
    assert_eq!(run(root, "human:author", &["init", "--markdown"]).1, 0);
    assert_eq!(run(root, "human:author", &["record", "-m", "first"]).1, 0);
    let (v, code) = run(
        root,
        "human:author",
        &["config", "set", "runtime.enabled", "true"],
    );
    assert_eq!(code, 0, "{v}");
    dir
}

/// `data` of a socket reply, whichever way the command wraps it.
fn data(v: &Value) -> &Value {
    if v["data"]["data"].is_object() {
        &v["data"]["data"]
    } else {
        &v["data"]
    }
}

#[test]
fn agent_actors_read_write_and_watch_through_the_socket() {
    let dir = bundle();
    let root = dir.path();

    // No runtime yet: the failure names the missing runtime, not the actor.
    let (v, code) = run(root, "agent-a/1", &["cat", "DESIGN.md"]);
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["error"]["details"]["code"], "runtime_unavailable");

    let _runtime = serve(root);
    for args in [
        vec!["cat", "DESIGN.md"],
        vec!["cat", "DESIGN.md#Risks"],
        vec!["why", "DESIGN.md#Risks"],
        vec!["impact", "DESIGN.md"],
        vec!["tokens", "DESIGN.md"],
        vec!["pack", "DESIGN.md", "--budget", "500"],
        vec!["search", "Ship"],
        vec!["feed", "--since", "0"],
        vec!["watch", "DESIGN.md", "--since", "0"],
    ] {
        let (v, code) = run(root, "agent-a/1", &args);
        assert_eq!(code, 0, "{args:?}: {v}");
    }

    let (v, _) = run(root, "agent-w/1", &["watch", "DESIGN.md", "--wait", "0"]);
    let since = v["data"]["cursor"].as_i64().unwrap();
    // A watcher that is an agent waits on a section; two other agents write.
    let watcher = wisp(root, "agent-w/1")
        .args([
            "subscribe",
            "DESIGN.md#Risks",
            "--wait",
            "30",
            "--since",
            &since.to_string(),
            "--json",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let (v, _) = run(root, "agent-a/1", &["cat", "DESIGN.md#Goals"]);
    let goals = data(&v)["version"].as_str().unwrap().to_string();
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
    let (v, _) = run(root, "agent-b/1", &["cat", "DESIGN.md#Risks"]);
    let risks = data(&v)["version"].as_str().unwrap().to_string();
    let (v, code) = run(
        root,
        "agent-b/1",
        &[
            "update",
            "DESIGN.md#Risks",
            "--base",
            &risks,
            "--content",
            "\nFewer, says B.\n\n",
            "-m",
            "risks",
        ],
    );
    assert_eq!(code, 0, "{v}");
    let out = watcher.wait_with_output().unwrap();
    let seen: Value = serde_json::from_slice(&out.stdout).unwrap();
    let events = seen["data"]["events"].as_array().unwrap();
    assert_eq!(events.len(), 1, "{seen}");
    assert_eq!(events[0]["heading"], "Risks");
    assert_eq!(events[0]["actor"], "agent-b/1");

    // A stale base is still the ordinary conflict, and the other write verbs go through.
    let (v, code) = run(
        root,
        "agent-c/1",
        &[
            "update",
            "DESIGN.md#Risks",
            "--base",
            &risks,
            "--content",
            "x",
            "-m",
            "stale",
        ],
    );
    assert_eq!(code, 3, "{v}");
    let (v, code) = run(
        root,
        "agent-c/1",
        &[
            "add-section",
            "DESIGN.md",
            "--after",
            "Risks",
            "--heading",
            "Plan",
            "--content",
            "\nP.\n",
            "-m",
            "add",
        ],
    );
    assert_eq!(code, 0, "{v}");
    let (v, code) = run(
        root,
        "agent-c/1",
        &[
            "create",
            "notes/todo.md",
            "--content",
            "# Todo\n\n## Open\n\nNothing.\n",
            "-m",
            "new",
        ],
    );
    assert_eq!(code, 0, "{v}");
    let (v, code) = run(root, "agent-c/1", &["cat", "notes/todo.md#Open"]);
    assert_eq!(code, 0, "{v}");
    for args in [
        vec!["set", "notes/todo.md", "owner", "c"],
        vec!["unset", "notes/todo.md", "owner"],
        vec!["lifecycle", "notes/todo.md", "stable"],
        vec![
            "source",
            "add",
            "notes/todo.md",
            "--id",
            "s1",
            "--title",
            "Spec",
        ],
        vec!["source", "rm", "notes/todo.md", "--id", "s1"],
        vec![
            "remove-section",
            "DESIGN.md#Plan",
            "--base",
            "any",
            "-m",
            "rm",
        ],
    ] {
        let (v, code) = run(root, "agent-c/1", &args);
        assert_eq!(code, 0, "{args:?}: {v}");
    }
    // The default source id needs a direct read, so the socket path asks for one.
    let (v, code) = run(
        root,
        "agent-c/1",
        &["source", "add", "notes/todo.md", "--title", "x"],
    );
    assert_eq!(code, 2, "{v}");
    assert!(
        v["error"]["message"].as_str().unwrap().contains("--id"),
        "{v}"
    );
}

#[test]
fn only_direct_store_access_is_reserved_for_people() {
    let dir = bundle();
    let root = dir.path();
    let _runtime = serve(root);

    // `status` has no socket form: it opens the store, which the runtime owns.
    let (v, code) = run(root, "agent-a/1", &["status"]);
    assert_eq!(code, 2, "{v}");
    assert_eq!(
        v["error"]["details"]["code"],
        "runtime_direct_open_forbidden"
    );
    let message = v["error"]["message"].as_str().unwrap();
    assert!(message.contains("served over the socket"), "{message}");
    let (v, code) = run(root, "human:author", &["status"]);
    assert_eq!(code, 0, "{v}");
}
