//! Process-isolated tests of a linked Git worktree of an indexed repository.
//!
//! The consent to index a repository covers its linked worktrees. The first use
//! of a worktree syncs it into the codebase of the main worktree, as a copy with
//! a source id of its own. Nothing else is indexed without a request.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

#[path = "support/mcp.rs"]
mod mcp;

/// The codebase that the configuration records for the main worktree.
const PROJECT: &str = "project-codebase";
/// A file that only the linked worktree has.
const ONLY_LINKED: &str = "src/only_linked.rs";
/// A file that only the separate clone has.
const ONLY_CLONE: &str = "src/only_clone.rs";
/// How long a background sync may take to arrive on a loaded machine.
const SYNC_DEADLINE: Duration = Duration::from_secs(60);

#[derive(Clone)]
struct Request {
    /// The method and the path, such as `GET /v1/whoami`.
    target: String,
    body: Value,
}

/// A server that holds [`PROJECT`] and records every request.
struct Server {
    address: SocketAddr,
    stopped: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<Request>>>,
    worker: Option<JoinHandle<()>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let worker = std::thread::spawn({
            let stopped = stopped.clone();
            let requests = requests.clone();
            move || {
                for connection in listener.incoming() {
                    if stopped.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(mut stream) = connection else { continue };
                    stream
                        .set_read_timeout(Some(Duration::from_secs(10)))
                        .unwrap();
                    let Some(request) = read_request(&stream) else {
                        continue;
                    };
                    let (status, body) = answer(&request.target);
                    requests.lock().unwrap().push(request);
                    respond(&mut stream, status, &body);
                }
            }
        });
        Self {
            address,
            stopped,
            requests,
            worker: Some(worker),
        }
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    /// The source ids of the manifests that list `path`, in order.
    fn manifests_with(&self, path: &str) -> Vec<String> {
        self.requests()
            .iter()
            .filter(|request| request.target == format!("POST /v1/codebases/{PROJECT}/sync"))
            .filter(|request| {
                request.body["files"]
                    .as_array()
                    .is_some_and(|files| files.iter().any(|file| file["path"] == path))
            })
            .map(|request| request.body["sourceId"].as_str().unwrap().to_string())
            .collect()
    }

    fn registrations(&self) -> usize {
        self.requests()
            .iter()
            .filter(|request| request.target == "POST /v1/codebases")
            .count()
    }

    async fn wait_for_manifest_with(&self, path: &str) {
        let deadline = Instant::now() + SYNC_DEADLINE;
        while self.manifests_with(path).is_empty() {
            assert!(Instant::now() < deadline, "no manifest lists {path}");
            tokio::time::sleep(Duration::from_millis(50)).await;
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

fn answer(target: &str) -> (&'static str, Value) {
    let codebase = json!({"id": PROJECT, "slug": "main", "displayName": "main", "remoteUrl": null});
    match target {
        "GET /v1/whoami" => (
            "200 OK",
            json!({"success": true, "data": {"capabilities": ["codebase-versions", "project-keys"]}}),
        ),
        target if target.starts_with("GET /v1/codebases?sourceId=") => (
            "200 OK",
            json!({"success": true, "data": [], "total": 0, "page": 0, "pageSize": 2}),
        ),
        target if target == format!("GET /v1/codebases/{PROJECT}") => {
            ("200 OK", json!({"success": true, "data": codebase}))
        }
        target if target == format!("POST /v1/codebases/{PROJECT}/sync") => (
            "200 OK",
            json!({"success": true, "data": {"jobId": "job", "needContent": [], "toDelete": []}}),
        ),
        _ => (
            "404 Not Found",
            json!({"success": false, "errors": [{"code": "NotFound", "message": "no such route"}]}),
        ),
    }
}

fn read_request(stream: &TcpStream) -> Option<Request> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let target = line.trim_end().strip_suffix(" HTTP/1.1")?.to_string();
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
    Some(Request {
        target,
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    })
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

/// The repository variables that a Git hook exports to this test process.
const GIT_VARIABLES: [&str; 4] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
];

fn git(dir: &Path, args: &[&str]) {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
        .args(args);
    for name in GIT_VARIABLES {
        command.env_remove(name);
    }
    assert!(command.status().unwrap().success(), "git {args:?}");
}

/// An indexed main worktree, a linked worktree, and a separate clone, with a
/// configuration of their own.
struct Repository {
    _directory: tempfile::TempDir,
    base: PathBuf,
}

impl Repository {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(directory.path()).unwrap();
        let main = base.join("main");
        fs::create_dir_all(main.join("src")).unwrap();
        fs::write(main.join("src/lib.rs"), "fn lib() {}\n").unwrap();
        git(&main, &["init", "--quiet"]);
        git(&main, &["add", "."]);
        git(&main, &["commit", "--quiet", "-m", "one"]);
        git(&main, &["worktree", "add", "--quiet", "../linked"]);
        git(&base, &["clone", "--quiet", "main", "clone"]);
        fs::write(base.join("linked").join(ONLY_LINKED), "fn linked() {}\n").unwrap();
        fs::write(base.join("clone").join(ONLY_CLONE), "fn clone() {}\n").unwrap();

        let config = base.join("xdg/semctl");
        fs::create_dir_all(&config).unwrap();
        fs::write(config.join("installation-id"), "b".repeat(64)).unwrap();
        let mut cache = toml::Table::new();
        cache.insert(
            main.to_str().unwrap().to_string(),
            toml::Value::String(PROJECT.to_string()),
        );
        let mut settings = toml::Table::new();
        settings.insert("codebase_cache".to_string(), toml::Value::Table(cache));
        fs::write(
            config.join("config.toml"),
            toml::to_string(&settings).unwrap(),
        )
        .unwrap();
        Self {
            _directory: directory,
            base,
        }
    }

    fn path(&self, checkout: &str) -> PathBuf {
        self.base.join(checkout)
    }

    /// `semctl` in the main worktree.
    fn semctl(&self, server: &Server) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_semctl"));
        command
            .args(["--server", &format!("http://{}", server.address)])
            .args(["--tenant", "test"])
            .current_dir(self.path("main"))
            .env("XDG_CONFIG_HOME", self.base.join("xdg"))
            .env("SEMCTX_TOKEN", "offline-fixture-token")
            .env("SEMCTX_MCP_UPDATE_CHECK", "0")
            .env("NO_PROXY", "*");
        for name in ["SEMCTX_CODEBASE", "SEMCTX_SERVER", "SEMCTX_TENANT"]
            .into_iter()
            .chain(GIT_VARIABLES)
        {
            command.env_remove(name);
        }
        command
    }
}

#[test]
fn index_syncs_a_linked_worktree_into_its_repository_as_a_copy_of_its_own() {
    let repository = Repository::new();
    let server = Server::start();
    for checkout in ["main", "linked"] {
        let output = repository
            .semctl(&server)
            .arg("index")
            .arg(repository.path(checkout))
            .arg("--no-wait")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{checkout}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let sources = server.manifests_with("src/lib.rs");
    assert_eq!(sources.len(), 2, "one manifest for each checkout");
    assert_ne!(sources[0], sources[1], "each checkout is its own copy");
    assert_eq!(server.manifests_with(ONLY_LINKED), [sources[1].clone()]);
    assert_eq!(server.registrations(), 0);
}

/// A session in the main worktree uploads the linked worktree when a tool call
/// first names it, not before. A separate clone still needs consent.
#[tokio::test]
async fn a_tool_call_indexes_a_linked_worktree_on_first_use_and_never_a_clone() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    let repository = Repository::new();
    let server = Server::start();
    let mut child = tokio::process::Command::from(repository.semctl(&server))
        .arg("mcp")
        // The engine of this process must serve the session, not a daemon.
        .env("SEMCTX_MCP_DAEMON", "off")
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
    send(
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": rmcp::model::ProtocolVersion::default(),
            "capabilities": {},
            "clientInfo": {"name": "linked-worktree-test", "version": "1"},
        }}),
    )
    .await;
    mcp::response(&mut stdout, SYNC_DEADLINE, "initialize").await;
    send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
    server.wait_for_manifest_with("src/lib.rs").await;
    assert_eq!(server.manifests_with(ONLY_LINKED), Vec::<String>::new());

    let call = |id: u32, checkout: &str| {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
            "name": "sync_status",
            "arguments": {"codebase": repository.path(checkout)},
        }})
    };
    send(call(2, "clone")).await;
    let (refusal, _) = mcp::response(&mut stdout, SYNC_DEADLINE, "status of the clone").await;
    assert!(refusal.contains("isn't indexed"), "{refusal}");

    send(call(3, "linked")).await;
    let (status, _) = mcp::response(&mut stdout, SYNC_DEADLINE, "status of the worktree").await;
    assert!(!status.contains("isn't indexed"), "{status}");
    server.wait_for_manifest_with(ONLY_LINKED).await;

    assert_eq!(server.manifests_with(ONLY_CLONE), Vec::<String>::new());
    assert_eq!(server.registrations(), 0);
}
