//! End-to-end tests of the handler: the tool catalog and `code` execution over
//! MCP.

use std::collections::BTreeSet;

use serde_json::json;

use crate::client::Client;
use crate::client::stub::{Reply, Stub};
use crate::mcp::registry::TOOLS;
use crate::mcp::test_host::{Host, server_for, text_of};
use crate::session::SessionContext;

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
async fn tools_list_exposes_every_registered_tool_and_no_other() {
    let server = server_for(SessionContext::for_test(), Client::for_test("c", None));
    let mut host = Host::connect(server).await;

    let names = listed_names(&mut host).await;

    assert_eq!(
        names,
        TOOLS
            .iter()
            .map(|spec| spec.name.to_string())
            .collect::<BTreeSet<_>>()
    );
}

#[tokio::test]
async fn code_runs_a_js_program_over_mcp_and_returns_rendered_text() {
    let stub = Stub::routes(vec![(
        "GET /v1/codebases/c/graph/definitions",
        Reply::ok("[]"),
    )])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("c".into());
    let mut host = Host::connect(server_for(SessionContext::for_test(), client)).await;

    let result = host
        .call_tool("code", json!({"js": "find(\"missing_symbol\")"}))
        .await;

    assert_ne!(result["isError"], true, "{result}");
    let text = text_of(&result);
    assert!(text.contains("none"), "{text}");
    assert_eq!(result["_meta"]["semctlFreshness"]["complete"], true);
}
