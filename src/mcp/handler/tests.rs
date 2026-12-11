//! End-to-end tests of the handler: the tool selection that `initialize`
//! makes, the refusal of a tool outside it, and the result renderer on a real
//! call.

use std::collections::BTreeSet;

use serde_json::json;

use crate::client::Client;
use crate::client::stub::{Reply, Stub};
use crate::config::McpToolConfig;
use crate::mcp::profile::{McpClient, McpToolFlags, ToolSelection};
use crate::mcp::registry;
use crate::mcp::test_host::{Host, server_for, text_of};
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
async fn tools_list_holds_the_default_profile_of_each_client_name() {
    for (client_name, call_path_listed) in [
        ("codex-mcp-client", false),
        ("some-unknown-host", false),
        ("claude-code", true),
        ("omp", true),
    ] {
        let server = server_for(client_default_context(), Client::for_test("c", None));
        let mut host = Host::connect_as(server, client_name).await;

        let names = listed_names(&mut host).await;

        let selection = ToolSelection::resolve(
            &McpToolConfig::default(),
            &McpToolFlags::default(),
            McpClient::from_client_name(client_name),
        );
        let expected: BTreeSet<String> = registry::TOOLS
            .iter()
            .filter(|spec| selection.enables(spec.name))
            .map(|spec| spec.name.to_string())
            .collect();
        assert_eq!(names, expected, "{client_name}");
        assert!(names.contains("search_codebase"), "{client_name}");
        assert!(names.contains("file_context"), "{client_name}");
        assert_eq!(
            names.contains("call_path"),
            call_path_listed,
            "{client_name}"
        );
    }
}

#[tokio::test]
async fn a_call_to_a_hidden_tool_is_a_tool_error_that_names_the_ways_to_enable_it() {
    let server = server_for(client_default_context(), Client::for_test("c", None));
    let mut host = Host::connect_as(server, "codex-mcp-client").await;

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
