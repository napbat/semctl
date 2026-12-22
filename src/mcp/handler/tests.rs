//! End-to-end tests of the handler: the tool selection that `initialize`
//! makes, the refusal of a tool outside it, and the result renderer on a real
//! call.

use std::collections::BTreeSet;

use serde_json::json;

use crate::client::Client;
use crate::client::stub::{Reply, Stub};
use crate::config::McpToolConfig;
use crate::mcp::test_host::{Host, server_for, text_of, texts_of};
use crate::session::{SessionContext, ToolConfigSource};

/// A session context that has no `[mcp]` table and no flags, so the client
/// name of `initialize` decides the tools.
fn client_default_context() -> SessionContext {
    let mut context = SessionContext::for_test();
    context.tool_config = ToolConfigSource::Fixed(McpToolConfig::default());
    context
}

async fn listed_names(host: &mut Host) -> BTreeSet<String> {
    let id = host.start("tools/list", json!({})).await;
    let listed = host.response(id).await;
    listed["tools"]
        .as_array()
        .expect("tools/list answers a tool array")
        .iter()
        .map(|tool| tool["name"].as_str().expect("a tool name").to_string())
        .collect()
}

#[tokio::test]
async fn a_flag_selects_the_tools_that_the_session_lists() {
    for (profile, call_path_listed) in [(None, false), (Some("standard"), true)] {
        let mut context = client_default_context();
        context.tool_flags.profile = profile.map(str::to_string);
        let server = server_for(context, Client::for_test("c", None));
        let mut host = Host::connect(server).await;

        let names = listed_names(&mut host).await;

        assert!(names.contains("search_codebase"), "{profile:?}");
        assert!(names.contains("file_context"), "{profile:?}");
        assert_eq!(names.contains("call_path"), call_path_listed, "{profile:?}");
    }
}

#[tokio::test]
async fn a_call_to_a_hidden_tool_is_a_tool_error_that_names_the_ways_to_enable_it() {
    let server = server_for(client_default_context(), Client::for_test("c", None));
    let mut host = Host::connect(server).await;

    let result = host
        .call_tool("call_path", json!({"from": "a", "to": "b"}))
        .await;

    assert_eq!(result["isError"], true, "{result}");
    let text = text_of(&result);
    assert!(text.contains("`call_path` is not enabled"), "{text}");
    assert!(text.contains("semctl mcp --tools call_path"), "{text}");
    assert!(text.contains("--profile full"), "{text}");
    assert!(text.contains("[mcp.tools]"), "{text}");
}

#[tokio::test]
async fn an_invalid_enumerated_value_is_dropped_and_reported_on_a_real_call() {
    let stub = Stub::routes(vec![("POST /v1/search", Reply::ok("[]"))]).await;
    let client = Client::for_test_server(&stub.url).with_codebase("c".into());
    let server = server_for(SessionContext::for_test(), client);
    let mut host = Host::connect(server).await;

    let result = host
        .call_tool(
            "search_codebase",
            json!({"query": "retry policy", "prefer": "bogus"}),
        )
        .await;

    assert_ne!(result["isError"], true, "{result}");
    let notes: Vec<&str> = result["content"]
        .as_array()
        .expect("content blocks")
        .iter()
        .filter_map(|block| block["text"].as_str())
        .filter(|text| text.starts_with("note: ignored_arguments"))
        .collect();
    assert_eq!(notes.len(), 1, "{result}");
    assert!(notes[0].contains(r#"prefer="bogus""#), "{}", notes[0]);
    let ignored = &result["_meta"]["semctlIgnoredArguments"];
    assert_eq!(ignored[0]["argument"], "prefer", "{result}");
    assert_eq!(ignored[0]["value"], "bogus", "{result}");
    assert!(
        ignored[0]["valid"]
            .as_array()
            .is_some_and(|valid| !valid.is_empty()),
        "{result}"
    );
    assert!(
        stub.request_lines()
            .iter()
            .any(|line| line.starts_with("POST /v1/search")),
        "the call still reaches the server: {:?}",
        stub.request_lines()
    );
}

#[tokio::test]
async fn the_first_definition_result_names_the_graph_tools_for_its_symbol() {
    let hit = r#"[{"domainId":"code","id":"d","score":0.0,"path":"src/run.rs",
        "chunk":{"lineStart":3,"lineEnd":9,"byteStart":0,"byteEnd":1},
        "kind":"function","snippet":"fn run() {}","symbol":"run"}]"#;
    let stub = Stub::routes(vec![(
        "GET /v1/codebases/c/graph/definitions",
        Reply::ok(hit),
    )])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("c".into());
    let mut context = client_default_context();
    context.tool_flags.profile = Some("standard".into());
    let mut host = Host::connect(server_for(context, client)).await;

    let first = host
        .call_tool("find_definition", json!({"symbol": "run"}))
        .await;
    assert_ne!(first["isError"], true, "{first}");
    let texts = texts_of(&first);
    assert!(texts[0].contains("`src/run.rs:3-9`"), "{texts:?}");
    assert!(
        texts.contains(
            &"next: for symbol `run`, `find_references` returns its uses, `who_calls` returns \
              its callers, and `trace` returns its callers and callees, in one call each."
        ),
        "{texts:?}"
    );

    let second = host
        .call_tool("find_definition", json!({"symbol": "run"}))
        .await;
    assert!(
        !texts_of(&second)
            .iter()
            .any(|text| text.starts_with("next:")),
        "a session names the follow-up tools once: {second}"
    );
}
