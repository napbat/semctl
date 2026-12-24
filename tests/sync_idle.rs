//! Process-isolated regression for the manifests that an idle checkout sends.
//!
//! The reported defect: a daemon sent the complete manifest of a checkout
//! about every 1.3 seconds for hours, with no local change. Each sync ran a
//! plain `git status`, which rewrote the Git index of a checkout with a file
//! that has a future modification time. Windows reported the change of `.git`,
//! the watcher counted it as a rule change, and the next sync started. Every
//! automatic sync also sent its manifest, changed or not.
//!
//! The test runs the background sync of `semctl mcp` against a server that
//! counts the manifests, keeps the checkout idle while other Git commands run
//! in it, and then edits one file. Before the fix it failed on every platform:
//! the periodic re-sync sent the manifest again, and on Windows each Git
//! command also started a sync.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};

#[path = "support/mcp.rs"]
mod mcp;

/// The codebase that the checkout is filed under.
const CODEBASE: &str = "idle-codebase";
/// The request line prefix of one manifest.
const MANIFEST: &str = "POST /v1/codebases/idle-codebase/sync ";
/// How long the checkout stays idle. With `SEMCTX_MCP_RESYNC_SECS=1` and an
/// active watcher, the periodic re-sync runs every 5 seconds, and its first run
/// comes less than 10 seconds after the start. The window therefore holds at
/// least one periodic run.
const IDLE: Duration = Duration::from_secs(11);
/// How often a Git command runs in the checkout while it is idle, as the Git
/// commands of other tools do. The interval is longer than the debounce window
/// of the watcher (750 ms), so the watcher reports each command on its own.
const GIT_EVERY: Duration = Duration::from_millis(1500);

/// A server that answers a sync of [`CODEBASE`] and records every request line.
struct Server {
    address: SocketAddr,
    stopped: Arc<AtomicBool>,
    lines: Arc<Mutex<Vec<String>>>,
    worker: Option<JoinHandle<()>>,
}

impl Server {
    fn start() -> Self {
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
                    let (status, body) = answer(&line);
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

    /// Wait until the server has received `count` manifests.
    async fn await_manifests(&self, count: usize, why: &str) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while self.count(MANIFEST) < count {
            assert!(Instant::now() < deadline, "{why}: {:?}", self.lines());
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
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

fn envelope(data: Value) -> Value {
    let mut envelope = json!({"success": true});
    envelope["data"] = data;
    envelope
}

fn codebase() -> Value {
    json!({"id": CODEBASE, "slug": "repo", "displayName": "repo", "remoteUrl": null})
}

/// The answer to one request line, such as `GET /v1/jobs/job HTTP/1.1`.
fn answer(line: &str) -> (&'static str, Value) {
    let target = line.strip_suffix(" HTTP/1.1").unwrap_or(line);
    let (method, path) = target.split_once(' ').unwrap_or((target, ""));
    match (method, path) {
        ("GET", path) if path.starts_with("/v1/codebases?sourceId=") => {
            let mut page = json!({"success": true, "total": 1, "page": 0, "pageSize": 2});
            page["data"] = json!([codebase()]);
            ("200 OK", page)
        }
        ("GET", path) if path == format!("/v1/codebases/{CODEBASE}") => {
            ("200 OK", envelope(codebase()))
        }
        ("POST", path) if path == format!("/v1/codebases/{CODEBASE}/sync") => (
            "200 OK",
            envelope(
                json!({"codebaseId": CODEBASE, "jobId": "job", "needContent": [], "toDelete": []}),
            ),
        ),
        ("PUT", path) if path.starts_with(&format!("/v1/codebases/{CODEBASE}/sync/")) => {
            ("200 OK", envelope(json!({})))
        }
        ("GET", "/v1/jobs/job") => (
            "200 OK",
            envelope(json!({
                "filesToEmbed": 0,
                "filesToDelete": 0,
                "filesEmbedded": 0,
                "filesDeleted": 0,
                "filesSkipped": 0,
                "filesFailed": 0,
                "startedAt": "2026-12-13T00:00:00Z",
                "completedAt": "2026-12-13T00:00:01Z"
            })),
        ),
        _ => (
            "404 Not Found",
            json!({"success": false, "errors": [{"code": "NotFound", "message": "no such route"}]}),
        ),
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

fn git(root: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

/// A Git checkout with one committed file whose modification time is one
/// hour ahead. Git then rewrites its index on each plain `git status`.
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
        let root = fs::canonicalize(root).unwrap();
        fs::write(root.join("src/lib.rs"), "fn lib() {}\n").unwrap();
        fs::write(root.join("src/future.rs"), "fn future() {}\n").unwrap();
        git(&root, &["init", "--quiet"]);
        git(&root, &["add", "."]);
        git(
            &root,
            &[
                "-c",
                "user.name=semctl",
                "-c",
                "user.email=semctl@example.invalid",
                "commit",
                "--quiet",
                "-m",
                "initial",
            ],
        );
        fs::File::options()
            .write(true)
            .open(root.join("src/future.rs"))
            .unwrap()
            .set_modified(SystemTime::now() + Duration::from_secs(3600))
            .unwrap();

        let config = directory.path().join("xdg");
        fs::create_dir_all(config.join("semctl")).unwrap();
        fs::write(config.join("semctl/installation-id"), "c".repeat(64)).unwrap();
        let mut cache = toml::Table::new();
        cache.insert(
            root.to_str().unwrap().to_string(),
            toml::Value::String(CODEBASE.to_string()),
        );
        let mut settings = toml::Table::new();
        settings.insert("codebase_cache".to_string(), toml::Value::Table(cache));
        fs::write(
            config.join("semctl/config.toml"),
            toml::to_string(&settings).unwrap(),
        )
        .unwrap();
        Self {
            _directory: directory,
            root,
            config,
        }
    }

    fn mcp(&self, server: &Server) -> tokio::process::Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_semctl"));
        command
            .args(["--server", &server.url(), "--tenant", "test", "mcp"])
            .current_dir(&self.root)
            .env("XDG_CONFIG_HOME", &self.config)
            .env("SEMCTX_TOKEN", "offline-fixture-token")
            .env("SEMCTX_MCP_UPDATE_CHECK", "0")
            // The engine of this process serves the session, not a daemon.
            .env("SEMCTX_MCP_DAEMON", "off")
            .env("SEMCTX_MCP_RESYNC_SECS", "1")
            .env("NO_PROXY", "*");
        for name in [
            "SEMCTX_CODEBASE",
            "SEMCTX_SERVER",
            "SEMCTX_TENANT",
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
        ] {
            command.env_remove(name);
        }
        tokio::process::Command::from(command)
    }
}

#[tokio::test]
async fn an_idle_checkout_sends_no_manifest_until_a_file_changes() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    let checkout = Checkout::new();
    let server = Server::start();
    let mut child = checkout
        .mcp(&server)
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
            "clientInfo": {"name": "sync-idle-test", "version": "1"}
        }
    }))
    .await;
    mcp::response(&mut stdout, Duration::from_secs(30), "initialize").await;
    send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;

    server
        .await_manifests(1, "the startup sync never sent its manifest")
        .await;
    let idle_until = Instant::now() + IDLE;
    while Instant::now() < idle_until {
        git(&checkout.root, &["status", "--porcelain"]);
        tokio::time::sleep(GIT_EVERY).await;
    }
    assert_eq!(
        server.count(MANIFEST),
        1,
        "an idle checkout sent its manifest again: {:?}",
        server.lines()
    );

    fs::write(checkout.root.join("src/lib.rs"), "fn lib() { changed() }\n").unwrap();
    server
        .await_manifests(2, "an edited file never sent a manifest")
        .await;
}
