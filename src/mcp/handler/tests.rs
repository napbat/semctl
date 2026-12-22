//! End-to-end tests of the handler: the tool selection that `initialize`
//! makes, the refusal of a tool outside it, and the result renderer on a real
//! call.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::client::Client;
use crate::client::stub::{Reply, Stub};
use crate::config::McpToolConfig;
use crate::engine::Engine;
use crate::engine::coordinator::IdleReconciler;
use crate::mcp::McpServer;
use crate::mcp::profile::{McpClient, McpToolFlags, ToolSelection};
use crate::mcp::registry;
use crate::mcp::test_host::{Host, server_for, text_of, texts_of};
use crate::mcp::tools;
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

/// The listed tools whose `parameter` takes the directory of the host's shell.
async fn following_the_shell(host: &mut Host, parameter: &str) -> BTreeSet<String> {
    let id = host.start("tools/list", json!({})).await;
    let listed = host.response(id).await;
    listed["tools"]
        .as_array()
        .expect("tools/list answers a tool array")
        .iter()
        .filter(|tool| {
            tool["inputSchema"]["properties"][parameter][registry::SHELL_DIRECTORY] == "cwd"
        })
        .map(|tool| tool["name"].as_str().expect("a tool name").to_string())
        .collect()
}

#[tokio::test]
async fn omp_passes_its_shell_directory_to_every_codebase_scoped_tool() {
    let server = server_for(client_default_context(), Client::for_test("c", None));
    let mut omp = Host::connect_as(server, "omp-coding-agent").await;
    let scoped: BTreeSet<String> = tools::router()
        .list_all()
        .into_iter()
        .filter(|tool| {
            tool.input_schema
                .get("properties")
                .is_some_and(|properties| properties.get("codebase").is_some())
        })
        .map(|tool| tool.name.to_string())
        .collect();
    assert!(scoped.contains("who_calls"), "{scoped:?}");
    assert_eq!(following_the_shell(&mut omp, "codebase").await, scoped);
    assert_eq!(
        following_the_shell(&mut omp, "path").await,
        BTreeSet::from(["index_codebase".to_string()])
    );

    // Another host can reject a schema key that it does not know.
    let server = server_for(client_default_context(), Client::for_test("c", None));
    let mut codex = Host::connect_as(server, "codex-mcp-client").await;
    assert_eq!(
        following_the_shell(&mut codex, "codebase").await,
        BTreeSet::new()
    );
}

/// The `anthropic/alwaysLoad` value of each listed tool that carries one.
async fn always_loaded(host: &mut Host) -> BTreeSet<String> {
    let id = host.start("tools/list", json!({})).await;
    let listed = host.response(id).await;
    listed["tools"]
        .as_array()
        .expect("tools/list answers a tool array")
        .iter()
        .filter(|tool| tool["_meta"][registry::ALWAYS_LOAD] == Value::Bool(true))
        .map(|tool| tool["name"].as_str().expect("a tool name").to_string())
        .collect()
}

#[tokio::test]
async fn an_indexed_claude_code_session_gets_instructions_and_preloaded_lookups() {
    let server = server_for(client_default_context(), Client::for_test("c", None));
    let mut host = Host::connect_as(server, "claude-code").await;

    let instructions = host.info["instructions"]
        .as_str()
        .expect("an indexed Claude Code session gets instructions");
    assert!(
        instructions.contains("relative to the repository root"),
        "{instructions}"
    );
    assert!(
        instructions.contains("`call_path` returns"),
        "{instructions}"
    );
    let preloaded: BTreeSet<String> = registry::TOOLS
        .iter()
        .filter(|spec| spec.preload)
        .map(|spec| spec.name.to_string())
        .collect();
    assert_eq!(always_loaded(&mut host).await, preloaded);
}

#[tokio::test]
async fn other_hosts_and_an_unindexed_checkout_keep_every_schema_deferred() {
    let server = server_for(client_default_context(), Client::for_test("c", None));
    let mut codex = Host::connect_as(server, "codex-mcp-client").await;
    assert!(codex.info.get("instructions").is_none(), "{}", codex.info);
    assert!(always_loaded(&mut codex).await.is_empty());

    // No pinned codebase, and no cache entry for the launch directory.
    let unindexed = McpServer::with_parts(
        client_default_context(),
        Client::for_test_server("http://127.0.0.1:9"),
        PathBuf::from("semctl-test-unindexed-launch"),
        false,
        Engine::for_test(Arc::new(IdleReconciler)),
    );
    let mut claude = Host::connect_as(unindexed, "claude-code").await;
    assert!(claude.info.get("instructions").is_none(), "{}", claude.info);
    assert!(always_loaded(&mut claude).await.is_empty());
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
    let server = server_for(client_default_context(), client);
    let mut host = Host::connect_as(server, "claude-code").await;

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
