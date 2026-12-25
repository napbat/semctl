//! Tests of the call budget: its choice per tool, its waits, and the way
//! `call_tool` applies it to a call that reaches the server through MCP.
//!
//! The end-to-end tests drive the real handler through an in-memory pipe, so
//! they cover the `Extension<CallBudget>` extractor and the timeout in
//! `call_tool` together. A test that needs a socket uses the real clock. The
//! others run on a paused clock and take no real time.

use std::time::Duration;

use rmcp::model::{CallToolResult, Content};
use serde_json::{Value, json};
use tokio::time::Instant;

use super::{CallBudget, call_budget, deadline_result};
use crate::client::Client;
use crate::client::stub::{Reply, Stub};
use crate::mcp::test_host::{Host, server_with, text_of, texts_of};
use crate::mcp::{envelope, registry, tools};

/// The clock rounds a timer up to the next millisecond.
const TIMER_SLACK: Duration = Duration::from_millis(50);

const DEADLINE: Duration = Duration::from_secs(25);

#[test]
fn every_registered_tool_gets_the_call_deadline() {
    let router = tools::router();
    let now = Instant::now();

    let mut bounded = 0;
    for tool in router.list_all() {
        let _ = registry::spec(&tool.name).expect("every routed tool is registered");
        let budget = call_budget(now, DEADLINE);
        assert_eq!(budget.deadline(), Some(now + DEADLINE), "{}", tool.name);
        bounded += 1;
    }
    assert_eq!(bounded, registry::TOOLS.len());
}

#[test]
fn every_call_budget_gets_the_call_deadline() {
    let now = Instant::now();
    assert_eq!(call_budget(now, DEADLINE).deadline(), Some(now + DEADLINE));
}

#[tokio::test(start_paused = true)]
async fn a_bounded_wait_ends_at_its_limit_or_before_the_deadline() {
    let budget = CallBudget::until(Instant::now() + DEADLINE);
    let start = Instant::now();
    assert_eq!(
        budget.wait_until(Duration::from_secs(5)),
        Some(start + Duration::from_secs(5))
    );
    assert_eq!(budget.remaining(), Some(DEADLINE));

    // Three seconds remain. The wait stops half a second before the deadline.
    tokio::time::advance(Duration::from_secs(22)).await;
    let now = Instant::now();
    assert_eq!(budget.remaining(), Some(Duration::from_secs(3)));
    assert_eq!(
        budget.wait_until(Duration::from_secs(5)),
        Some(now + Duration::from_millis(2500))
    );

    // Past the deadline there is nothing left to wait.
    tokio::time::advance(Duration::from_secs(60)).await;
    let now = Instant::now();
    assert_eq!(budget.remaining(), Some(Duration::ZERO));
    assert_eq!(budget.wait_until(Duration::from_secs(5)), Some(now));
}

#[tokio::test(start_paused = true)]
async fn an_unbounded_budget_has_no_deadline_and_no_wait_limit() {
    let budget = CallBudget::unbounded();

    assert_eq!(budget.deadline(), None);
    assert_eq!(budget.remaining(), None);
    assert_eq!(budget.wait_until(Duration::from_secs(5)), None);
}

#[tokio::test(start_paused = true)]
async fn the_backstop_drops_a_call_at_the_deadline() {
    let budget = CallBudget::until(Instant::now() + DEADLINE);
    let started = Instant::now();

    let outcome = budget.run(std::future::pending::<()>()).await;

    assert!(outcome.is_err());
    let elapsed = started.elapsed();
    assert!(
        elapsed >= DEADLINE && elapsed <= DEADLINE + TIMER_SLACK,
        "{elapsed:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_unbounded_call_is_never_dropped() {
    let slow = async {
        tokio::time::sleep(Duration::from_secs(3600)).await;
        7
    };

    let outcome = CallBudget::unbounded().run(slow).await;

    assert_eq!(outcome.ok(), Some(7));
}

#[test]
fn the_deadline_result_is_an_error_result_that_names_the_deadline() {
    let result = deadline_result("code", DEADLINE);

    let value = serde_json::to_value(&result).expect("serialize the result");
    assert_eq!(value["isError"], true);
    assert_eq!(
        text_of(&value),
        "code failed: no answer within the 25 s call deadline\n\
         next: use local Read/Grep for this request."
    );
}

/// A call that waits on state of its own, with no request in flight, has only
/// the backstop to end it.
#[tokio::test(start_paused = true)]
async fn a_call_that_no_request_bounds_ends_at_the_deadline_with_an_error_result() {
    let server = server_with(Client::for_test("codebase", None), DEADLINE);
    // A bind in progress holds this lock, and a later call queues behind it.
    let held = server.shared.bound.lock().await;
    let mut host = Host::connect(server.clone()).await;
    let started = Instant::now();

    // Without the backstop this call never ends, so the test bounds its own wait.
    let result = tokio::time::timeout(
        DEADLINE * 2,
        host.call_tool("code", json!({"js": "find(\"main\")"})),
    )
    .await
    .expect("the call must end at its deadline");

    let elapsed = started.elapsed();
    assert!(
        elapsed >= DEADLINE && elapsed <= DEADLINE + TIMER_SLACK,
        "{elapsed:?}"
    );
    assert_eq!(result["isError"], true);
    assert_eq!(
        text_of(&result),
        "code failed: no answer within the 25 s call deadline\n\
         next: use local Read/Grep for this request."
    );
    drop(held);
}

/// A coordinator keeps the client it is given for the life of the session. A
/// deadline on that client would fail every request after the first call ended,
/// and a record on it would give the partial answers of later work to a call
/// that has ended.
#[tokio::test(start_paused = true)]
async fn the_binding_a_server_keeps_never_carries_a_call_deadline_or_record() {
    let server = server_with(Client::for_test("codebase", None), DEADLINE);
    let budget = CallBudget::until(Instant::now() + DEADLINE);

    let client = server
        .bound_unchecked("code", &budget)
        .await
        .expect("the pinned binding resolves");

    assert_eq!(client.deadline(), budget.deadline());
    assert!(client.records_partial_answers());
    let kept = server
        .shared
        .bound
        .lock()
        .await
        .clone()
        .expect("the server keeps the binding");
    assert_eq!(kept.deadline(), None);
    assert!(!kept.records_partial_answers());
    let unbounded = CallBudget::unbounded();
    let later = server
        .bound_unchecked("code", &unbounded)
        .await
        .expect("the kept binding is reused");
    assert_eq!(
        later.deadline(),
        None,
        "no deadline carries over to a later call"
    );
}

/// The daemon serves a session through the same `serve` call as this test, so
/// the note reaches an agent of the shared daemon too.
#[tokio::test]
async fn a_tool_result_notes_the_partial_graph_answers_of_its_own_call_only() {
    let stub = Stub::serve(vec![
        Reply::partial("providers-unavailable", "none", "[]"),
        Reply::ok("[]"),
    ])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("codebase".into());
    let server = server_with(client, DEADLINE);
    let mut host = Host::connect(server).await;

    let first = host
        .call_tool("code", json!({"js": "find(\"missing_sym\")"}))
        .await;
    let second = host
        .call_tool("code", json!({"js": "find(\"missing_sym\")"}))
        .await;

    assert_ne!(first["isError"], true, "{first}");
    let texts = texts_of(&first);
    assert_eq!(texts.len(), 2, "{first}");
    assert_eq!(
        texts[1],
        "note: the graph answer is partial (providers-unavailable); a retry returns the same \
         result"
    );
    assert_eq!(
        texts_of(&second).len(),
        1,
        "a later call does not repeat the note: {second}"
    );
}

#[tokio::test]
async fn a_pending_partial_answer_notes_that_a_later_call_can_return_more() {
    let stub = Stub::serve(vec![Reply::partial("providers-loading", "pending", "[]")]).await;
    let budget = CallBudget::until(Instant::now() + DEADLINE);
    budget
        .for_call(Client::for_test_server(&stub.url))
        .get::<Value>("/v1/codebases/c/graph/references")
        .await
        .expect("the partial answer is a success");

    let record = budget.take_record();
    let partial = budget.take_partial_answers();
    let failed = envelope::finish(
        CallToolResult::error(vec![Content::text("failed")]),
        &record,
        &partial,
        None,
    );
    let noted = envelope::finish(
        CallToolResult::success(vec![Content::text("refs")]),
        &record,
        &partial,
        None,
    );

    let noted = serde_json::to_value(noted).expect("serialize the result");
    assert_eq!(
        texts_of(&noted),
        vec![
            "refs",
            "note: the graph answer is partial (providers-loading); the server still builds the \
             missing part, so a later call can return more"
        ]
    );
    assert_eq!(noted["_meta"]["semctlFreshness"]["complete"], false);
    let failed = serde_json::to_value(failed).expect("serialize the result");
    assert_eq!(
        texts_of(&failed),
        vec!["failed"],
        "an error result has no answer to qualify"
    );
    assert!(failed.get("_meta").is_none());
}
