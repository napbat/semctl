use std::{process::Stdio, time::Duration};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout};

use super::{Checkout, Request, Server, mcp};

pub(super) struct Session {
    child: Child,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
    next_id: u32,
}

impl Session {
    async fn start(checkout: &Checkout, server: &Server) -> Self {
        // Query-only sessions must not opt into a background checkout reconcile.
        std::fs::write(checkout.config.join("semctl/config.toml"), "").unwrap();
        Self::open(checkout, server, &["--codebase", "A", "mcp"]).await
    }

    /// Start `semctl` with `arguments` in the checkout and complete the MCP
    /// handshake.
    pub(super) async fn open(checkout: &Checkout, server: &Server, arguments: &[&str]) -> Self {
        let mut child = checkout
            .command(server, &checkout.root, arguments)
            .env("SEMCTX_MCP_UPDATE_CHECK", "0")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut session = Self {
            child,
            stdin,
            stdout,
            next_id: 2,
        };
        session
            .send(json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {
                    "protocolVersion": rmcp::model::ProtocolVersion::default(),
                    "capabilities": {},
                    "clientInfo": {"name": "lookup-test", "version": "1"}
                }
            }))
            .await;
        let initialized = session.receive().await;
        assert_eq!(initialized["id"], 1, "{initialized}");
        session
            .send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
        session
    }

    async fn send(&mut self, message: Value) {
        let mut bytes = serde_json::to_vec(&message).unwrap();
        bytes.push(b'\n');
        self.stdin.write_all(&bytes).await.unwrap();
    }

    async fn receive(&mut self) -> Value {
        mcp::response(
            &mut self.stdout,
            Duration::from_secs(10),
            "MCP lookup timed out",
        )
        .await
        .1
    }

    pub(super) async fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": tool, "arguments": arguments}
        }))
        .await;
        let response = self.receive().await;
        assert_eq!(response["id"], id, "{response}");
        response["result"].clone()
    }

    pub(super) async fn finish(mut self) {
        drop(self.stdin);
        let status = tokio::time::timeout(Duration::from_secs(10), self.child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success());
    }
}

/// The definition or call hit on line 1 of `src/lib.rs`.
fn hit(symbol: &str) -> Value {
    json!({
        "domainId": "code", "id": symbol, "score": 0,
        "codebaseId": "A", "path": "src/lib.rs",
        "range": {"start": {"line": 1, "column": 1, "columnUtf16": 1, "byte": 0},
                  "end": {"line": 1, "column": 15, "columnUtf16": 15, "byte": 14}},
        "snippetLineStart": 1, "snippetLineEnd": 1,
        "snippetByteStart": 0, "snippetByteEnd": 14,
        "language": "rust", "symbol": symbol, "qualifiedSymbol": format!("crate::{symbol}"),
        "enclosingSymbol": "run", "kind": "function",
        "snippet": format!("fn {symbol}() {{}}")
    })
}

fn response(request: &Request, data: Value) -> Value {
    assert_eq!(request.method, "GET", "{request:?}");
    if request.path == "/v1/whoami" {
        json!({"success": true, "data": {"capabilities": []}})
    } else {
        let mut envelope = json!({"success": true});
        envelope["data"] = data;
        envelope
    }
}

fn lookup_requests(server: &Server) -> Vec<Request> {
    server
        .requests()
        .into_iter()
        .filter(|request| request.path != "/v1/whoami")
        .collect()
}

#[tokio::test]
async fn mcp_code_tool_queries_definitions_and_callers_over_rest() {
    let checkout = Checkout::new();
    let server = Server::start(|request| {
        if request.path.contains("/graph/definitions?") {
            response(request, json!([hit("target")]))
        } else if request.path.contains("/graph/who-calls?") {
            response(request, json!([hit("caller")]))
        } else if request.path.contains("/graph/outline?") {
            response(request, json!({"path": "src/lib.rs", "entries": []}))
        } else if request.path.contains("/graph/trace?") {
            response(
                request,
                json!({"definition": [], "callers": [], "callees": []}),
            )
        } else {
            response(request, json!([]))
        }
    });
    let mut session = Session::start(&checkout, &server).await;

    let result = session
        .call(
            "code",
            json!({"js": "find(\"target\"); find(\"target\").callers()"}),
        )
        .await;
    assert_eq!(result["isError"], false, "{result}");
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("target"), "{text}");
    assert!(
        lookup_requests(&server)
            .iter()
            .any(|request| request.path.contains("/graph/definitions?symbol=target")),
        "{:?}",
        lookup_requests(&server)
    );
    session.finish().await;
}

#[tokio::test]
async fn mcp_code_tool_reports_server_errors_as_tool_errors() {
    let checkout = Checkout::new();
    let server = Server::start(|request| {
        if request.path == "/v1/whoami" {
            response(request, Value::Null)
        } else {
            json!({"success": false, "errors": [{"code": "InvalidArgument", "message": "lookup rejected"}]})
        }
    });
    let mut session = Session::start(&checkout, &server).await;
    let result = session
        .call("code", json!({"js": "find(\"target\")"}))
        .await;
    assert_eq!(result["isError"], true, "{result}");
    assert!(result.get("_meta").is_none(), "{result}");
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("lookup rejected"), "{text}");
    session.finish().await;
}

fn graph_response(request: &Request) -> Value {
    let path = request.path.as_str();
    if path == "/v1/whoami" {
        return response(request, Value::Null);
    }
    let data = if path.contains("/graph/call-graph?") {
        json!({
            "nodes": [hit("a"), hit("b"), hit("c")],
            "edges": [
                {"from": "a", "to": "b"}, {"from": "a", "to": "c"},
                {"from": "b", "to": "c"}, {"from": "c", "to": "a"}
            ]
        })
    } else if path.ends_with("/projects") {
        json!({
            "projects": [{"kind": "cargo", "name": "core", "root": "core", "configFile": "core/Cargo.toml", "fileCount": 3}],
            "groups": [{"kind": "workspace", "name": "workspace", "root": ".", "children": ["core"]}]
        })
    } else {
        panic!("unexpected graph request: {request:?}");
    };
    response(request, data)
}

fn graph_pairs(graph: &Value) -> Vec<(String, String)> {
    let nodes = graph["nodes"].as_array().unwrap();
    let symbol = |id: &Value| {
        let node = nodes.iter().find(|node| &node["id"] == id).unwrap();
        node["hit"]["symbol"].as_str().unwrap().to_string()
    };
    graph["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|edge| (symbol(&edge["from"]), symbol(&edge["to"])))
        .collect()
}

#[tokio::test]
async fn graph_json_and_plain_cli_share_text_and_keep_project_membership() {
    let checkout = Checkout::new();
    let server = Server::start(graph_response);
    for operation in [vec!["call-graph", "a"], vec!["projects"]] {
        let mut plain_arguments = vec!["--codebase", "A", "graph"];
        plain_arguments.extend(operation.iter().copied());
        let plain = checkout
            .run(&server, &checkout.root, &plain_arguments)
            .await;
        assert!(plain.status.success(), "{:?}", plain.stderr);
        let mut json_arguments = vec!["--codebase", "A", "graph", "--json"];
        json_arguments.extend(operation.iter().copied());
        let output = checkout.run(&server, &checkout.root, &json_arguments).await;
        let native = super::successful_json(&output);
        assert_eq!(
            String::from_utf8(plain.stdout).unwrap().trim_end(),
            native["text"].as_str().unwrap().trim_end()
        );
        let graph = &native["display"];
        assert_eq!(graph["kind"], "graph", "{native}");
        if operation[0] == "projects" {
            let nodes = graph["nodes"].as_array().unwrap();
            let project = nodes.iter().find(|node| node["label"] == "core").unwrap();
            let group = nodes
                .iter()
                .find(|node| node["label"] == "workspace")
                .unwrap();
            assert!(
                graph["edges"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|edge| edge["from"] == group["id"] && edge["to"] == project["id"])
            );
        } else {
            assert_eq!(graph_pairs(graph).len(), 4);
        }
    }
    assert_eq!(server.requests().len(), 4);
}
