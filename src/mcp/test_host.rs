//! An MCP host over an in-memory pipe, for tests that drive the real
//! handler: `initialize`, `tools/list`, and `tools/call` with the session's
//! tool selection, call budget, and result renderer.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rmcp::ServiceExt;
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
};

use super::McpServer;
use crate::client::Client;
use crate::engine::Engine;
use crate::engine::coordinator::IdleReconciler;
use crate::session::SessionContext;

/// The text of the first content block of a `CallToolResult`.
pub(crate) fn text_of(result: &Value) -> &str {
    result["content"][0]["text"]
        .as_str()
        .expect("the result carries text")
}

/// A server with no codebase binding, for one session whose call deadline is
/// `tool_deadline`.
pub(crate) fn server_with(base: Client, tool_deadline: Duration) -> McpServer {
    let mut context = SessionContext::for_test();
    context.tool_deadline = tool_deadline;
    server_for(context, base)
}

/// A server with no codebase binding for one session of `context`.
pub(crate) fn server_for(context: SessionContext, base: Client) -> McpServer {
    McpServer::with_parts(
        context,
        base,
        PathBuf::from("launch"),
        true,
        Engine::for_test(Arc::new(IdleReconciler)),
    )
}

/// An MCP host over an in-memory pipe, speaking JSON-RPC lines to a server.
pub(crate) struct Host {
    write: WriteHalf<DuplexStream>,
    read: Lines<BufReader<ReadHalf<DuplexStream>>>,
    next_id: u64,
    /// The `initialize` result of the server.
    pub(crate) info: Value,
}

impl Host {
    /// Start `server` and complete the MCP handshake.
    pub(crate) async fn connect(server: McpServer) -> Self {
        Self::connect_as(server, "test-host").await
    }

    /// Start `server` and complete the MCP handshake as the client `name`.
    pub(crate) async fn connect_as(server: McpServer, name: &str) -> Self {
        let (host_end, server_end) = tokio::io::duplex(1 << 16);
        tokio::spawn(async move {
            let running = server.serve(server_end).await.expect("serve the session");
            let _ = running.waiting().await;
        });
        let (read, write) = tokio::io::split(host_end);
        let mut host = Self {
            write,
            read: BufReader::new(read).lines(),
            next_id: 0,
            info: Value::Null,
        };
        let id = host
            .start(
                "initialize",
                json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": {"name": name, "version": "0"},
                }),
            )
            .await;
        host.info = host.response(id).await;
        host.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
        host
    }

    async fn send(&mut self, message: &Value) {
        let mut line = message.to_string();
        line.push('\n');
        self.write
            .write_all(line.as_bytes())
            .await
            .expect("write to the server");
    }

    /// Send a request and return its id without waiting for the answer.
    pub(crate) async fn start(&mut self, method: &str, params: Value) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        id
    }

    /// Read until the answer to request `id` arrives. Return its `result`.
    pub(crate) async fn response(&mut self, id: u64) -> Value {
        loop {
            let line = self
                .read
                .next_line()
                .await
                .expect("read from the server")
                .expect("the server closed before it answered");
            let message: Value = serde_json::from_str(&line).expect("a JSON-RPC line");
            if message["id"] == id {
                assert!(message.get("error").is_none(), "{message}");
                return message["result"].clone();
            }
        }
    }

    pub(crate) async fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        let id = self
            .start("tools/call", json!({"name": name, "arguments": arguments}))
            .await;
        self.response(id).await
    }
}

/// The texts of all content blocks of a `CallToolResult`.
pub(crate) fn texts_of(result: &Value) -> Vec<&str> {
    result["content"]
        .as_array()
        .expect("the result carries content")
        .iter()
        .map(|block| block["text"].as_str().expect("a text block"))
        .collect()
}
