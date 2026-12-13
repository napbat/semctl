//! Process-isolated regressions for a cached codebase that the server refuses.
//!
//! The reported defect: after another account signed in, semctl kept syncing
//! the checkout into the codebase id that the previous account had cached. The
//! server answered `404 CodebaseNotFound` to every attempt, and the daemon
//! retried forever. Each test owns its configuration directory, so the cache
//! that a sync drops or writes is the test's own.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

#[path = "support/mcp.rs"]
mod mcp;

/// The id that the previous account cached for the checkout.
const STALE: &str = "stale-codebase";
/// The id that registration creates for the signed-in account.
const FRESH: &str = "fresh-codebase";

/// What the server holds for the signed-in account.
#[derive(Clone, Copy)]
enum Lookup {
    /// A server without the owner filter lists the refused codebase again.
    Refused,
    /// The signed-in account has no copy of the checkout.
    Nothing,
}

/// A server that refuses syncs into [`STALE`] and records every request line.
struct Server {
    address: SocketAddr,
    stopped: Arc<AtomicBool>,
    lines: Arc<Mutex<Vec<String>>>,
    worker: Option<JoinHandle<()>>,
}

impl Server {
    fn start(lookup: Lookup) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let lines = Arc::new(Mutex::new(Vec::new()));
        let worker = std::thread::spawn({
            let stopped = stopped.clone();
            let lines = lines.clone();
            move || {
                for connection in listener.incoming() {
                    if stopped.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(mut stream) = connection else { continue };
                    stream
                        .set_read_timeout(Some(Duration::from_secs(10)))
                        .unwrap();
                    let Some(line) = read_request(&stream) else {
                        continue;
                    };
                    let (status, body) = answer(&line, lookup);
                    lines.lock().unwrap().push(line);
                    respond(&mut stream, status, &body);
                }
            }
        });
        Self {
            address,
            stopped,
            lines,
            worker: Some(worker),
        }
    }

    fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// How many requests began with `prefix`, such as `POST /v1/codebases`.
    fn count(&self, prefix: &str) -> usize {
        self.lines
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.starts_with(prefix))
            .count()
    }

    fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.address);
        if let Some(worker) = self.worker.take() {
            let result = worker.join();
            if !std::thread::panicking() {
                result.unwrap();
            }
        }
    }
}

fn codebase(id: &str) -> Value {
    json!({"id": id, "slug": "repo", "displayName": "repo", "remoteUrl": null})
}

fn page(items: Vec<Value>) -> Value {
    let mut page = json!({"success": true, "total": items.len(), "page": 0, "pageSize": 2});
    page["data"] = Value::Array(items);
    page
}

fn envelope(data: Value) -> Value {
    let mut envelope = json!({"success": true});
    envelope["data"] = data;
    envelope
}

fn failure(code: &str, details: &str) -> Value {
    json!({"success": false, "errors": [{"code": code, "message": "refused", "details": details}]})
}

/// The answer to one request line, such as `GET /v1/whoami HTTP/1.1`.
fn answer(line: &str, lookup: Lookup) -> (&'static str, Value) {
    let target = line.strip_suffix(" HTTP/1.1").unwrap_or(line);
    let (method, path) = target.split_once(' ').unwrap_or((target, ""));
    match (method, path) {
        ("GET", "/v1/whoami") => (
            "200 OK",
            envelope(json!({"capabilities": ["codebase-versions", "project-keys"]})),
        ),
        ("GET", path) if path.starts_with("/v1/codebases?sourceId=") => (
            "200 OK",
            match lookup {
                Lookup::Refused => page(vec![codebase(STALE)]),
                Lookup::Nothing => page(Vec::new()),
            },
        ),
        // The previous account's codebase stays readable to the new one.
        ("GET", path) if path == format!("/v1/codebases/{STALE}") => {
            ("200 OK", envelope(codebase(STALE)))
        }
        ("POST", path) if path == format!("/v1/codebases/{STALE}/sync") => {
            ("404 Not Found", failure("CodebaseNotFound", STALE))
        }
        ("POST", "/v1/codebases") => ("200 OK", envelope(codebase(FRESH))),
        ("POST", path) if path == format!("/v1/codebases/{FRESH}/sync") => (
            "200 OK",
            envelope(json!({"jobId": "job", "needContent": [], "toDelete": []})),
        ),
        ("PUT", path) if path.starts_with(&format!("/v1/codebases/{FRESH}/")) => {
            ("200 OK", envelope(json!({})))
        }
        _ => ("404 Not Found", failure("NotFound", "no such route")),
    }
}

/// Read one request and return its request line. The body is read and
/// dropped, so the client never sees a reset connection.
fn read_request(stream: &TcpStream) -> Option<String> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let request = line.trim_end().to_string();
    let mut length = 0;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).ok()?;
        if header == "\r\n" || header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    (!request.is_empty()).then_some(request)
}

fn respond(stream: &mut TcpStream, status: &str, body: &Value) {
    let body = serde_json::to_vec(body).unwrap();
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(&body);
}

/// A checkout that the previous account indexed, with its own configuration.
struct Checkout {
    _directory: tempfile::TempDir,
    root: PathBuf,
    config: PathBuf,
}

impl Checkout {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("repo");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/lib.rs"), "fn lib() {}\n").unwrap();
        let root = fs::canonicalize(root).unwrap();
        let config = directory.path().join("xdg");
        fs::create_dir_all(config.join("semctl")).unwrap();
        fs::write(config.join("semctl/installation-id"), "b".repeat(64)).unwrap();
        let checkout = Self {
            _directory: directory,
            root,
            config,
        };
        let mut cache = toml::Table::new();
        cache.insert(checkout.key(), toml::Value::String(STALE.to_string()));
        let mut settings = toml::Table::new();
        settings.insert("codebase_cache".to_string(), toml::Value::Table(cache));
        fs::write(
            checkout.config.join("semctl/config.toml"),
            toml::to_string(&settings).unwrap(),
        )
        .unwrap();
        checkout
    }

    /// The cache key of the checkout: its canonical path.
    fn key(&self) -> String {
        self.root.to_str().unwrap().to_string()
    }

    /// The codebase that the cache records for the checkout now.
    fn cached(&self) -> Option<String> {
        let text = fs::read_to_string(self.config.join("semctl/config.toml")).unwrap();
        let settings: toml::Table = toml::from_str(&text).unwrap();
        settings
            .get("codebase_cache")?
            .get(self.key())?
            .as_str()
            .map(str::to_string)
    }

    fn command(&self, server: &Server) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_semctl"));
        command
            .args(["--server", &server.url(), "--tenant", "test"])
            .current_dir(&self.root)
            .env("XDG_CONFIG_HOME", &self.config)
            .env("SEMCTX_TOKEN", "offline-fixture-token")
            .env("SEMCTX_MCP_UPDATE_CHECK", "0")
            .env("NO_PROXY", "*");
        for name in [
            "SEMCTX_CODEBASE",
            "SEMCTX_SERVER",
            "SEMCTX_TENANT",
            "SEMCTX_MCP_RESYNC_SECS",
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
        ] {
            command.env_remove(name);
        }
        command
    }

    fn index(&self, server: &Server) -> Output {
        self.command(server)
            .arg("index")
            .arg(&self.root)
            .arg("--no-wait")
            .output()
            .unwrap()
    }
}

#[test]
fn index_looks_up_a_refused_cached_codebase_once_and_reports_the_refusal() {
    let checkout = Checkout::new();
    let server = Server::start(Lookup::Refused);

    let output = checkout.index(&server);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains(&format!(
            "The server lists this checkout in codebase {STALE}"
        )),
        "{stderr}"
    );
    assert!(
        stderr.contains("next: Sign in with the account that indexed this checkout"),
        "{stderr}"
    );
    assert_eq!(
        server.count(&format!("POST /v1/codebases/{STALE}/sync ")),
        1,
        "{:?}",
        server.lines()
    );
    assert_eq!(server.count("GET /v1/codebases?sourceId="), 1);
    assert_eq!(server.count("POST /v1/codebases "), 0);
    assert_eq!(checkout.cached(), None, "the refused mapping is dropped");
}

#[test]
fn index_registers_a_working_copy_when_the_account_has_no_codebase_for_the_checkout() {
    let checkout = Checkout::new();
    let server = Server::start(Lookup::Nothing);

    let output = checkout.index(&server);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(output.status.success(), "{stderr}");
    assert_eq!(
        server.count(&format!("POST /v1/codebases/{STALE}/sync ")),
        1
    );
    assert_eq!(server.count("POST /v1/codebases "), 1);
    assert_eq!(
        server.count(&format!("POST /v1/codebases/{FRESH}/sync ")),
        1
    );
    assert_eq!(checkout.cached().as_deref(), Some(FRESH));
}

/// The background sync of `semctl mcp` never registers a checkout. It looks
/// the refused codebase up once, reports the next step, and stops.
#[tokio::test]
async fn the_background_sync_looks_up_once_and_stops_without_registering() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    let checkout = Checkout::new();
    let server = Server::start(Lookup::Nothing);
    let mut command = tokio::process::Command::from(checkout.command(&server));
    let mut child = command
        .arg("mcp")
        // The engine of this process must serve the session, not a daemon.
        .env("SEMCTX_MCP_DAEMON", "off")
        .env("SEMCTX_MCP_RESYNC_SECS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let mut send = async |message: Value| {
        let mut bytes = serde_json::to_vec(&message).unwrap();
        bytes.push(b'\n');
        stdin.write_all(&bytes).await.unwrap();
    };
    send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": rmcp::model::ProtocolVersion::default(),
            "capabilities": {},
            "clientInfo": {"name": "stale-codebase-test", "version": "1"}
        }
    }))
    .await;
    mcp::response(&mut stdout, Duration::from_secs(30), "initialize").await;
    send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;

    let deadline = Instant::now() + Duration::from_secs(60);
    while server.count("GET /v1/codebases?sourceId=") == 0 {
        assert!(
            Instant::now() < deadline,
            "the refused sync was never looked up: {:?}",
            server.lines()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Longer than the first retry delay and the periodic re-sync.
    tokio::time::sleep(Duration::from_secs(7)).await;

    send(json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "sync_status", "arguments": {}}
    }))
    .await;
    let (status, _) = mcp::response(&mut stdout, Duration::from_secs(30), "sync_status").await;

    assert!(status.contains("Local sync stopped"), "{status}");
    assert!(status.contains("semctl index"), "{status}");
    assert_eq!(
        server.count(&format!("POST /v1/codebases/{STALE}/sync ")),
        1,
        "{:?}",
        server.lines()
    );
    assert_eq!(server.count("GET /v1/codebases?sourceId="), 1);
    assert_eq!(server.count("POST /v1/codebases "), 0);
    assert_eq!(checkout.cached(), None);
}
