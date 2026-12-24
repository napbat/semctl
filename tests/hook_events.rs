//! `semctl hook` end to end for the tool events: the path rescue, the
//! subagent steer, the per-event kill switch, and `semctl hook stats`.
//!
//! Each run uses its own configuration directory, so no daemon serves it and
//! the path rescue reads the file catalog of a loopback server.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::process::Command;

/// A checkout that the configuration maps to codebase `A`.
struct Fixture {
    _directory: tempfile::TempDir,
    config: PathBuf,
    root: PathBuf,
    trace: PathBuf,
}

impl Fixture {
    fn new(mcp_table: &str) -> Self {
        let directory = tempfile::tempdir().expect("a temp directory");
        let root = directory.path().join("checkout");
        std::fs::create_dir_all(root.join("src").join("config")).expect("create the checkout");
        std::fs::write(
            root.join("src").join("config").join("cfg.rs"),
            "fn cfg() {}\n",
        )
        .expect("write a source file");
        let root = std::fs::canonicalize(root).expect("canonical checkout");
        let config = directory.path().join("config");
        std::fs::create_dir_all(config.join("semctl")).expect("create the config");
        let key = root.to_string_lossy().replace('\\', "\\\\");
        std::fs::write(
            config.join("semctl").join("config.toml"),
            format!("{mcp_table}\n[codebase_cache]\n\"{key}\" = \"A\"\n"),
        )
        .expect("write the config");
        std::fs::write(
            config.join("semctl").join("installation-id"),
            "a".repeat(64),
        )
        .expect("write the installation id");
        let trace = directory.path().join("trace.jsonl");
        Self {
            _directory: directory,
            config,
            root,
            trace,
        }
    }

    /// Run one `semctl hook` with `input` and return its stdout.
    async fn hook(&self, server: &str, input: &Value, environment: &[(&str, &str)]) -> String {
        let mut command = Command::new(env!("CARGO_BIN_EXE_semctl"));
        command
            .args(["--server", server, "--tenant", "t", "hook"])
            .current_dir(&self.root)
            .env("XDG_CONFIG_HOME", &self.config)
            .env("TMPDIR", &self.config)
            .env("TMP", &self.config)
            .env("TEMP", &self.config)
            .env("SEMCTX_TOKEN", "offline-test-token")
            .env("SEMCTX_HOOK_TRACE", &self.trace)
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env_remove("SEMCTX_HOOK_DISABLE")
            .env_remove("SEMCTX_HOOK_DISABLE_EVENTS")
            // The host that runs this test can set the variables of its plugins.
            .env_remove("PLUGIN_ROOT")
            .env_remove("CLAUDE_PLUGIN_ROOT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for (key, value) in environment {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("start the hook");
        let mut stdin = child.stdin.take().expect("piped stdin");
        stdin
            .write_all(input.to_string().as_bytes())
            .await
            .expect("write the event");
        drop(stdin);
        let output = tokio::time::timeout(Duration::from_secs(15), child.wait_with_output())
            .await
            .expect("the hook ends")
            .expect("wait for the hook");
        assert!(output.status.success(), "the hook always exits 0");
        String::from_utf8(output.stdout).expect("UTF-8 stdout")
    }

    fn records(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.trace)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("a JSON record"))
            .collect()
    }

    fn event(&self, name: &str, fields: &Value) -> Value {
        let mut event = json!({
            "hook_event_name": name,
            "session_id": "events-session",
            "prompt_id": "prompt-1",
            "cwd": self.root,
        });
        for (key, value) in fields.as_object().expect("event fields") {
            event[key] = value.clone();
        }
        event
    }
}

/// A loopback server that answers every request with `body` and records the
/// request lines.
async fn catalog_server(body: String) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = format!("http://{}", listener.local_addr().expect("address"));
    let lines = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&lines);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut head = Vec::new();
            let mut buffer = [0_u8; 1024];
            while !head.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(count) => head.extend_from_slice(&buffer[..count]),
                }
            }
            let line = String::from_utf8_lossy(&head)
                .lines()
                .next()
                .unwrap_or_default()
                .to_string();
            seen.lock().expect("request log").push(line);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    (address, lines)
}

fn catalog(paths: &[&str]) -> String {
    let rows: Vec<Value> = paths
        .iter()
        .map(|path| json!({"path": path, "size": 12, "status": "Embedded", "contentHash": "h"}))
        .collect();
    json!({"success": true, "data": rows, "total": rows.len(), "page": 0, "pageSize": 1000})
        .to_string()
}

fn context(stdout: &str) -> String {
    let output: Value = serde_json::from_str(stdout.trim()).expect("one hook-output object");
    output["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("additional context")
        .to_string()
}

#[tokio::test]
async fn a_missing_read_path_names_the_one_indexed_file_with_that_name() {
    let fixture = Fixture::new("");
    let (server, requests) = catalog_server(catalog(&[
        "src/config/cfg.rs",
        "src/gone/cfg.rs",
        "src/lib.rs",
    ]))
    .await;
    let input = fixture.event(
        "PostToolUseFailure",
        &json!({
            "tool_name": "Read",
            "tool_input": {"file_path": "src/cfg.rs"},
            "error": "File does not exist.",
        }),
    );

    let stdout = fixture.hook(&server, &input, &[]).await;

    let text = context(&stdout);
    assert!(
        text.contains("The indexed file named `cfg.rs` is `src/config/cfg.rs`"),
        "a deleted indexed file is not suggested: {text}"
    );
    let lines = requests.lock().expect("request log").clone();
    assert!(
        lines
            .iter()
            .all(|line| line.starts_with("GET /v1/codebases/A/files?")),
        "{lines:?}"
    );
    let records = fixture.records();
    assert_eq!(records[0]["outcome"], "path_rescued", "{records:?}");
    assert_eq!(records[0]["context"], true);
    assert!(records[0]["suggested"].is_string());
    let trace = std::fs::read_to_string(&fixture.trace).expect("the trace");
    assert!(
        !trace.contains("cfg.rs"),
        "the trace holds no path: {trace}"
    );
}

#[tokio::test]
async fn a_subagent_steer_names_only_the_tools_of_the_session() {
    let fixture = Fixture::new("[mcp.tools]\ndeny = [\"who_calls\"]\n");
    // Codex sets the variables of both hosts. A new harness sets none, and states
    // how its sessions call the tools.
    let claude = ("CLAUDE_PLUGIN_ROOT", "/plugin");
    let codex = ("PLUGIN_ROOT", "/plugin");
    for (environment, tools, host, name) in [
        (
            &[claude][..],
            json!({}),
            "claude",
            "mcp__plugin_semctx_semctx__search_codebase",
        ),
        (
            &[claude, codex][..],
            json!({}),
            "codex",
            "mcp__semctx__search_codebase",
        ),
        (&[][..], json!({}), "", "search_codebase"),
        (
            &[][..],
            json!({"prefix": "my-semctx ", "shell": true}),
            "",
            "my-semctx search_codebase",
        ),
    ] {
        let input = fixture.event("SubagentStart", &json!({"tools": tools}));

        let stdout = fixture
            .hook("http://127.0.0.1:9", &input, environment)
            .await;

        let text = context(&stdout);
        assert!(text.contains(&format!("`{name}`")), "{name}: {text}");
        assert!(
            !text.contains("who_calls"),
            "a denied tool is never named: {text}"
        );
        let records = fixture.records();
        let record = records.last().expect("a record of the run");
        assert_eq!(record["outcome"], "steered", "{name}");
        assert_eq!(record["host"], host, "{name}");
    }
}

#[tokio::test]
async fn the_event_kill_switch_silences_only_the_named_event() {
    let fixture = Fixture::new("");
    let input = fixture.event("SubagentStart", &json!({}));

    let silenced = fixture
        .hook(
            "http://127.0.0.1:9",
            &input,
            &[("SEMCTX_HOOK_DISABLE_EVENTS", "PostToolUse,SubagentStart")],
        )
        .await;
    let other = fixture
        .hook(
            "http://127.0.0.1:9",
            &input,
            &[("SEMCTX_HOOK_DISABLE_EVENTS", "PostToolUse")],
        )
        .await;

    assert!(silenced.is_empty(), "{silenced}");
    assert_ne!(other, "");
    let outcomes: Vec<Value> = fixture
        .records()
        .iter()
        .map(|record| record["outcome"].clone())
        .collect();
    assert_eq!(outcomes, [json!("disabled"), json!("steered")]);
}

#[tokio::test]
async fn hook_stats_summarizes_fires_and_follow_through() {
    let directory = tempfile::tempdir().expect("a temp directory");
    let trace = directory.path().join("trace.jsonl");
    let records = [
        json!({"event": "PreToolUse", "host": "", "tool": "Grep", "session": "s",
               "outcome": "nudged", "context": true}),
        json!({"event": "PreToolUse", "host": "", "tool": "mcp__semctx__grep", "session": "s",
               "outcome": "semctx_use", "context": false}),
    ];
    let text: Vec<String> = records.iter().map(Value::to_string).collect();
    std::fs::write(&trace, text.join("\n")).expect("write the trace");

    let output = Command::new(env!("CARGO_BIN_EXE_semctl"))
        .args(["hook", "stats", "--json", "--trace"])
        .arg(&trace)
        .output()
        .await
        .expect("run hook stats");

    assert!(output.status.success(), "{output:?}");
    let summary: Value = serde_json::from_slice(&output.stdout).expect("JSON stats");
    assert_eq!(summary["events"]["PreToolUse"]["fired"], 1);
    assert_eq!(summary["events"]["PreToolUse"]["followed"], 1);
    assert_eq!(summary["sessions"], 1);
}
