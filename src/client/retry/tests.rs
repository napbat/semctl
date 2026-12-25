//! Tests of the retry and deadline rules against a loopback stub server.
//!
//! The stub answers over real sockets, so these tests use the real clock and
//! small times. A paused clock would jump forward while a socket is idle.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use tokio::time::Instant;

use super::{
    DEADLINE_MARGIN, GATEWAY_RETRY_DELAY, Idempotency, LOADING_RETRY_BUDGET, LoadingRetry,
    allows_wait, is_gateway_status, usable_until,
};
use crate::client::stub::{Reply, Stub};
use crate::client::{ApiFailure, Client, LoadingKind, PartialAnswers};
use crate::query::ToolError;

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Probe {
    ok: bool,
}

const PROBE: &str = r#"{"ok":true}"#;

fn client(stub: &Stub) -> Client {
    Client::for_test_server(&stub.url)
}

/// A client whose requests must all end within `seconds` from now.
fn within(client: Client, seconds: f64) -> Client {
    client.with_deadline(Some(Instant::now() + Duration::from_secs_f64(seconds)))
}

fn failure(error: &anyhow::Error) -> &ApiFailure {
    error
        .downcast_ref::<ApiFailure>()
        .expect("the error must carry the typed failure")
}

#[tokio::test(start_paused = true)]
async fn exhausting_the_loading_retry_budget_memoizes_the_typed_failure() {
    let client = Client::for_test_server("http://127.0.0.1:1");
    let mut loading = LoadingRetry::new(&client.loading_memo, GRAPH_A);
    tokio::time::advance(LOADING_RETRY_BUDGET).await;
    let error = ApiFailure::new(
        reqwest::StatusCode::CONFLICT,
        Some("GraphLoading".into()),
        Some(Duration::from_secs(1)),
        "loading".into(),
    )
    .into();

    let error = loading
        .retry_after(&client, error)
        .expect_err("the loading retry budget is exhausted");
    assert_eq!(failure(&error).loading_kind(), Some(LoadingKind::Graph));
    assert!(
        client
            .loading_memo
            .contains("a", LoadingKind::Graph, Instant::now())
    );
}

/// Session history showed graph restores that lasted minutes. A call that waited
/// until its 25 s deadline almost never got an answer, so the wait stops at the
/// loading budget even when the deadline leaves more time.
#[tokio::test(start_paused = true)]
async fn a_loading_wait_stops_after_five_seconds_while_the_deadline_leaves_time() {
    let client = Client::for_test_server("http://127.0.0.1:1")
        .with_deadline(Some(Instant::now() + Duration::from_secs(25)));
    let mut loading = LoadingRetry::new(&client.loading_memo, GRAPH_A);
    let loading_answer = || -> anyhow::Error {
        ApiFailure::new(
            reqwest::StatusCode::CONFLICT,
            Some("GraphLoading".into()),
            Some(Duration::from_secs(1)),
            "loading".into(),
        )
        .into()
    };

    tokio::time::advance(Duration::from_secs(3)).await;
    assert_eq!(
        loading
            .retry_after(&client, loading_answer())
            .expect("a retry still fits in the loading budget"),
        Duration::from_secs(1)
    );

    tokio::time::advance(Duration::from_secs(2)).await;
    let error = loading
        .retry_after(&client, loading_answer())
        .expect_err("the loading budget is spent, not the deadline");
    assert_eq!(failure(&error).loading_kind(), Some(LoadingKind::Graph));
    assert!(
        client
            .loading_memo
            .contains("a", LoadingKind::Graph, Instant::now())
    );
}

#[test]
fn a_call_without_a_deadline_has_no_usable_time_limit() {
    let now = Instant::now();

    assert_eq!(usable_until(None, now), None);
    assert!(allows_wait(None, Duration::from_secs(3600)));
}

#[test]
fn the_usable_time_keeps_the_margin_in_reserve() {
    let now = Instant::now();

    assert_eq!(
        usable_until(Some(now + Duration::from_secs(10)), now),
        Some(Duration::from_millis(9500))
    );
    assert_eq!(
        usable_until(Some(now + DEADLINE_MARGIN), now),
        Some(Duration::ZERO)
    );
    assert_eq!(
        usable_until(Some(now), now + Duration::from_secs(1)),
        Some(Duration::ZERO),
        "a deadline in the past leaves nothing"
    );
}

#[test]
fn a_wait_must_leave_time_for_the_attempt_after_it() {
    let usable = Some(Duration::from_secs(2));

    assert!(allows_wait(usable, Duration::from_secs(1)));
    assert!(!allows_wait(usable, Duration::from_secs(2)));
    assert!(!allows_wait(Some(Duration::ZERO), Duration::ZERO));
}

#[test]
fn only_gateway_statuses_are_retried() {
    for code in [502_u16, 503, 504, 530] {
        let status = reqwest::StatusCode::from_u16(code).expect("a valid status");
        assert!(is_gateway_status(status), "{code}");
    }
    for code in [200_u16, 400, 404, 409, 500, 501] {
        let status = reqwest::StatusCode::from_u16(code).expect("a valid status");
        assert!(!is_gateway_status(status), "{code}");
    }
}

#[tokio::test]
async fn available_snapshot_returns_typed_loading_without_changing_the_original_client() {
    let stub = Stub::serve(vec![Reply::loading("5")]).await;
    let original = client(&stub);
    let snapshot = original.available_snapshot();
    assert!(original.wait_for_loading);
    assert!(!snapshot.wait_for_loading);
    let error = tokio::time::timeout(Duration::from_secs(2), snapshot.get::<Probe>("/v1/probe"))
        .await
        .expect("snapshot reads do not wait for loading retries")
        .unwrap_err();
    assert_eq!(failure(&error).loading_kind(), Some(LoadingKind::Graph));
    assert_eq!(stub.requests(), 1);
}

#[tokio::test]
async fn available_snapshot_keeps_a_partial_answer_and_its_call_record() {
    let stub = Stub::serve(vec![Reply::partial("graph-loading", "pending", PROBE)]).await;
    let partial = PartialAnswers::default();
    let snapshot = client(&stub)
        .with_partial_answers(partial.clone())
        .available_snapshot();

    let probe = snapshot
        .get::<Probe>("/v1/probe")
        .await
        .expect("the snapshot can use a partial success");
    assert_eq!(probe, Probe { ok: true });
    assert_eq!(stub.requests(), 1);
    let answers = partial.take();
    assert_eq!(answers.len(), 1);
    assert_eq!(
        answers[0].to_string(),
        "the graph answer is partial (graph-loading); the server still builds the \
         missing part, so a later call can return more"
    );
}

#[tokio::test]
async fn a_loading_answer_that_outlasts_the_deadline_returns_before_it() {
    let stub = Stub::serve(vec![Reply::loading("1")]).await;
    let client = within(client(&stub), 3.0);
    let started = Instant::now();

    let error = client
        .get::<Probe>("/v1/probe")
        .await
        .expect_err("the server never finishes loading");

    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the failure must arrive before the deadline: {:?}",
        started.elapsed()
    );
    assert_eq!(failure(&error).loading_kind(), Some(LoadingKind::Graph));
    assert_eq!(failure(&error).retry_after(), Some(Duration::from_secs(1)));
    assert!(
        stub.requests() >= 2,
        "the call must retry while time remains: {} requests",
        stub.requests()
    );
    let text = ToolError::from_client("trace", &error).to_string();
    assert!(
        text.contains("Try graph lookups again in about 15 s."),
        "the typed failure must give the loading window: {text}"
    );
}

#[tokio::test]
async fn a_loading_answer_is_retried_until_the_server_is_ready_without_a_deadline() {
    let stub = Stub::serve(vec![Reply::loading("1"), Reply::ok(PROBE)]).await;

    let probe = client(&stub)
        .get::<Probe>("/v1/probe")
        .await
        .expect("the second answer succeeds");

    assert_eq!(probe, Probe { ok: true });
    assert_eq!(stub.requests(), 2);
}

const GRAPH_A: &str = "/v1/codebases/a/graph/definitions";
const GRAPH_B: &str = "/v1/codebases/b/graph/definitions";
const FILE_A: &str = "/v1/codebases/a/files/content?path=x";

#[tokio::test]
async fn a_later_call_for_the_same_codebase_skips_the_loading_wait() {
    let stub = Stub::serve(vec![
        Reply::loading("5"),
        Reply::loading("5"),
        Reply::ok(PROBE),
    ])
    .await;
    let client = client(&stub).with_codebase("different-from-request".into());

    let first = within(client.clone(), 3.0)
        .get::<Probe>(GRAPH_A)
        .await
        .expect_err("the first call cannot wait for the advertised retry");
    assert_eq!(failure(&first).loading_kind(), Some(LoadingKind::Graph));
    assert_eq!(stub.requests(), 1);

    let second = tokio::time::timeout(
        Duration::from_secs(3),
        client.get::<Probe>("/v1/codebases/a/graph/references?symbol=x"),
    )
    .await
    .expect("the second call must not wait for a retry")
    .expect_err("the graph is still loading");
    assert_eq!(failure(&second).loading_kind(), Some(LoadingKind::Graph));
    assert_eq!(stub.requests(), 2);
}

#[tokio::test]
async fn a_success_clears_a_loading_entry_set_by_a_snapshot() {
    let stub = Stub::serve(vec![
        Reply::loading("5"),
        Reply::loading("5"),
        Reply::ok(PROBE),
        Reply::loading("1"),
        Reply::ok(PROBE),
    ])
    .await;
    let client = client(&stub);
    let error = client
        .available_snapshot()
        .get::<Probe>(GRAPH_A)
        .await
        .expect_err("the snapshot does not wait");
    assert_eq!(failure(&error).loading_kind(), Some(LoadingKind::Graph));
    assert_eq!(stub.requests(), 1);

    let second = tokio::time::timeout(Duration::from_secs(3), client.get::<Probe>(GRAPH_A))
        .await
        .expect("a later call uses the snapshot's loading entry")
        .expect_err("the graph is still loading");
    assert_eq!(failure(&second).loading_kind(), Some(LoadingKind::Graph));
    assert_eq!(stub.requests(), 2);

    client
        .get::<Probe>("/v1/codebases/a/graph/trace")
        .await
        .expect("a successful answer clears the memo");
    within(client, 4.0)
        .get::<Probe>(GRAPH_A)
        .await
        .expect("the next loading answer can wait and retry");
    assert_eq!(stub.requests(), 5);
}

#[tokio::test]
async fn a_loading_entry_does_not_change_retries_for_other_paths() {
    let stub = Stub::serve(vec![
        Reply::loading("5"),
        Reply::loading("1"),
        Reply::ok(PROBE),
        Reply::loading("1"),
        Reply::ok(PROBE),
    ])
    .await;
    let client = client(&stub).with_codebase("a".into());
    client
        .available_snapshot()
        .get::<Probe>(GRAPH_A)
        .await
        .expect_err("the snapshot does not wait");
    assert_eq!(stub.requests(), 1);

    for (path, requests) in [(GRAPH_B, 3), ("/v1/probe", 5)] {
        within(client.clone(), 4.0)
            .get::<Probe>(path)
            .await
            .expect("this path has no loading entry");
        assert_eq!(stub.requests(), requests);
    }
}

#[tokio::test]
async fn a_graph_success_leaves_the_file_loading_entry_in_place() {
    let stub = Stub::serve(vec![
        Reply::Answer {
            status: "409 Conflict",
            headers: Vec::new(),
            body: r#"{"success":false,"errors":[{"code":"FileLoading"}]}"#.into(),
        },
        Reply::loading("1"),
        Reply::ok(PROBE),
        Reply::Answer {
            status: "409 Conflict",
            headers: vec![("Retry-After", "5")],
            body: r#"{"success":false,"errors":[{"code":"FileLoading"}]}"#.into(),
        },
    ])
    .await;
    let client = client(&stub);
    let file = client
        .get::<Probe>(FILE_A)
        .await
        .expect_err("a loading answer without Retry-After is not retried");
    assert_eq!(failure(&file).loading_kind(), Some(LoadingKind::File));

    within(client.clone(), 4.0)
        .get::<Probe>(GRAPH_A)
        .await
        .expect("the graph can still wait and retry");
    assert_eq!(stub.requests(), 3);

    let file = tokio::time::timeout(Duration::from_secs(3), client.get::<Probe>(FILE_A))
        .await
        .expect("the file call does not wait")
        .expect_err("the file is still loading");
    assert_eq!(failure(&file).loading_kind(), Some(LoadingKind::File));
    assert_eq!(stub.requests(), 4);
}

#[tokio::test]
async fn a_silent_retry_keeps_the_loading_answer_when_the_deadline_expires() {
    let stub = Stub::serve(vec![
        Reply::loading("1"),
        Reply::Silent,
        Reply::loading("5"),
    ])
    .await;
    let client = client(&stub);

    let first = within(client.clone(), 3.0)
        .get::<Probe>(GRAPH_A)
        .await
        .expect_err("the retry runs out of time");
    assert_eq!(failure(&first).loading_kind(), Some(LoadingKind::Graph));
    assert_eq!(stub.requests(), 2);

    let later = tokio::time::timeout(Duration::from_secs(3), client.get::<Probe>(GRAPH_A))
        .await
        .expect("the later call does not wait")
        .expect_err("the graph is still loading");
    assert_eq!(failure(&later).loading_kind(), Some(LoadingKind::Graph));
    assert_eq!(stub.requests(), 3);
}

#[tokio::test]
async fn a_non_loading_conflict_with_retry_after_is_not_retried() {
    let stub = Stub::serve(vec![
        Reply::Answer {
            status: "409 Conflict",
            headers: vec![("Retry-After", "1")],
            body: r#"{"success":false,"errors":[{"code":"StaleRevision"}]}"#.into(),
        },
        Reply::ok(PROBE),
    ])
    .await;

    let error = client(&stub)
        .get::<Probe>(GRAPH_A)
        .await
        .expect_err("only loading conflicts can be retried");
    assert_eq!(failure(&error).loading_kind(), None);
    assert_eq!(stub.requests(), 1);
}

/// The log text that the client writes on this thread while a capture runs.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Log {
    /// Send the log events of this thread to this log until the guard drops.
    fn capture(&self) -> tracing::subscriber::DefaultGuard {
        let log = self.clone();
        tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_writer(move || log.clone())
                .with_ansi(false)
                .with_target(false)
                .without_time()
                .with_max_level(tracing::Level::WARN)
                .finish(),
        )
    }

    fn text(&self) -> String {
        let bytes = self
            .0
            .lock()
            .expect("no writer panics while it holds the log");
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .expect("no writer panics while it holds the log")
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_partial_graph_answer_is_kept_and_recorded_without_a_retry() {
    for (reason, repair, advice) in [
        (
            "providers-unavailable",
            "none",
            "a retry returns the same result",
        ),
        ("flow-truncated", "none", "a retry returns the same result"),
        (
            "providers-loading",
            "pending",
            "a later call can return more",
        ),
        (
            "source-incomplete",
            "pending",
            "a later call can return more",
        ),
        ("graph-loading", "pending", "a later call can return more"),
    ] {
        let log = Log::default();
        let _capture = log.capture();
        // A retry would get the second answer, so the probe shows whether the
        // client kept the first one.
        let stub = Stub::serve(vec![
            Reply::partial(reason, repair, PROBE),
            Reply::ok(r#"{"ok":false}"#),
        ])
        .await;
        let partial = PartialAnswers::default();

        let probe = client(&stub)
            .with_partial_answers(partial.clone())
            .get::<Probe>("/v1/probe")
            .await
            .expect("the partial answer is a success");

        assert_eq!(probe, Probe { ok: true }, "{reason}: the answer is kept");
        assert_eq!(stub.requests(), 1, "{reason}: the answer is not retried");
        let answers: Vec<String> = partial.answers().iter().map(ToString::to_string).collect();
        assert!(
            answers.len() == 1
                && answers[0].starts_with(&format!("the graph answer is partial ({reason})"))
                && answers[0].ends_with(advice),
            "{reason}/{repair}: the record names the reason and the advice: {answers:?}"
        );
        assert_eq!(
            log.text(),
            "",
            "{reason}: the caller shows a recorded answer, so the log does not"
        );
    }
}

#[tokio::test]
async fn a_partial_graph_answer_without_a_record_goes_to_the_log() {
    let log = Log::default();
    let _capture = log.capture();
    let stub = Stub::serve(vec![Reply::partial("flow-truncated", "none", PROBE)]).await;

    client(&stub)
        .get::<Probe>("/v1/probe")
        .await
        .expect("the partial answer is a success");

    let text = log.text();
    assert!(
        text.contains("WARN")
            && text.contains(
                "the graph answer is partial (flow-truncated); a retry returns the same result"
            ),
        "{text:?}"
    );
}

#[tokio::test]
async fn a_complete_graph_answer_records_and_writes_nothing() {
    let log = Log::default();
    let _capture = log.capture();
    let stub = Stub::serve(vec![Reply::ok(PROBE)]).await;
    let partial = PartialAnswers::default();

    let probe = client(&stub)
        .with_partial_answers(partial.clone())
        .get::<Probe>("/v1/probe")
        .await
        .expect("the answer is a success");

    assert_eq!(probe, Probe { ok: true });
    assert_eq!(partial.answers(), Vec::new());
    assert_eq!(log.text(), "", "a complete answer writes nothing");
}

#[tokio::test]
async fn a_gateway_failure_on_a_get_is_retried_once() {
    let stub = Stub::serve(vec![Reply::gateway("502 Bad Gateway"), Reply::ok(PROBE)]).await;

    let probe = client(&stub)
        .get::<Probe>("/v1/probe")
        .await
        .expect("the retry succeeds");

    assert_eq!(probe, Probe { ok: true });
    assert_eq!(stub.requests(), 2, "exactly one retry");
}

#[tokio::test]
async fn a_second_gateway_failure_is_reported_and_not_retried_again() {
    let stub = Stub::serve(vec![
        Reply::gateway("502 Bad Gateway"),
        Reply::gateway("504 Gateway Timeout"),
        Reply::ok(PROBE),
    ])
    .await;

    let error = client(&stub)
        .get::<Probe>("/v1/probe")
        .await
        .expect_err("two gateway failures end the call");

    assert_eq!(failure(&error).status().as_u16(), 504);
    assert_eq!(stub.requests(), 2);
}

#[tokio::test]
async fn every_gateway_status_gets_its_retry() {
    for status in [
        "503 Service Unavailable",
        "504 Gateway Timeout",
        "530 Origin Unreachable",
    ] {
        let stub = Stub::serve(vec![Reply::gateway(status), Reply::ok(PROBE)]).await;

        client(&stub)
            .get::<Probe>("/v1/probe")
            .await
            .unwrap_or_else(|error| panic!("{status} must be retried: {error:#}"));

        assert_eq!(stub.requests(), 2, "{status}");
    }
}

#[tokio::test]
async fn a_server_error_that_is_not_a_gateway_status_is_not_retried() {
    let stub = Stub::serve(vec![Reply::gateway("500 Internal Server Error")]).await;

    let error = client(&stub)
        .get::<Probe>("/v1/probe")
        .await
        .expect_err("a 500 is the server's own answer");

    assert_eq!(failure(&error).status().as_u16(), 500);
    assert_eq!(stub.requests(), 1);
}

#[tokio::test]
async fn a_gateway_failure_on_a_write_is_not_retried() {
    let stub = Stub::serve(vec![Reply::gateway("502 Bad Gateway"), Reply::ok(PROBE)]).await;
    let client = client(&stub);

    let post = client
        .post::<_, Probe>("/v1/write", &serde_json::json!({}))
        .await
        .expect_err("a write is not repeated");
    let put = client
        .put::<_, Probe>("/v1/write", &serde_json::json!({}))
        .await
        .expect("the second reply answers the second request");

    assert_eq!(failure(&post).status().as_u16(), 502);
    assert_eq!(put, Probe { ok: true });
    assert_eq!(
        stub.requests(),
        2,
        "one request for the failed POST and one for the PUT, with no retry between"
    );
}

#[tokio::test]
async fn a_failed_write_is_sent_exactly_once() {
    let stub = Stub::serve(vec![Reply::gateway("503 Service Unavailable")]).await;

    client(&stub)
        .put::<_, Probe>("/v1/upload", &serde_json::json!({}))
        .await
        .expect_err("a write is not repeated");

    assert_eq!(stub.request_lines(), ["PUT /v1/upload HTTP/1.1"]);
}

#[tokio::test]
async fn a_read_only_post_is_retried_like_a_get() {
    let stub = Stub::serve(vec![
        Reply::gateway("503 Service Unavailable"),
        Reply::ok(PROBE),
    ])
    .await;

    let probe = client(&stub)
        .post_read::<_, Probe>("/v1/search", &serde_json::json!({}))
        .await
        .expect("the retry succeeds");

    assert_eq!(probe, Probe { ok: true });
    assert_eq!(
        stub.request_lines(),
        ["POST /v1/search HTTP/1.1", "POST /v1/search HTTP/1.1"]
    );
}

#[tokio::test]
async fn a_gateway_retry_that_does_not_fit_the_deadline_is_not_taken() {
    let stub = Stub::serve(vec![Reply::gateway("502 Bad Gateway"), Reply::ok(PROBE)]).await;
    // After the margin, 0.7 s remain. The retry waits 1 s first.
    let deadline = DEADLINE_MARGIN + GATEWAY_RETRY_DELAY.mul_f64(0.7);
    let client = client(&stub).with_deadline(Some(Instant::now() + deadline));

    let error = client
        .get::<Probe>("/v1/probe")
        .await
        .expect_err("the retry would end after the deadline");

    assert_eq!(failure(&error).status().as_u16(), 502);
    assert_eq!(stub.requests(), 1);
}

/// A port that refuses connections now and can listen later. A socket that is
/// bound and does not listen refuses every connection, and the test keeps the
/// port, so no other test can take it between the two states.
fn refusing_port() -> (tokio::net::TcpSocket, std::net::SocketAddr) {
    let socket = tokio::net::TcpSocket::new_v4().expect("create a socket");
    socket
        .bind("127.0.0.1:0".parse().expect("a loopback address"))
        .expect("bind a loopback port");
    let address = socket.local_addr().expect("local address");
    (socket, address)
}

#[tokio::test]
async fn a_refused_connection_on_a_get_is_retried_once_after_a_pause() {
    let (socket, address) = refusing_port();
    // The server starts listening while the client waits to retry.
    let late = tokio::spawn(async move {
        tokio::time::sleep(GATEWAY_RETRY_DELAY / 2).await;
        let listener = socket.listen(16).expect("start listening");
        Stub::serve_on(listener, vec![Reply::ok(PROBE)])
    });
    let client = Client::for_test_server(&format!("http://{address}"));

    let probe = client
        .get::<Probe>("/v1/probe")
        .await
        .unwrap_or_else(|error| panic!("the retry must reach the server: {error:#}"));

    assert_eq!(probe, Probe { ok: true });
    assert_eq!(late.await.expect("the stub task").requests(), 1);
}

/// The connect-error branch of `send` and the gateway-status branch both ask
/// `take_gateway_retry`. A refused connect is not used here: how long the
/// operating system takes to refuse differs between Linux, macOS, and Windows.
#[test]
fn only_a_request_that_reads_gets_the_one_gateway_retry() {
    let client = Client::for_test_server("http://127.0.0.1:1");

    let mut write_used = false;
    assert_eq!(
        client.take_gateway_retry(Idempotency::NotIdempotent, None, &mut write_used),
        None
    );
    assert!(!write_used, "a refused write claims no retry");

    let mut read_used = false;
    assert_eq!(
        client.take_gateway_retry(Idempotency::Idempotent, None, &mut read_used),
        Some(GATEWAY_RETRY_DELAY)
    );
    assert!(read_used);
    assert_eq!(
        client.take_gateway_retry(Idempotency::Idempotent, None, &mut read_used),
        None,
        "a read gets one retry, not two"
    );
}

/// A busy server refused before it did anything and named a delay. A call with
/// a deadline asks again until the deadline; a call without one asks one time
/// and waits a bounded time.
#[test]
fn a_busy_server_is_asked_again_until_the_deadline() {
    let busy = Some(Duration::from_secs(5));
    let bounded = within(Client::for_test_server("http://127.0.0.1:1"), 25.0);
    let mut used = false;
    for attempt in 1..=2 {
        assert_eq!(
            bounded.take_gateway_retry(Idempotency::Idempotent, busy, &mut used),
            busy,
            "attempt {attempt}"
        );
    }
    let short = within(Client::for_test_server("http://127.0.0.1:1"), 5.0);
    assert_eq!(
        short.take_gateway_retry(Idempotency::Idempotent, busy, &mut false),
        None,
        "the wait does not fit"
    );

    let unbounded = Client::for_test_server("http://127.0.0.1:1");
    let mut used = false;
    let hour = Some(Duration::from_secs(3600));
    assert_eq!(
        unbounded.take_gateway_retry(Idempotency::Idempotent, hour, &mut used),
        Some(LOADING_RETRY_BUDGET)
    );
    assert_eq!(
        unbounded.take_gateway_retry(Idempotency::Idempotent, hour, &mut used),
        None
    );
}

#[tokio::test]
async fn an_expired_deadline_fails_without_sending() {
    let stub = Stub::serve(vec![Reply::ok(PROBE)]).await;
    let client = client(&stub).with_deadline(Some(Instant::now() + DEADLINE_MARGIN));

    let error = client
        .get::<Probe>("/v1/probe")
        .await
        .expect_err("no time is left");

    assert!(
        format!("{error:#}").contains("the call deadline passed before the server answered"),
        "{error:#}"
    );
    assert_eq!(stub.requests(), 0, "nothing may be sent");
}

#[tokio::test]
async fn a_server_that_never_answers_fails_before_the_deadline_and_names_it() {
    let stub = Stub::serve(vec![Reply::Silent]).await;
    let client = within(client(&stub), 1.5);
    let started = Instant::now();

    let error = client
        .get::<Probe>("/v1/probe")
        .await
        .expect_err("the server is silent");

    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "the failure must arrive before the deadline: {:?}",
        started.elapsed()
    );
    let text = format!("{error:#}");
    assert!(
        text.contains("the call deadline passed before the server answered"),
        "{text}"
    );
    assert!(
        text.contains(&format!("GET {}/v1/probe", stub.url)),
        "{text}"
    );
    assert_eq!(stub.requests(), 1, "a timed-out read is not retried");
}

/// A refusal keeps the delay that the server asked for, and it is not sent
/// again: only a stale tenant binding is repaired and retried.
#[tokio::test]
async fn a_forbidden_response_keeps_its_delay_without_a_retry() {
    let body =
        r#"{"code":"AccessDenied","message":"denied","details":"The request is not allowed."}"#;
    let stub = Stub::serve(vec![Reply::Answer {
        status: "403 Forbidden",
        headers: vec![("Retry-After", "7")],
        body: body.to_owned(),
    }])
    .await;

    let error = client(&stub)
        .get::<Probe>("/v1/probe")
        .await
        .expect_err("the server refused this request");

    assert_eq!(failure(&error).status(), reqwest::StatusCode::FORBIDDEN);
    assert_eq!(failure(&error).retry_after(), Some(Duration::from_secs(7)));
    assert_eq!(stub.requests(), 1);
}
