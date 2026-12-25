#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
use crate::client;
#[cfg(unix)]
use crate::code::service::CodeInput;
#[cfg(unix)]
use crate::daemon::VERSION;
#[cfg(unix)]
use crate::daemon::serve::{Daemon, Sessions};
#[cfg(unix)]
use crate::engine::Engine;
#[cfg(unix)]
use crate::engine::coordinator::IdleReconciler;
#[cfg(unix)]
use crate::ipc::Stream;
#[cfg(unix)]
use crate::ipc::handshake::{
    self, CodeAnswer, PROTOCOL, SessionRequest, Token, decode_code_answer, read_code_answer_async,
};
#[cfg(unix)]
use crate::session::SessionContext;

#[cfg(unix)]
fn fixture_session(cwd: PathBuf, fixture: PathBuf) -> SessionRequest {
    SessionRequest {
        cwd,
        server: None,
        tenant: None,
        codebase: None,
        token: None,
        resync_secs: None,
        tool_deadline_secs: Some(15),
        update_check: false,
        code_fixture: Some(fixture),
        code_simulate_rtt_ms: 0,
    }
}

#[cfg(unix)]
fn write_minimal_fixture(dir: &std::path::Path) -> PathBuf {
    std::fs::write(dir.join("lib.rs"), "pub fn alpha() -> i32 { 42 }\n").expect("write lib.rs");
    let fixture_path = dir.join("fixture.json");
    let snapshot = serde_json::json!({
        "paths": ["lib.rs"],
        "symbols": [
            {
                "name": "alpha",
                "owner": "",
                "qual": "alpha",
                "kind": "fn",
                "path": 0,
                "line": 1,
                "end": 1,
                "sig": "pub fn alpha() -> i32",
                "is_test": false,
                "parent": null
            }
        ],
        "refs": [],
        "meaning": {}
    });
    std::fs::write(
        &fixture_path,
        serde_json::to_vec(&snapshot).expect("serialize fixture"),
    )
    .expect("write fixture");
    fixture_path
}

#[cfg(unix)]
#[tokio::test]
async fn code_rpc_executes_fixture_and_returns_structured_answer() {
    let temp = tempfile::tempdir().expect("tempdir");
    let fixture = write_minimal_fixture(temp.path());
    let daemon = Daemon::for_test(Engine::for_test(Arc::new(IdleReconciler)));
    let (client_sock, server_sock) = tokio::net::UnixStream::pair().expect("socket pair");
    let mut client = Stream::Socket(client_sock);
    let server = Stream::Socket(server_sock);

    let connection = Sessions::connect(daemon.sessions().clone());
    let server_task = tokio::spawn({
        let daemon = daemon.clone();
        let session = fixture_session(temp.path().to_path_buf(), fixture);
        async move {
            super::serve(
                &daemon,
                server,
                PROTOCOL,
                VERSION,
                session,
                CodeInput {
                    js: "find(\"alpha\")".to_owned(),
                    budget: None,
                    codebase: None,
                },
                connection,
            )
            .await;
        }
    });

    let line = read_code_answer_async(&mut client, Duration::from_secs(5))
        .await
        .expect("read code answer");
    server_task.await.expect("server task finishes");
    let answer = decode_code_answer(&line).expect("decode code answer");
    let CodeAnswer::Ok {
        version, execution, ..
    } = answer
    else {
        panic!("expected CodeAnswer::Ok, got {answer:?}");
    };
    assert_eq!(version, VERSION);
    assert!(execution.text.contains("alpha"), "{}", execution.text);
    assert!(execution.complete);
    assert!(execution.metrics.rounds >= 1);
}

#[cfg(unix)]
#[tokio::test]
async fn code_rpc_observes_shared_engine_first_index_gate_across_sessions() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(temp.path()).expect("canonicalize tempdir");
    let engine = Engine::for_test(Arc::new(IdleReconciler));
    let daemon = Daemon::for_test(engine.clone());

    let session = SessionRequest {
        cwd: root.clone(),
        server: Some("http://127.0.0.1:9".to_owned()),
        tenant: Some("test-tenant".to_owned()),
        codebase: None,
        token: Some(Token::new("test-token")),
        resync_secs: None,
        tool_deadline_secs: Some(15),
        update_check: false,
        code_fixture: None,
        code_simulate_rtt_ms: 0,
    };

    // Simulate another MCP session starting `index_codebase` on the same
    // checkout and failing during registration.
    let attach_context = SessionContext::from_handshake(session.clone()).expect("session context");
    let attach_client = client::from_context(
        &attach_context,
        engine.transport(),
        Some(engine.scheduler().remote_permits()),
    )
    .expect("build attach client");
    let (_lease, gate) = engine
        .registry()
        .attach_first_index(attach_client, root, None)
        .await
        .expect("attach first index");
    gate.finish(Err("embedding job 9 failed".to_owned())).await;

    let (client_sock, server_sock) = tokio::net::UnixStream::pair().expect("socket pair");
    let mut client = Stream::Socket(client_sock);
    let server = Stream::Socket(server_sock);
    let connection = Sessions::connect(daemon.sessions().clone());

    let server_task = tokio::spawn({
        let daemon = daemon.clone();
        async move {
            super::serve(
                &daemon,
                server,
                PROTOCOL,
                VERSION,
                session,
                CodeInput {
                    js: "find(\"alpha\")".to_owned(),
                    budget: None,
                    codebase: None,
                },
                connection,
            )
            .await;
        }
    });

    let line = read_code_answer_async(&mut client, Duration::from_secs(5))
        .await
        .expect("read code answer");
    server_task.await.expect("server task finishes");
    let answer = decode_code_answer(&line).expect("decode code answer");
    let CodeAnswer::Err { error, .. } = answer else {
        panic!("expected CodeAnswer::Err for failed shared first-index gate, got {answer:?}");
    };
    let restored = error.into_tool_error();
    assert!(
        restored.to_string().contains("embedding job 9 failed"),
        "{restored}"
    );
    assert!(
        restored
            .to_string()
            .contains("call index_codebase for this path"),
        "{restored}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn code_rpc_cancels_quickjs_promptly_when_peer_disconnects() {
    let temp = tempfile::tempdir().expect("tempdir");
    let fixture = write_minimal_fixture(temp.path());
    let daemon = Daemon::for_test(Engine::for_test(Arc::new(IdleReconciler)));
    let (client_sock, server_sock) = tokio::net::UnixStream::pair().expect("socket pair");
    let server = Stream::Socket(server_sock);
    let connection = Sessions::connect(daemon.sessions().clone());

    let started = Instant::now();
    let server_task = tokio::spawn({
        let daemon = daemon.clone();
        let session = fixture_session(temp.path().to_path_buf(), fixture);
        async move {
            super::serve(
                &daemon,
                server,
                PROTOCOL,
                VERSION,
                session,
                CodeInput {
                    js: "while (true) {}".to_owned(),
                    budget: None,
                    codebase: None,
                },
                connection,
            )
            .await;
        }
    });

    // Give QuickJS a brief moment to enter the loop, then close the client.
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(client_sock);

    tokio::time::timeout(Duration::from_secs(1), server_task)
        .await
        .expect("disconnect must abort QuickJS far before the 3 s pass timeout")
        .expect("server task exits cleanly");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "cancellation took {:?}",
        started.elapsed()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn code_rpc_rejects_mismatched_client_version() {
    let daemon = Daemon::for_test(Engine::for_test(Arc::new(IdleReconciler)));
    let (client_sock, server_sock) = tokio::net::UnixStream::pair().expect("socket pair");
    let mut client = Stream::Socket(client_sock);
    let server = Stream::Socket(server_sock);
    let connection = Sessions::connect(daemon.sessions().clone());

    let server_task = tokio::spawn({
        let daemon = daemon.clone();
        async move {
            super::serve(
                &daemon,
                server,
                PROTOCOL,
                "0.0.1",
                fixture_session(PathBuf::from("/abs"), PathBuf::from("/abs/f.json")),
                CodeInput {
                    js: "1 + 1".to_owned(),
                    budget: None,
                    codebase: None,
                },
                connection,
            )
            .await;
        }
    });

    let line = handshake::read_answer_async(&mut client)
        .await
        .expect("read refusal");
    server_task.await.expect("server task finishes");
    let Ok(CodeAnswer::Rejected { reason, .. }) = decode_code_answer(&line) else {
        panic!("expected CodeAnswer::Rejected");
    };
    assert!(reason.contains("0.0.1"), "{reason}");
    assert!(reason.contains(VERSION), "{reason}");
}
