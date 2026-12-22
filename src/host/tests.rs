//! What each host gets, as its MCP session and its configuration show it.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};

use super::{HOSTS, integrations, presentation_of};
use crate::client::Client;
use crate::config::McpToolConfig;
use crate::engine::Engine;
use crate::engine::coordinator::IdleReconciler;
use crate::mcp::McpServer;
use crate::mcp::registry::TOOLS;
use crate::mcp::test_host::{Host, server_for};
use crate::session::{SessionContext, ToolConfigSource};

/// A session context without a tool configuration, so the host decides.
fn context() -> SessionContext {
    let mut context = SessionContext::for_test();
    context.tool_config = ToolConfigSource::Fixed(McpToolConfig::default());
    context
}

/// An MCP session of the client `name`, in a checkout that has an index.
async fn session(name: &str) -> Host {
    Host::connect_as(server_for(context(), Client::for_test("c", None)), name).await
}

async fn tools(session: &mut Host) -> Vec<Value> {
    let id = session.start("tools/list", json!({})).await;
    let listed = session.response(id).await;
    listed["tools"].as_array().expect("a tool array").clone()
}

fn names<'a>(tools: impl IntoIterator<Item = &'a Value>) -> BTreeSet<&'a str> {
    tools
        .into_iter()
        .map(|tool| tool["name"].as_str().expect("a tool name"))
        .collect()
}

#[test]
fn clients_are_identified_by_their_initialize_names() {
    for (name, id) in [
        ("claude-code", "claude"),
        ("codex-mcp-client", "codex"),
        ("omp-coding-agent", "omp"),
        ("cursor-vscode", "cursor"),
        ("Visual Studio Code", "vscode"),
        ("Visual Studio Code - Insiders", "vscode"),
        ("opencode", "opencode"),
        ("github-copilot-cli", "copilot"),
    ] {
        let host = HOSTS.iter().find(|host| host.id == id).expect(id);
        assert_eq!(presentation_of(name), host.presentation, "{name}");
    }
    assert_eq!(presentation_of("some-new-host").host, "unknown host");
}

#[test]
fn ids_and_labels_are_unique() {
    let ids: BTreeSet<&str> = HOSTS.iter().map(|host| host.id).collect();
    let labels: BTreeSet<&str> = HOSTS.iter().map(|host| host.presentation.host).collect();
    assert_eq!((ids.len(), labels.len()), (HOSTS.len(), HOSTS.len()));
}

#[tokio::test]
async fn a_host_that_defers_schemas_gets_instructions_and_preloaded_lookups() {
    let mut claude = session("claude-code").await;
    let instructions = claude.info["instructions"].as_str().expect("instructions");
    assert!(
        instructions.contains("`call_path` returns"),
        "{instructions}"
    );
    assert!(
        instructions.contains("through ToolSearch"),
        "{instructions}"
    );

    let listed = tools(&mut claude).await;
    let preloaded = names(
        listed
            .iter()
            .filter(|tool| tool["_meta"]["anthropic/alwaysLoad"] == true),
    );
    let expected: BTreeSet<&str> = TOOLS
        .iter()
        .filter(|spec| spec.preload)
        .map(|spec| spec.name)
        .collect();
    assert_eq!(preloaded, expected);
}

#[tokio::test]
async fn an_unindexed_checkout_costs_a_session_no_context() {
    let server = McpServer::with_parts(
        context(),
        Client::for_test_server("http://127.0.0.1:9"),
        PathBuf::from("semctl-test-unindexed-launch"),
        false,
        Engine::for_test(Arc::new(IdleReconciler)),
    );
    let mut claude = Host::connect_as(server, "claude-code").await;
    assert_eq!(claude.info.get("instructions"), None);
    let listed = tools(&mut claude).await;
    assert!(listed.iter().all(|tool| tool.get("_meta").is_none()));
}

/// Without the mark, a command after `cd` answers for the wrong checkout.
#[tokio::test]
async fn a_host_that_passes_its_shell_directory_gets_every_checkout_parameter_marked() {
    let mut omp = session("omp-coding-agent").await;
    let listed = tools(&mut omp).await;
    let marked = |parameter: &str| {
        names(
            listed
                .iter()
                .filter(|tool| tool["inputSchema"]["properties"][parameter]["x-omp-path"] == "cwd"),
        )
    };
    let scoped = names(
        listed
            .iter()
            .filter(|tool| tool["inputSchema"]["properties"].get("codebase").is_some()),
    );
    assert!(scoped.contains("who_calls"), "{scoped:?}");
    assert_eq!(marked("codebase"), scoped);
    assert_eq!(marked("path"), BTreeSet::from(["index_codebase"]));
}

/// A host can refuse a key that it does not know, so another host gets none.
#[tokio::test]
async fn a_host_gets_no_key_of_another_host() {
    for name in ["codex-mcp-client", "some-new-host"] {
        let mut host = session(name).await;
        assert_eq!(host.info.get("instructions"), None, "{name}");
        let listed = tools(&mut host).await;
        let text = serde_json::to_string(&listed).expect("the tools serialize");
        assert!(!text.contains("x-omp-path"), "{name}");
        assert!(!text.contains("alwaysLoad"), "{name}");
        assert!(!names(&listed).contains("call_path"), "{name}: core only");
    }
}

#[test]
fn each_host_prints_its_own_server_entry() {
    let snippet = |id: &str| {
        let hosts = integrations();
        let host = hosts.iter().find(|host| host.id() == id).expect(id);
        host.config_shape().snippet()
    };
    let entry = |id: &str, key: &str| -> Value {
        let parsed: Value = serde_json::from_str(&snippet(id)).expect("the snippet is JSON");
        parsed[key]["semctx"].clone()
    };
    let common = json!({"type": "stdio", "command": "semctl", "args": ["mcp"]});
    for id in ["claude", "omp", "cursor"] {
        assert_eq!(entry(id, "mcpServers"), common, "{id}");
    }
    assert_eq!(entry("vscode", "servers"), common);
    assert_eq!(
        entry("opencode", "mcp"),
        json!({"type": "local", "command": ["semctl", "mcp"], "enabled": true})
    );
    assert_eq!(
        entry("copilot", "mcpServers"),
        json!({"type": "local", "command": "semctl", "args": ["mcp"], "tools": ["*"]})
    );
    let codex: toml::Value = toml::from_str(&snippet("codex")).expect("the snippet is TOML");
    let server = &codex["mcp_servers"]["semctx"];
    assert_eq!(server["command"].as_str(), Some("semctl"));
    assert_eq!(server["args"][0].as_str(), Some("mcp"));
}
