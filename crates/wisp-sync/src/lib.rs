//! `wisp-sync`: the replica protocol (§11.6).
//!
//! Trusted local-path push/pull, **`wisp/v2` replay** over HTTP ([`v2`], `docs/HUB.md`), and
//! **stdio cold-pack** push/pull over JSON-lines framing.
//! `serve --stdio` also accepts a legacy third-line local bundle path on the same machine.

pub mod credentials;
mod http;
mod local;
mod pack;
mod protocol;
mod stdio;
mod stdio_transport;
mod transport;
pub mod v2;

pub use http::{http_status_for, serve_http, serve_http_with, HttpHandle, HttpOptions, HttpServer};
pub use local::{fetch, init_trusted_replica, parse_local_url, pull, push};
pub use protocol::{client_hello_frames, server_ack_line, Message};
pub use stdio::{
    client_pull_cold_pack, client_push_cold_pack, serve_pull_cold_pack, serve_push_cold_pack,
};
pub use transport::{
    clone_remote, default_clone_dir, http_info, parse_remote_url, pull_remote, pull_remote_named,
    push_remote, CloneOptions, RemoteTarget,
};

pub const PROTOCOL_VERSION: u32 = 1;

use serde_json::{json, Value};
use std::io::{self, BufRead, BufReader, Write};
use wisp_engine::repo::{Repository, Unlock};
use wisp_model::*;

/// Legacy entry point (returns not implemented for unknown remotes).
pub fn sync() -> Result<Value> {
    Err(WispError::not_implemented(
        "use push/pull with a configured remote or file:// path (M8)",
    ))
}

/// `wisp serve --stdio`: Hello + PushRef, then **ColdPack** (remote) or a legacy third-line path (local).
pub fn serve_stdio(repo: &mut Repository, unlock: &Unlock) -> Result<Value> {
    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let (session, transport) = protocol::server_handshake(repo, &mut reader)?;
    let mut stdout = io::stdout();
    if transport == "cold_pack_pull" {
        let protocol::RefSession::Pull(ref_name) = session else {
            return Err(WispError::usage("cold_pack_pull requires PullRef"));
        };
        let result = stdio::serve_pull_cold_pack(repo, &ref_name, &mut stdout)?;
        return Ok(json!({
            "serve": "stdio",
            "ref": ref_name,
            "pull": result,
            "mode": "cold_pack_pull"
        }));
    }
    if transport == "cold_pack" {
        let protocol::RefSession::Push(ref_name) = session else {
            return Err(WispError::usage("cold_pack push requires PushRef"));
        };
        let result =
            stdio::serve_push_cold_pack(repo, unlock, &ref_name, &mut reader, &mut stdout)?;
        return Ok(json!({
            "serve": "stdio",
            "ref": ref_name,
            "push": result,
            "mode": "cold_pack"
        }));
    }
    let protocol::RefSession::Push(ref_name) = session else {
        return Err(WispError::usage("local_path stdio serve requires PushRef"));
    };
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|e| WispError::internal(e.to_string()))?;
    let path = local::parse_local_url(line.trim())?;
    let mut client = Repository::open(&path, unlock)?;
    let result = local::push(&mut client, repo.root.as_path(), &ref_name, unlock)?;
    protocol::write_message(
        &mut stdout,
        &Message::Done {
            result: result.clone(),
        },
    )?;
    stdout.flush()?;
    Ok(json!({
        "serve": "stdio",
        "ref": ref_name,
        "push": result,
        "mode": "local_path"
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use wisp_engine::record::{record, RecordOptions};
    use wisp_engine::repo::MAIN_REF;

    fn fixture() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("bundle");
        std::fs::create_dir_all(&root).unwrap();
        std::env::remove_var("WISP_MASTER_KEY");
        (dir, root)
    }

    #[test]
    fn protocol_hello_golden() {
        let frames = client_hello_frames("01J0000000000000000000000", "main");
        assert_eq!(
            frames[0],
            include_str!("../tests/data/hello_golden.json").trim()
        );
        assert_eq!(frames[1], r#"{"type":"push_ref","ref":"main"}"#);
        assert_eq!(
            server_ack_line(),
            include_str!("../tests/data/ack_golden.json").trim()
        );
    }

    #[test]
    fn local_push_pull_roundtrip() {
        let (_dir, a_root) = fixture();
        let b_root = _dir.path().join("replica");
        std::fs::create_dir_all(&a_root).unwrap();
        std::fs::write(
            a_root.join("doc.md"),
            "---\ntype: Note\ntitle: Sync\n---\n\n## One\n\nbody\n",
        )
        .unwrap();
        let mut a = wisp_engine::Repository::init(&a_root, "0.2", &Unlock::default()).unwrap();
        record(
            &mut a,
            &RecordOptions {
                actor: Some("human:test".into()),
                message: Some("record".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let head_a = wisp_store::Ledger::head(a.ledger.conn(), MAIN_REF)
            .unwrap()
            .unwrap();
        drop(a);
        let mut b = init_trusted_replica(&b_root, &a_root, &Unlock::default()).unwrap();
        let mut a = wisp_engine::Repository::open(&a_root, &Unlock::default()).unwrap();
        let push = push(&mut a, &b_root, MAIN_REF, &Unlock::default()).unwrap();
        assert_eq!(push["changesets"].as_u64(), Some(1));
        let head_b = wisp_store::Ledger::head(b.ledger.conn(), MAIN_REF)
            .unwrap()
            .unwrap();
        assert_eq!(head_a, head_b);

        std::fs::write(
            a_root.join("doc.md"),
            "---\ntype: Note\ntitle: Sync\n---\n\n## One\n\nbody2\n",
        )
        .unwrap();
        record(
            &mut a,
            &RecordOptions {
                actor: Some("human:test".into()),
                message: Some("record2".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let head_a2 = wisp_store::Ledger::head(a.ledger.conn(), MAIN_REF)
            .unwrap()
            .unwrap();
        pull(&mut b, &a_root, MAIN_REF, &Unlock::default()).unwrap();
        let head_b2 = wisp_store::Ledger::head(b.ledger.conn(), MAIN_REF)
            .unwrap()
            .unwrap();
        assert_eq!(head_a2, head_b2);
    }

    #[test]
    fn server_handshake_reads_ref() {
        let (_dir, root) = fixture();
        let repo = wisp_engine::Repository::init(&root, "0.2", &Unlock::default()).unwrap();
        let id = repo.repo_id().to_string();
        let mut input = Cursor::new(format!(
            "{}\n{}\n",
            client_hello_frames(&id, "main")[0],
            client_hello_frames(&id, "main")[1],
        ));
        let (session, transport) = protocol::server_handshake(&repo, &mut input).unwrap();
        assert_eq!(session, protocol::RefSession::Push("main".to_string()));
        assert_eq!(transport, "local_path");
    }
}
