use std::path::PathBuf;
use std::time::Duration;

use super::{
    CodeAnswer, HandshakeError, MAX_ANSWER_BYTES, MAX_LINE_BYTES, PROTOCOL, Request, Response,
    SessionRequest, Token, decode, decode_code_answer, decode_request, decode_response, encode,
    read_answer_async, read_attach_answer_async, read_code_answer_async, read_line_async,
    write_answer_async, write_line_async,
};
use crate::code::model::CodeMetrics;
use crate::code::service::CodeExecution;
use crate::mcp::freshness::{Freshness, IndexState};
use crate::query::{FailureKind, ToolError};

fn session() -> SessionRequest {
    SessionRequest {
        cwd: PathBuf::from("/abs/path"),
        server: Some("https://example.invalid".to_string()),
        tenant: None,
        codebase: None,
        token: Some(Token::new("super-secret-value")),
        resync_secs: Some(30),
        tool_deadline_secs: Some(45),
        update_check: true,
        code_fixture: None,
        code_simulate_rtt_ms: 0,
    }
}

#[test]
fn attach_request_round_trips_through_one_line() {
    let line = encode(&Request::attach("0.2.0", session())).expect("encode attach");
    assert_eq!(line.last(), Some(&b'\n'));
    let decoded = decode_request(&line).expect("decode attach");
    let Request::Attach {
        protocol,
        version,
        session,
    } = decoded
    else {
        panic!("expected an attach request");
    };
    assert_eq!(protocol, PROTOCOL);
    assert_eq!(version, "0.2.0");
    assert_eq!(session.cwd, PathBuf::from("/abs/path"));
    assert_eq!(
        session.token.as_ref().map(Token::expose),
        Some("super-secret-value")
    );
    assert_eq!(session.resync_secs, Some(30));
    assert_eq!(session.tool_deadline_secs, Some(45));
    assert!(session.update_check);
}

/// A client that predates `tool_deadline_secs` must still attach, and the
/// daemon reads its silence as "use the default".
#[test]
fn an_attach_body_without_a_tool_deadline_decodes_to_none() {
    let line = br#"{"kind":"attach","protocol":1,"version":"0.2.0","session":{"cwd":"/abs/path","update_check":true}}"#;
    let Ok(Request::Attach { session, .. }) = decode_request(line) else {
        panic!("an older client's attach body must decode");
    };
    assert_eq!(session.tool_deadline_secs, None);
}

#[test]
fn status_and_stop_requests_round_trip() {
    let status = encode(&Request::status()).expect("encode status");
    assert!(matches!(
        decode_request(&status),
        Ok(Request::Status { protocol }) if protocol == PROTOCOL
    ));
    let stop = encode(&Request::stop()).expect("encode stop");
    assert!(matches!(
        decode_request(&stop),
        Ok(Request::Stop { protocol }) if protocol == PROTOCOL
    ));
}

#[test]
fn an_indexed_path_request_round_trips_with_its_root_and_file_name() {
    let line = encode(&Request::indexed_paths(PathBuf::from("/repo"), "lib.rs"))
        .expect("encode indexed_paths");

    let Ok(Request::IndexedPaths {
        protocol,
        root,
        file_name,
    }) = decode_request(&line)
    else {
        panic!("an indexed-path request decodes");
    };
    assert_eq!(protocol, PROTOCOL);
    assert_eq!(root, PathBuf::from("/repo"));
    assert_eq!(file_name, "lib.rs");
}

#[test]
fn code_request_and_code_answers_round_trip() {
    let req_line = encode(&Request::code(
        "0.5.0",
        session(),
        "find(\"run\")".to_owned(),
        Some(1500),
        Some("cb-1".to_owned()),
    ))
    .expect("encode code request");
    let Ok(Request::Code {
        protocol,
        version,
        session: decoded_session,
        js,
        budget,
        codebase,
    }) = decode_request(&req_line)
    else {
        panic!("expected a code request");
    };
    assert_eq!(protocol, PROTOCOL);
    assert_eq!(version, "0.5.0");
    assert_eq!(decoded_session.cwd, PathBuf::from("/abs/path"));
    assert_eq!(js, "find(\"run\")");
    assert_eq!(budget, Some(1500));
    assert_eq!(codebase.as_deref(), Some("cb-1"));

    let execution = CodeExecution {
        text: "src/lib.rs\n1: fn run()\n".to_owned(),
        warnings: vec!["partial graph".to_owned()],
        freshness: Some(Freshness {
            state: IndexState::Current,
            indexed_revision: Some("abc".to_owned()),
            graph_fresh: Some(true),
        }),
        complete: false,
        update_note: Some("(semctl update available)".to_owned()),
        metrics: CodeMetrics {
            rounds: 1,
            lookups: 2,
            wire_bytes: 256,
            js_ms: 4,
            total_ms: 19,
        },
    };
    let ok_line = encode(&CodeAnswer::ok("0.5.0", execution)).expect("encode code ok");
    let Ok(CodeAnswer::Ok {
        execution: decoded, ..
    }) = decode_code_answer(&ok_line)
    else {
        panic!("expected CodeAnswer::Ok");
    };
    assert_eq!(decoded.text, "src/lib.rs\n1: fn run()\n");
    assert_eq!(decoded.warnings, vec!["partial graph"]);
    assert!(!decoded.complete);
    assert_eq!(decoded.metrics.lookups, 2);

    let err = ToolError::new(
        "code",
        FailureKind::GraphLoading {
            after: Duration::from_secs(7),
        },
        "loading",
    );
    let err_line = encode(&CodeAnswer::err("0.5.0", err.to_wire())).expect("encode code err");
    let Ok(CodeAnswer::Err { error, .. }) = decode_code_answer(&err_line) else {
        panic!("expected CodeAnswer::Err");
    };
    let restored = error.into_tool_error();
    assert_eq!(restored.to_string(), err.to_string());
}

#[test]
fn attached_and_rejected_responses_round_trip() {
    let attached = encode(&Response::attached("0.2.0", "session-1")).expect("encode attached");
    let Ok(Response::Attached {
        protocol,
        version,
        session_id,
    }) = decode_response(&attached)
    else {
        panic!("expected an attached response");
    };
    assert_eq!(protocol, PROTOCOL);
    assert_eq!(version, "0.2.0");
    assert_eq!(session_id, "session-1");

    let rejected = encode(&Response::rejected("0.2.0", "no")).expect("encode rejected");
    let Ok(Response::Rejected { reason, .. }) = decode_response(&rejected) else {
        panic!("expected a rejected response");
    };
    assert_eq!(reason, "no");
}

#[test]
fn kind_names_match_the_documented_wire_form() {
    let line = encode(&Request::attach("0.2.0", session())).expect("encode attach");
    let text = String::from_utf8(line).expect("attach line is utf-8");
    assert!(text.contains("\"kind\":\"attach\""), "{text}");
    let line = encode(&Response::attached("0.2.0", "s")).expect("encode attached");
    let text = String::from_utf8(line).expect("attached line is utf-8");
    assert!(text.contains("\"kind\":\"attached\""), "{text}");
}

#[tokio::test]
async fn oversized_line_is_rejected_before_it_is_parsed() {
    let mut oversized = vec![b'x'; MAX_LINE_BYTES + 16];
    oversized.push(b'\n');
    let error = read_line_async(&mut oversized.as_slice())
        .await
        .expect_err("too long");
    assert!(matches!(error, HandshakeError::LineTooLong), "{error:?}");
}

/// The attach answer gets a longer wait, not a longer line: its bound is
/// still the handshake bound.
#[tokio::test]
async fn the_attach_answer_reader_keeps_the_handshake_line_bound() {
    let mut oversized = vec![b'x'; MAX_LINE_BYTES + 16];
    oversized.push(b'\n');
    let error = read_attach_answer_async(&mut oversized.as_slice())
        .await
        .expect_err("too long");
    assert!(matches!(error, HandshakeError::LineTooLong), "{error:?}");

    let mut wire: Vec<u8> = Vec::new();
    write_line_async(&mut wire, &Response::attached("0.2.0", "s"))
        .await
        .expect("write attached");
    let line = read_attach_answer_async(&mut wire.as_slice())
        .await
        .expect("read the attach answer");
    assert!(matches!(
        decode_response(&line),
        Ok(Response::Attached { .. })
    ));
}

#[tokio::test]
async fn code_answer_reader_accepts_large_payloads_within_custom_timeout() {
    let big = CodeExecution {
        text: "a".repeat(MAX_LINE_BYTES + 128),
        warnings: Vec::new(),
        freshness: None,
        complete: true,
        update_note: None,
        metrics: CodeMetrics::default(),
    };
    let mut wire = Vec::new();
    write_answer_async(&mut wire, &CodeAnswer::ok("0.5.0", big))
        .await
        .expect("write large code answer");
    let line = read_code_answer_async(&mut wire.as_slice(), Duration::from_secs(30))
        .await
        .expect("read large code answer");
    let Ok(CodeAnswer::Ok { execution, .. }) = decode_code_answer(&line) else {
        panic!("expected CodeAnswer::Ok");
    };
    assert_eq!(execution.text.len(), MAX_LINE_BYTES + 128);
}

#[tokio::test]
async fn a_line_at_the_limit_is_accepted() {
    let mut line = vec![b'x'; MAX_LINE_BYTES - 1];
    line.push(b'\n');
    let read = read_line_async(&mut line.as_slice())
        .await
        .expect("line at the limit");
    assert_eq!(read.len(), MAX_LINE_BYTES - 1);
}

/// A status answer carries one entry per checkout. The daemon serves a
/// thousand of them, so the answer must not be cut off at the handshake
/// bound.
#[tokio::test]
async fn a_control_answer_may_be_longer_than_a_handshake_line() {
    let long = "c".repeat(MAX_LINE_BYTES * 2);
    let mut wire = Vec::new();
    write_answer_async(&mut wire, &long)
        .await
        .expect("write an answer above the handshake bound");
    let error = read_line_async(&mut wire.as_slice())
        .await
        .expect_err("the handshake bound still applies to a handshake line");
    assert!(matches!(error, HandshakeError::LineTooLong), "{error:?}");

    let read = read_answer_async(&mut wire.as_slice())
        .await
        .expect("read the answer");
    let decoded: String = serde_json::from_slice(&read).expect("decode the answer");
    assert_eq!(decoded, long);
}

#[tokio::test]
async fn an_answer_above_the_answer_bound_is_refused() {
    let error = write_answer_async(&mut Vec::new(), &"c".repeat(MAX_ANSWER_BYTES))
        .await
        .expect_err("above the answer bound");
    assert!(matches!(error, HandshakeError::LineTooLong), "{error:?}");
}

#[test]
fn oversized_message_is_rejected_by_the_encoder() {
    let mut oversized = session();
    oversized.codebase = Some("c".repeat(MAX_LINE_BYTES));
    let error = encode(&Request::attach("0.2.0", oversized)).expect_err("too long");
    assert!(matches!(error, HandshakeError::LineTooLong), "{error:?}");
}

#[test]
fn mismatched_protocol_is_rejected() {
    let line = br#"{"kind":"status","protocol":99}"#;
    let error = decode_request(line).expect_err("protocol mismatch");
    assert!(
        matches!(
            error,
            HandshakeError::ProtocolMismatch {
                expected: PROTOCOL,
                received: 99
            }
        ),
        "{error:?}"
    );
}

#[test]
fn unknown_kind_is_rejected() {
    let line = br#"{"kind":"detach","protocol":1}"#;
    let error = decode_request(line).expect_err("unknown kind");
    assert!(
        matches!(&error, HandshakeError::UnknownKind(kind) if kind == "detach"),
        "{error:?}"
    );
}

#[test]
fn a_response_kind_is_not_accepted_as_a_request() {
    let line = encode(&Response::attached("0.2.0", "s")).expect("encode attached");
    let error = decode_request(&line).expect_err("wrong direction");
    assert!(
        matches!(&error, HandshakeError::UnknownKind(kind) if kind == "attached"),
        "{error:?}"
    );
}

#[test]
fn a_malformed_line_is_rejected() {
    let error = decode_request(b"not json").expect_err("malformed");
    assert!(matches!(error, HandshakeError::Malformed(_)), "{error:?}");
}

#[test]
fn debug_of_an_attach_request_hides_the_token() {
    let rendered = format!("{:?}", Request::attach("0.2.0", session()));
    assert!(!rendered.contains("super-secret-value"), "{rendered}");
    assert!(rendered.contains("Token(redacted)"), "{rendered}");
}

#[test]
fn debug_of_a_token_hides_the_secret() {
    let rendered = format!("{:?}", Token::new("super-secret-value"));
    assert_eq!(rendered, "Token(redacted)");
}

#[tokio::test]
async fn a_written_line_reads_back_as_the_same_message() {
    let mut wire: Vec<u8> = Vec::new();
    write_line_async(&mut wire, &Response::attached("0.2.0", "s"))
        .await
        .expect("write attached");
    let mut source = wire.as_slice();
    let line = read_line_async(&mut source).await.expect("read attached");
    assert!(matches!(
        decode_response(&line),
        Ok(Response::Attached { .. })
    ));

    let mut wire: Vec<u8> = Vec::new();
    write_line_async(&mut wire, &Request::status())
        .await
        .expect("write status");
    let mut source = wire.as_slice();
    let line = read_line_async(&mut source).await.expect("read status");
    assert!(matches!(decode_request(&line), Ok(Request::Status { .. })));
}

#[tokio::test]
async fn asynchronous_read_stops_at_the_newline_byte() {
    let mut source: &[u8] = b"{\"kind\":\"stop\",\"protocol\":1}\nleftover";
    let line = read_line_async(&mut source).await.expect("read stop");
    assert!(matches!(decode_request(&line), Ok(Request::Stop { .. })));
    assert_eq!(source, b"leftover");
}

#[tokio::test]
async fn asynchronous_read_reports_a_closed_peer() {
    let mut source: &[u8] = b"partial";
    let error = read_line_async(&mut source).await.expect_err("closed");
    assert!(matches!(error, HandshakeError::Closed), "{error:?}");
}

#[test]
fn an_empty_known_kind_list_rejects_every_line() {
    let error =
        decode::<Request>(br#"{"kind":"status","protocol":1}"#, &[]).expect_err("no kind is known");
    assert!(matches!(error, HandshakeError::UnknownKind(_)), "{error:?}");
}
