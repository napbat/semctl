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
fn every_edit_tool_gets_an_unbounded_budget() {
    let now = Instant::now();

    for spec in registry::TOOLS {
        let expected = if spec.unbounded() {
            None
        } else {
            Some(now + DEADLINE)
        };
        assert_eq!(
            call_budget(spec.name, now, DEADLINE).deadline(),
            expected,
            "{}",
            spec.name
        );
    }
}

#[test]
fn every_other_registered_tool_gets_the_call_deadline() {
    let router = tools::router();
    let now = Instant::now();

    let mut bounded = 0;
    for tool in router.list_all() {
        let spec = registry::spec(&tool.name).expect("every routed tool is registered");
        if spec.unbounded() {
            continue;
        }
        let budget = call_budget(&tool.name, now, DEADLINE);
        assert_eq!(budget.deadline(), Some(now + DEADLINE), "{}", tool.name);
        bounded += 1;
    }
    assert!(bounded > 0, "the router must register read tools");
}

#[test]
fn the_indexing_tool_and_an_unknown_name_are_bounded_like_a_read_tool() {
    let now = Instant::now();

    for name in ["index_codebase", "no_such_tool"] {
        assert_eq!(
            call_budget(name, now, DEADLINE).deadline(),
            Some(now + DEADLINE),
            "{name}"
        );
    }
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
    let result = deadline_result("find_definition", DEADLINE);

    let value = serde_json::to_value(&result).expect("serialize the result");
    assert_eq!(value["isError"], true);
    assert_eq!(
        text_of(&value),
        "find_definition failed: no answer within the 25 s call deadline\n\
         next: use local Read/Grep for this request."
    );
}

#[tokio::test]
async fn a_later_graph_tool_in_one_session_sends_once_and_gives_text_search_guidance() {
    let stub = Stub::serve(vec![Reply::loading("1")]).await;
    let client = Client::for_test_server(&stub.url).with_codebase("codebase".into());
    let server = server_with(client, Duration::from_secs(3));
    let mut host = Host::connect(server).await;
    let started = Instant::now();

    let first = host
        .call_tool("find_definition", json!({"symbol": "a"}))
        .await;

    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the failure must arrive before the deadline: {:?}",
        started.elapsed()
    );
    assert_eq!(first["isError"], true);
    let first_attempts = stub.requests();
    assert!(first_attempts >= 2, "the first tool call waits and retries");

    let second = host
        .call_tool("find_definition", json!({"symbol": "b"}))
        .await;
    assert_eq!(stub.requests(), first_attempts + 1);
    assert_eq!(second["isError"], true);
    let text = text_of(&second);
    assert_eq!(
        text.lines().next(),
        Some(
            "find_definition: the server is still loading the code graph for this codebase \
             (GraphLoading)."
        )
    );
    assert!(
        text.ends_with(
            "next: use search_codebase or grep now; they do not need the graph. \
             Try graph tools again in about 15 s. sync_status reports index state."
        ),
        "{text}"
    );
}

#[tokio::test]
async fn validating_an_explicit_selector_does_not_clear_its_loading_entry() {
    let stub = Stub::serve(vec![
        Reply::loading("5"),
        Reply::ok(r#"{"id":"remote","slug":"remote"}"#),
        Reply::loading("5"),
    ])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("codebase".into());
    client
        .available_snapshot()
        .get::<Value>("/v1/codebases/remote/graph/definitions")
        .await
        .expect_err("the selected codebase is loading");
    let mut host = Host::connect(server_with(client, DEADLINE)).await;

    let result = tokio::time::timeout(
        Duration::from_secs(3),
        host.call_tool(
            "find_definition",
            json!({"symbol": "x", "codebase": "remote"}),
        ),
    )
    .await
    .expect("the graph request does not wait after successful selector validation");
    assert_eq!(result["isError"], true);
    assert!(text_of(&result).contains("(GraphLoading)."), "{result}");
    assert_eq!(
        stub.request_lines(),
        [
            "GET /v1/codebases/remote/graph/definitions HTTP/1.1",
            "GET /v1/codebases/remote HTTP/1.1",
            "GET /v1/codebases/remote/graph/definitions?symbol=x HTTP/1.1",
        ]
    );
}

#[tokio::test]
async fn current_context_does_not_wait_when_its_explicit_selector_is_loading() {
    let stub = Stub::serve(vec![Reply::loading("5")]).await;
    let client = Client::for_test_server(&stub.url).with_codebase("codebase".into());
    let mut host = Host::connect(server_with(client, DEADLINE)).await;

    let result = tokio::time::timeout(
        Duration::from_secs(3),
        host.call_tool("current_context", json!({"codebase": "remote"})),
    )
    .await
    .expect("selector validation does not wait for a restore");
    assert_eq!(result["isError"], true);
    assert!(text_of(&result).contains("(GraphLoading)."), "{result}");
    assert_eq!(stub.request_lines(), ["GET /v1/codebases/remote HTTP/1.1"]);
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
        host.call_tool("find_definition", json!({"symbol": "main"})),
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
        "find_definition failed: no answer within the 25 s call deadline\n\
         next: use local Read/Grep for this request."
    );
    drop(held);
}

#[tokio::test(start_paused = true)]
async fn an_edit_tool_is_never_cut_off_by_the_call_deadline() {
    let server = server_with(Client::for_test("codebase", None), DEADLINE);
    let held = server.shared.bound.lock().await;
    let mut host = Host::connect(server.clone()).await;
    let id = host
        .start(
            "tools/call",
            json!({"name": "undo_edit", "arguments": {"edit_id": "e"}}),
        )
        .await;

    // An hour is far past the call deadline. A bounded tool would have answered.
    let answered = tokio::time::timeout(Duration::from_secs(3600), host.response(id)).await;

    assert!(
        answered.is_err(),
        "an edit tool must wait for its own work, not for a deadline"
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
        .bound_unchecked("find_definition", &budget)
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
        .bound_unchecked("rename_symbol", &unbounded)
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
    let server = server_with(Client::for_test_server(&stub.url), DEADLINE);
    let mut host = Host::connect(server).await;

    let first = host.call_tool("list_domains", json!({})).await;
    let second = host.call_tool("list_domains", json!({})).await;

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

/// A search from a checkout whose copy still indexes answers from the
/// published copy. The tool result says so in one note, and the call is not
/// complete.
#[tokio::test]
async fn a_search_from_a_checkout_still_indexing_notes_the_published_copy() {
    let stub = Stub::serve(vec![Reply::ok_with(
        vec![
            ("X-Semctx-Copy", "copy-1"),
            ("X-Semctx-Copy-Fallback", "checkout-indexing"),
            ("X-Semctx-Checkout-Progress", "12/40 files"),
        ],
        "[]",
    )])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("codebase".into());
    let mut host = Host::connect(server_with(client, DEADLINE)).await;

    let result = host
        .call_tool("search_codebase", json!({"query": "wip"}))
        .await;
    let note = "the copy of this checkout is still indexing (12/40 files indexed on the server), \
                so the answer comes from the published copy copy-1";

    assert_ne!(result["isError"], true, "{result}");
    let texts = texts_of(&result);
    assert_eq!(
        texts.last().copied(),
        Some(format!("note: {note}").as_str())
    );
    assert_eq!(result["_meta"]["semctlWarnings"], json!([note]));
    assert_eq!(result["_meta"]["semctlFreshness"]["complete"], false);
}

#[tokio::test]
async fn graph_warnings_preserve_the_original_model_content_and_native_display() {
    let graph = r#"{"nodes":[{"domainId":"code","id":"a","score":1.0,"path":"src/lib.rs",
        "range":{"start":{"line":1,"column":1,"columnUtf16":1,"byte":0},
                 "end":{"line":1,"column":10,"columnUtf16":10,"byte":9}},
        "nameRange":{"start":{"line":1,"column":4,"columnUtf16":4,"byte":3},
                     "end":{"line":1,"column":5,"columnUtf16":5,"byte":4}},
        "kind":"function","symbol":"a","snippet":"fn a() {}"}],"edges":[]}"#;
    let stub = Stub::serve(vec![
        Reply::partial("providers-unavailable", "none", graph),
        Reply::ok(graph),
    ])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("codebase".into());
    let mut host = Host::connect(server_with(client, DEADLINE)).await;

    let partial = host.call_tool("call_graph", json!({"symbol": "a"})).await;
    let complete = host.call_tool("call_graph", json!({"symbol": "a"})).await;
    let warning =
        "the graph answer is partial (providers-unavailable); a retry returns the same result";

    assert_eq!(partial["isError"], false, "{partial}");
    assert_eq!(complete["isError"], false, "{complete}");
    assert_eq!(texts_of(&partial).len(), 2);
    assert_eq!(partial["content"][0], complete["content"][0]);
    assert_eq!(partial["content"][1]["text"], format!("note: {warning}"));
    assert_eq!(partial["_meta"]["semctlWarnings"], json!([warning]));
    assert!(complete["_meta"].get("semctlWarnings").is_none());
    let display = &complete["_meta"]["semctlDisplay"];
    assert_eq!(display["kind"], "graph", "{complete}");
    assert_eq!(&partial["_meta"]["semctlDisplay"], display);
    assert!(partial.get("structuredContent").is_none());
    assert_eq!(stub.requests(), 2, "a partial success is not retried");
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
        None,
    );
    let noted = envelope::finish(
        CallToolResult::success(vec![Content::text("refs")]),
        &record,
        &partial,
        None,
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
