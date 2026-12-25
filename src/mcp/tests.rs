//! Unit and drift guards for the MCP server.
//!
//! Per-tool docs (`docs/tools/*.md`) describe each tool. Session hooks deliver
//! the server manual (`docs/instructions/server.md`). The shared retrieval
//! skill lives at `plugins/semctx/skills/codebase-retrieval/SKILL.md`.
//! These tests check all three against the router to detect missing
//! documentation and references to tools that were renamed or removed.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use super::freshness::{Freshness, IndexState, ServerFreshness};
use super::readiness::wait_for_gates;
use super::test_host::{Host, text_of};
use super::tool_types::RefactorArgs;
use super::{
    CallBudget, InitialIndexGate, McpServer, client, initial_gate_for_path, ready_for_codebases,
    registry,
};
use crate::client::stub::{Reply, Stub};
use crate::engine::coordinator::{CheckoutCoordinator, IdleReconciler};
use crate::session::SessionContext;
use crate::{codebase::selector::is_path_like as selector_is_path_like, engine::Engine};
use serde_json::json;

/// An MCP server for one throwaway session.
///
/// These tests never read the session's working directory, so a path that does
/// not exist serves as the launch root. The engine counts reconciles instead of
/// performing them, and a root that does not exist also leaves every coordinator
/// without a platform watcher, so no test touches the filesystem watcher.
pub(super) fn server(base: client::Client, dir: impl Into<PathBuf>, pinned: bool) -> McpServer {
    session(
        base,
        dir,
        pinned,
        Engine::for_test(Arc::new(IdleReconciler)),
    )
}

/// One session on a shared engine, for tests about what one session sees.
fn session(
    base: client::Client,
    dir: impl Into<PathBuf>,
    pinned: bool,
    engine: Arc<Engine>,
) -> McpServer {
    McpServer::with_parts(SessionContext::for_test(), base, dir.into(), pinned, engine)
}

/// Claim `root` for a first index on this session's behalf, as
/// `index_codebase` does, and return the gate retrieval waits on.
pub(super) async fn first_index(
    server: &McpServer,
    codebase: &str,
    root: &Path,
) -> Arc<InitialIndexGate> {
    let client = client::Client::for_test(codebase, Some(root.to_path_buf()));
    server
        .watch_first_once(client, root.to_path_buf())
        .await
        .expect("claim the first index")
}

/// Attach this session to `root`, as a resolved tool call does, and return the
/// coordinator the engine gave it.
async fn attach(
    server: &McpServer,
    client: &client::Client,
    root: &Path,
) -> Arc<CheckoutCoordinator> {
    let key = server
        .attach(client.clone(), root.to_path_buf())
        .await
        .expect("attach the checkout");
    server
        .shared
        .leases
        .read()
        .await
        .get(&key)
        .expect("the session keeps the lease it took")
        .coordinator()
        .clone()
}

#[tokio::test]
async fn first_index_gate_blocks_until_embedding_is_ready() {
    let gate = InitialIndexGate::pending();
    assert!(
        tokio::time::timeout(Duration::from_millis(5), gate.wait())
            .await
            .is_err(),
        "a pending first index must block retrieval"
    );

    gate.finish(Ok(())).await;
    assert_eq!(gate.wait().await, Ok(()));
}

/// A gate is reported once. A later report describes another run of the same
/// first index, and accepting it would turn a succeeded index into a failed
/// one for every session that already read the result.
#[tokio::test]
async fn one_run_claims_the_gate_poll_and_the_first_result_stands() {
    let gate = InitialIndexGate::pending();
    assert!(gate.claim_poll().await, "the first run polls this gate");
    assert!(
        !gate.claim_poll().await,
        "a second run must not start a second poll"
    );

    gate.finish(Ok(())).await;
    gate.finish(Err("a later run failed".into())).await;
    assert_eq!(gate.wait().await, Ok(()));
}

#[tokio::test]
async fn first_index_completion_releases_active_waiters() {
    let gate = InitialIndexGate::pending();
    let (first, second, ()) = tokio::time::timeout(Duration::from_secs(1), async {
        tokio::join!(biased; gate.wait(), gate.wait(), gate.finish(Ok(())))
    })
    .await
    .expect("completion must acquire the mutex while retrieval waits");
    assert_eq!(first, Ok(()));
    assert_eq!(second, Ok(()));
}

#[tokio::test]
async fn first_index_failure_releases_an_active_waiter() {
    let gate = InitialIndexGate::pending();
    let (result, ()) = tokio::time::timeout(Duration::from_secs(1), async {
        tokio::join!(biased; gate.wait(), gate.finish(Err("embedding failed".into())))
    })
    .await
    .expect("failure must acquire the mutex while retrieval waits");
    assert_eq!(result, Err("embedding failed".into()));
}

/// A query reserves the membership it checked, so a checkout attached during
/// the query cannot join its scope. Attaching must stay possible while
/// embedding runs, or a first index would block every other tool call.
#[tokio::test]
async fn scoped_readiness_allows_registration_and_holds_new_indexes_out() {
    let server = server(client::Client::for_test("codebase", None), "launch", false);
    let gate = first_index(&server, "codebase", Path::new("checkout")).await;
    let leases = &server.shared.leases;
    let searching = async {
        let guard = ready_for_codebases(leases, &["A".into()], &CallBudget::unbounded())
            .await
            .expect("the gate completes");
        assert!(
            leases.try_write().is_err(),
            "attaching a checkout must wait for the query"
        );
        drop(guard);
    };
    let registering = async {
        assert!(
            leases.try_write().is_ok(),
            "attaching must remain available while embedding runs"
        );
        gate.register_codebase("A".into()).await;
        gate.finish(Ok(())).await;
    };
    tokio::time::timeout(Duration::from_secs(1), async {
        tokio::join!(biased; searching, registering);
    })
    .await
    .expect("registration and completion must not require the lease write lock");
    assert!(leases.try_write().is_ok());
}

/// A first index belongs to the checkout's coordinator, which every session on
/// that checkout shares. A second session's startup bind must not wait for it:
/// in the daemon that would hold this session's `initialize` behind another
/// session's embedding, and behind a gate that failed it would hold it for the
/// life of the session.
#[tokio::test]
async fn a_second_sessions_startup_bind_does_not_wait_for_another_first_index() {
    let engine = Engine::for_test(Arc::new(IdleReconciler));
    let root = PathBuf::from("shared-checkout");
    let first = session(
        client::Client::for_test("codebase", Some(root.clone())),
        "first-launch",
        true,
        engine.clone(),
    );
    // Never finished: this is the first session's embedding, still running.
    let _pending = first_index(&first, "codebase", &root).await;

    let base = client::Client::for_test("codebase", Some(root.clone()));
    let second = session(base.clone(), root.clone(), true, engine);
    attach(&second, &base, &root).await;

    tokio::time::timeout(Duration::from_secs(1), second.bind_at_startup())
        .await
        .expect("the startup bind must not wait for another session's first index");

    assert!(
        tokio::time::timeout(
            Duration::from_millis(50),
            second.client_for("code", None, &CallBudget::unbounded()),
        )
        .await
        .is_err(),
        "a retrieval call still waits for the first index"
    );
}

/// A failed first index stays failed until something asks for that index
/// again, so the error a retrieval call reports must name the recovery.
#[tokio::test]
async fn a_failed_first_index_reports_how_to_retry() {
    let root = PathBuf::from("failed-checkout");
    let server = server(
        client::Client::for_test("codebase", Some(root.clone())),
        "launch",
        false,
    );
    let gate = first_index(&server, "codebase", &root).await;
    gate.finish(Err("embedding job 7 failed".into())).await;

    let message = server
        .await_initial_path("code", &root, &CallBudget::unbounded())
        .await
        .unwrap_err()
        .to_string();

    assert!(
        message.starts_with("code failed: initial index failed — embedding job 7 failed\n"),
        "{message}"
    );
    assert!(
        message.ends_with("next: call index_codebase for this path to retry the first index."),
        "{message}"
    );
}

/// A bare relative selector names a directory under the session's working
/// directory, never under the process working directory: one daemon serves
/// sessions invoked from many trees, and its own directory is not any
/// session's.
#[test]
fn a_relative_selector_is_a_path_under_the_session_directory() {
    let session_dir = tempfile::tempdir().expect("temporary session directory");
    std::fs::create_dir(session_dir.path().join("sub")).expect("create the checkout");
    let elsewhere = tempfile::tempdir().expect("another session directory");

    assert!(selector_is_path_like(session_dir.path(), "sub"));
    assert!(
        !selector_is_path_like(elsewhere.path(), "sub"),
        "another session's directory holds no such checkout"
    );
    assert!(!selector_is_path_like(session_dir.path(), "codebase-id"));
    for raw in [".", "..", "a/b", "/absolute"] {
        assert!(selector_is_path_like(elsewhere.path(), raw), "{raw}");
    }
}

/// A named scope must not wait for a checkout it cannot include, before or
/// after that checkout's first index fails.
#[tokio::test]
async fn explicit_ids_ignore_unrelated_pending_and_failed_indexes_after_registration() {
    let gate = Arc::new(InitialIndexGate::pending());
    let gates = vec![gate.clone()];
    let waiting = async { wait_for_gates(&gates, &["B".into()], None).await };
    let registering = async { gate.register_codebase("A".into()).await };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(1), async {
        tokio::join!(biased; waiting, registering)
    })
    .await
    .expect("the unrelated index need not finish");
    assert_eq!(result, Ok(()));

    gate.finish(Err("embedding failed".into())).await;
    assert_eq!(wait_for_gates(&gates, &["B".into()], None).await, Ok(()));
    assert!(wait_for_gates(&gates, &["A".into()], None).await.is_err());
    assert!(
        wait_for_gates(&gates, &[], None).await.is_err(),
        "a server-defined scope can include it, so its failure counts"
    );
}

/// A checkout attached while the query waits must be waited for too: its
/// codebase would otherwise be searched before its first index finished.
#[tokio::test]
async fn scoped_readiness_rechecks_indexes_registered_while_it_waits() {
    let server = server(client::Client::for_test("A", None), "launch", false);
    let first = first_index(&server, "A", Path::new("first")).await;
    first.register_codebase("A".into()).await;

    let unbounded = CallBudget::unbounded();
    let search = ready_for_codebases(&server.shared.leases, &[], &unbounded);
    tokio::pin!(search);
    assert!(
        tokio::time::timeout(Duration::from_millis(5), &mut search)
            .await
            .is_err()
    );

    let second = first_index(&server, "B", Path::new("second")).await;
    second.register_codebase("B".into()).await;
    first.finish(Ok(())).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(5), &mut search)
            .await
            .is_err(),
        "the checkout attached while waiting must also be ready"
    );

    second.finish(Ok(())).await;
    let guard = tokio::time::timeout(Duration::from_secs(1), &mut search)
        .await
        .expect("both gates completed")
        .expect("both first indexes succeeded");
    assert_eq!(guard.len(), 2);
    assert!(server.shared.leases.try_write().is_err());
}

/// Waiting for one checkout must not hold the lease map: registration needs it.
#[tokio::test]
async fn repeated_index_waiting_allows_registration_to_finish() {
    let server = server(client::Client::for_test("codebase", None), "launch", false);
    let path = Path::new("checkout");
    let gate = first_index(&server, "codebase", path).await;
    let waiting = async {
        if let Some(gate) = initial_gate_for_path(&server.shared.leases, path).await {
            gate.wait().await.expect("the first index succeeds");
        }
    };
    let registering = async {
        gate.register_codebase("codebase".into()).await;
        gate.finish(Ok(())).await;
    };
    tokio::time::timeout(Duration::from_secs(1), async {
        tokio::join!(biased; waiting, registering);
    })
    .await
    .expect("an active index request must release the lease map");
}

/// A session waits for the checkouts it brought in, and for no others. One
/// host's first index must never block another host's search.
#[tokio::test]
async fn an_empty_selector_waits_only_on_this_sessions_gates() {
    let engine = Engine::for_test(Arc::new(IdleReconciler));
    let mine = session(
        client::Client::for_test("mine", None),
        "my-launch",
        false,
        engine.clone(),
    );
    let theirs = session(
        client::Client::for_test("theirs", None),
        "their-launch",
        false,
        engine,
    );
    // The other session's first index never finishes.
    let _their_gate = first_index(&theirs, "theirs", Path::new("their-checkout")).await;
    let my_gate = first_index(&mine, "mine", Path::new("my-checkout")).await;
    my_gate.finish(Ok(())).await;

    let guard = tokio::time::timeout(
        Duration::from_secs(1),
        ready_for_codebases(&mine.shared.leases, &[], &CallBudget::unbounded()),
    )
    .await
    .expect("a gate this session does not hold must not block it")
    .expect("this session's own first index succeeded");

    assert_eq!(guard.len(), 1);
}

/// A first index owns its checkout before the codebase is registered. A plain
/// path-scoped call on the same checkout must join that coordinator, not start
/// a second one, and must not disturb the gate retrieval is waiting on.
#[tokio::test]
async fn a_plain_watch_joins_the_first_index_coordinator() {
    let root = PathBuf::from("first-checkout");
    let base = client::Client::for_test("codebase", Some(root.clone()));
    let server = server(base.clone(), "launch", false);
    let gate = server
        .watch_first_once(base.clone(), root.clone())
        .await
        .expect("claim the first index");

    server.watch_once(base.clone(), root.clone()).await;

    let leases = server.shared.leases.read().await;
    assert_eq!(leases.len(), 1, "one checkout is one coordinator");
    let coordinator = leases
        .values()
        .next()
        .expect("the session holds the lease")
        .coordinator();
    assert!(
        Arc::ptr_eq(
            &coordinator
                .gate()
                .await
                .expect("the coordinator keeps the first-index gate"),
            &gate
        ),
        "a plain watch must not replace the gate retrieval waits on"
    );
    drop(leases);

    // A second checkout is a second coordinator.
    let other_root = PathBuf::from("other-checkout");
    let other = client::Client::for_test("other-codebase", Some(other_root.clone()));
    server.watch_once(other, other_root).await;
    assert_eq!(server.shared.leases.read().await.len(), 2);
}

fn current_server_state() -> ServerFreshness {
    ServerFreshness {
        state: IndexState::Current,
        indexed_revision: Some("rev-1".into()),
        graph_fresh: Some(true),
    }
}

#[tokio::test]
async fn canonical_search_omits_cached_checkout_freshness() {
    let base = client::Client::for_test("codebase", Some("checkout".into()));
    let server = server(base.clone(), "launch", true);
    let coordinator = attach(&server, &base, Path::new("checkout")).await;
    coordinator.set_last_job("job").await;
    coordinator
        .cache_freshness(
            "job".into(),
            ServerFreshness {
                state: IndexState::SyncFailed,
                ..current_server_state()
            },
        )
        .await;

    assert_eq!(
        server.freshness(&base, &CallBudget::unbounded()).await,
        Some(Freshness {
            state: IndexState::SyncFailed,
            indexed_revision: Some("rev-1".into()),
            graph_fresh: Some(true),
        })
    );
    assert_eq!(
        server
            .freshness(&base.for_canonical(), &CallBudget::unbounded())
            .await,
        None
    );
}

#[tokio::test]
async fn a_local_sync_failure_overrides_cached_successful_job_freshness() {
    use crate::engine::coordinator::{JobAwaited, ReconcileRun, Reconciled, Reconciler};

    struct FailedSync;
    impl Reconciler for FailedSync {
        fn reconcile(&self, _run: ReconcileRun) -> Reconciled {
            Box::pin(async { Err("gateway unavailable".to_string().into()) })
        }

        fn await_job(
            &self,
            _client: client::Client,
            _job_id: String,
            _observer: crate::engine::coordinator::JobObserver,
        ) -> JobAwaited {
            Box::pin(std::future::pending())
        }
    }

    let base = client::Client::for_test("codebase", Some("checkout".into()));
    let server = session(
        base.clone(),
        "launch",
        true,
        Engine::for_test(Arc::new(FailedSync)),
    );
    let coordinator = attach(&server, &base, Path::new("checkout")).await;
    coordinator.set_last_job("old-job").await;
    coordinator
        .cache_freshness("old-job".into(), current_server_state())
        .await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while coordinator.status().await.last_error.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the local sync reports its failure");

    let freshness = server
        .freshness(&base, &CallBudget::unbounded())
        .await
        .expect("a failed local sync makes indexed results stale");
    assert_eq!(freshness.state, IndexState::LocalSyncFailed);
    let footer = freshness.state.footer().expect("a failure has a footer");
    assert!(footer.contains("last local sync FAILED"));
    assert_eq!(
        server
            .freshness(&base.for_canonical(), &CallBudget::unbounded())
            .await,
        None,
        "a checkout failure must not mark canonical results stale"
    );
}

/// Two checkouts can share one codebase id. A bound checkout waits for its own
/// first index; a request with no checkout waits for every one of them.
#[tokio::test]
async fn checkout_readiness_does_not_use_another_checkouts_codebase_gate() {
    let first_root = PathBuf::from("first-checkout");
    let first = client::Client::for_test("shared-codebase", Some(first_root.clone()));
    let server = server(first.clone(), "launch", false);
    let first_gate = first_index(&server, "shared-codebase", &first_root).await;
    let second_gate = first_index(&server, "shared-codebase", Path::new("second-checkout")).await;
    first_gate.register_codebase("shared-codebase".into()).await;
    second_gate
        .register_codebase("shared-codebase".into())
        .await;
    second_gate
        .finish(Err("another checkout failed".into()))
        .await;

    assert!(
        tokio::time::timeout(
            Duration::from_millis(5),
            server.await_initial_client("code", &first, &CallBudget::unbounded())
        )
        .await
        .is_err(),
        "another checkout's first index must not answer for this one"
    );
    first_gate.finish(Ok(())).await;
    assert!(
        server
            .await_initial_client("code", &first, &CallBudget::unbounded())
            .await
            .is_ok()
    );

    let rootless = client::Client::for_test("shared-codebase", None);
    let message = server
        .await_initial_client("code", &rootless, &CallBudget::unbounded())
        .await
        .unwrap_err()
        .to_string();
    assert!(message.starts_with("code failed: "), "{message}");
    assert!(message.contains("another checkout failed"), "{message}");
}

/// The bound checkout can be an umbrella root above the launch directory. The
/// sync manifest is complete desired state, so the watched root must be the
/// umbrella the client is bound to, never the nested launch directory.
#[tokio::test]
async fn automatic_watching_uses_the_bound_umbrella_root() {
    let umbrella = PathBuf::from("umbrella");
    let base = client::Client::for_test("codebase", Some(umbrella.clone()));
    let server = server(base.clone(), umbrella.join("child"), false);

    server.watch_checkout_once(&base).await;

    let leases = server.shared.leases.read().await;
    let roots: Vec<_> = leases
        .values()
        .map(|lease| lease.coordinator().root().to_path_buf())
        .collect();
    assert_eq!(roots, vec![umbrella]);
}

#[tokio::test]
async fn first_index_gate_propagates_failure() {
    let gate = InitialIndexGate::pending();
    gate.finish(Err("embedding failed".into())).await;
    assert_eq!(gate.wait().await, Err("embedding failed".into()));
}

/// `repo.status()` reads no index, so it is the one lookup that answers during
/// a first index.
#[tokio::test]
async fn a_status_program_answers_during_a_first_index_and_another_lookup_does_not() {
    let stub = Stub::routes(vec![
        (
            "GET /v1/codebases/c/versions",
            Reply::ok(r#"[{"id":"v-mine","sourceId":"mine","files":2,"published":false}]"#),
        ),
        (
            "GET /v1/codebases/c/stats?versionId=v-mine",
            Reply::ok(
                r#"{"embeddedFiles":0,"skippedFiles":0,"failedFiles":0,"pendingFiles":2,"indexedBytes":0,"activeJob":{}}"#,
            ),
        ),
        (
            "GET /v1/codebases/c",
            Reply::ok(r#"{"id":"c","slug":"c"}"#),
        ),
    ])
    .await;
    let root = PathBuf::from("first-index-checkout");
    let client = client::Client::for_test_server(&stub.url)
        .with_codebase("c".into())
        .with_test_checkout(root.clone(), "mine");
    let mut context = SessionContext::for_test();
    // The wait for the gate ends before the deadline of the call.
    context.tool_deadline = Duration::from_secs(1);
    let server = McpServer::with_parts(
        context,
        client.clone(),
        root.clone(),
        true,
        Engine::for_test(Arc::new(IdleReconciler)),
    );
    let gate = server
        .watch_first_once(client.clone(), root)
        .await
        .expect("claim the first index");
    gate.register_codebase("c".into()).await;
    *server.shared.bound.lock().await = Some(client);
    let mut host = Host::connect(server).await;

    let status = host.call_tool("code", json!({"js": "repo.status()"})).await;
    let text = text_of(&status);
    assert_ne!(status["isError"], true, "{text}");
    assert!(text.contains("\"pending_files\": 2"), "{text}");
    assert!(text.contains("\"sync\": {"), "{text}");

    let search = host
        .call_tool("code", json!({"js": "repo.status(); find(\"alpha\")"}))
        .await;
    let text = text_of(&search);
    assert_eq!(search["isError"], true, "{text}");
    assert!(text.contains("first index"), "{text}");
}

#[test]
fn every_codebase_scoped_argument_schema_has_the_selector() {
    for tool in super::tools::router().list_all() {
        if tool.name == "index_codebase" {
            continue;
        }
        assert!(
            tool.input_schema["properties"].get("codebase").is_some(),
            "{} is missing the optional codebase selector",
            tool.name
        );
    }
}

/// A host sends the schema to a model API. Those refuse `oneOf` at the root and
/// can refuse a reference.
#[test]
fn the_refactor_schema_is_one_tagged_change_without_references() {
    let tool = super::tools::router()
        .list_all()
        .into_iter()
        .find(|tool| tool.name == "refactor")
        .expect("the refactor tool");
    let schema = serde_json::to_value(&tool.input_schema).expect("the schema serializes");
    assert_eq!(schema["type"], "object", "{schema:#}");
    assert!(!schema.to_string().contains("$ref"), "{schema:#}");
    let changes = schema["properties"]["change"]["oneOf"]
        .as_array()
        .unwrap_or_else(|| panic!("no tagged change: {schema:#}"));
    let ops: Vec<&str> = changes
        .iter()
        .map(|change| change["properties"]["op"]["const"].as_str().unwrap())
        .collect();
    assert_eq!(ops, ["rename", "delete", "undo"]);

    for (change, accepted) in [
        (json!({"op": "rename", "target": "a::B", "to": "C"}), true),
        (
            json!({"op": "delete", "target": "a::B", "allow_uncertain": true}),
            true,
        ),
        (json!({"op": "undo", "id": "x"}), true),
        (
            json!({"op": "delete", "target": "a::B", "force": true}),
            false,
        ),
        (json!({"op": "rename", "target": "a::B"}), false),
    ] {
        let args = serde_json::from_value::<RefactorArgs>(json!({"change": change}));
        assert_eq!(args.is_ok(), accepted, "{change}: {args:?}");
    }
}

/// Registered tool names, straight from the router the MCP host sees.
fn registered_tools() -> Vec<String> {
    super::tools::router()
        .list_all()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect()
}

fn server_instructions() -> &'static str {
    include_str!("docs/instructions/server.md")
}

fn skill_md() -> String {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/plugins/semctx/skills/codebase-retrieval/SKILL.md"
    );
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path}: {e}"))
}

/// Whole-token backticked identifiers — how tool names appear in prose.
/// Only spans whose entire content is a `snake_case` word count, so
/// `` `semctl index` ``, `` `path:line-range` `` and `` `--codebase` ``
/// are ignored without an allowlist entry.
fn backticked_idents(text: &str) -> Vec<String> {
    text.split('`')
        .skip(1)
        .step_by(2)
        .filter(|span| {
            !span.is_empty()
                && span.chars().next().is_some_and(|c| c.is_ascii_lowercase())
                && span
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
        .map(str::to_string)
        .collect()
}

/// Backticked idents that are neither registered tools nor known non-tool
/// vocabulary (parameters, enum values, states). A rename or removal of a
/// tool leaves the old name stranded in prose — this finds it.
fn phantom_tools(text: &str, tools: &[String]) -> Vec<String> {
    // Parameters, arg values, and job states the steering prose legitimately
    // backticks. Extend this list when adding prose, not when adding tools.
    const ALLOWED_NON_TOOLS: &[&str] = &[
        "codebase", "path", "js", "budget", "default", "complete", "semctl", "symbol", "plan",
    ];
    let is_registered_tool = |t: &str| -> bool {
        tools.iter().any(|n| n == t) || crate::commands::hook::event::names_semctx_tool(t)
    };
    let mut out: Vec<String> = backticked_idents(text)
        .into_iter()
        .filter(|t| !is_registered_tool(t))
        .filter(|t| !ALLOWED_NON_TOOLS.contains(&t.as_str()))
        .collect();
    out.sort();
    out.dedup();
    out
}

fn missing_from(text: &str, tools: &[String]) -> Vec<String> {
    tools
        .iter()
        .filter(|n| !text.contains(*n))
        .cloned()
        .collect()
}

#[test]
fn skill_covers_every_tool() {
    let missing = missing_from(&skill_md(), &registered_tools());
    assert!(
        missing.is_empty(),
        "plugins/semctx/skills/codebase-retrieval/SKILL.md never mentions registered tool(s) {missing:?} — \
         update its routing table"
    );
}

#[test]
fn every_tool_has_explicit_safety_annotations() {
    for tool in super::tools::router().list_all() {
        let spec = registry::spec(&tool.name).expect("every routed tool is registered");
        let tool = spec.describe(tool, &super::presentation::Presentation::UNKNOWN);
        let annotations = tool
            .annotations
            .unwrap_or_else(|| panic!("{} has no annotations", tool.name));
        assert!(
            annotations.read_only_hint.is_some(),
            "{} must declare readOnlyHint",
            tool.name
        );
        assert!(
            annotations.open_world_hint.is_some(),
            "{} must declare openWorldHint",
            tool.name
        );
        assert_eq!(annotations.title.as_deref(), Some(spec.title));
        match spec.effect {
            registry::ToolEffect::Index => {
                assert_eq!(annotations.read_only_hint, Some(false));
                assert_eq!(annotations.destructive_hint, Some(false));
                assert_eq!(annotations.idempotent_hint, Some(true));
            }
            registry::ToolEffect::ReadOnly => {
                assert_eq!(annotations.read_only_hint, Some(true));
            }
            registry::ToolEffect::Write => {
                assert_eq!(annotations.read_only_hint, Some(false));
                assert_eq!(annotations.destructive_hint, Some(true));
            }
        }
    }
}

#[test]
fn retrieval_skill_has_one_repository_source() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for relative in ["SKILL.md", "agents/openai.yaml"] {
        assert!(
            root.join("plugins/semctx/skills/codebase-retrieval")
                .join(relative)
                .is_file(),
            "shared retrieval skill is missing {relative}"
        );
        assert!(
            !root
                .join("skills/codebase-retrieval")
                .join(relative)
                .exists(),
            "do not copy shared skill assets into a host adapter"
        );
    }
}

#[test]
fn prior_index_permission_is_durable_in_agent_guidance() {
    for (name, text) in [
        ("server instructions", server_instructions().to_string()),
        ("retrieval skill", skill_md()),
    ] {
        assert!(
            text.contains("previously indexed") && text.contains("without asking again"),
            "{name} must say that an existing index is prior consent"
        );
    }
}

#[test]
fn first_index_gate_is_explained_in_agent_guidance() {
    for (name, text) in [
        ("server instructions", server_instructions().to_string()),
        ("retrieval skill", skill_md()),
    ] {
        assert!(
            text.contains("first-ever") && text.contains("5 seconds"),
            "{name} must explain the first-index readiness gate"
        );
    }
}

#[test]
fn steering_docs_name_no_phantom_tools() {
    let tools = registered_tools();
    let phantoms = phantom_tools(server_instructions(), &tools);
    assert!(
        phantoms.is_empty(),
        "docs/instructions/server.md backticks unknown ident(s) {phantoms:?} — \
         a renamed/removed tool, or a new term for ALLOWED_NON_TOOLS"
    );
    let phantoms = phantom_tools(&skill_md(), &tools);
    assert!(
        phantoms.is_empty(),
        "plugins/semctx/skills/codebase-retrieval/SKILL.md backticks unknown ident(s) {phantoms:?} — \
         a renamed/removed tool, or a new term for ALLOWED_NON_TOOLS"
    );
}

#[test]
fn phantom_detection_actually_fires() {
    let tools = registered_tools();
    let phantoms = phantom_tools("call `made_up_tool` first, then `code`.", &tools);
    assert_eq!(
        phantoms,
        vec!["made_up_tool".to_string()],
        "the phantom guard must flag unregistered tool names"
    );
}

#[test]
fn phantom_guard_understands_host_mcp_prefixes() {
    let tools = registered_tools();
    // Fully-qualified names map to their bare registered tool.
    for name in [
        "mcp__semctx__code",
        "mcp__plugin_semctx_semctx__code",
        "mcp__semctx_semctx_code",
        "mcp__semctx_code",
    ] {
        assert_eq!(
            phantom_tools(&format!("use `{name}`"), &tools),
            Vec::<String>::new()
        );
    }
    // A bogus qualified name is still caught.
    assert_eq!(
        phantom_tools("use `mcp__semctx_semctx_made_up`", &tools),
        vec!["mcp__semctx_semctx_made_up".to_string()]
    );
}

#[test]
fn nudge_copy_names_no_phantom_tools() {
    use crate::commands::hook::event::SearchKind;
    use crate::commands::hook::message::{self, Steer};
    // Exercise EVERY message branch — tier1 and tier2 across symbol,
    // multi-symbol, concept, literal, unknown, and filename queries.
    let steer = Steer::full();
    let copy = [
        message::tier1(&steer, SearchKind::Content, Some("symbol")),
        message::tier1(
            &steer,
            SearchKind::Content,
            Some("TransformPass|ModulePass"),
        ),
        message::tier1(&steer, SearchKind::Content, Some("how retry works")),
        message::tier1(&steer, SearchKind::Content, Some("foo|bar")),
        message::tier1(&steer, SearchKind::Content, None),
        message::tier1(&steer, SearchKind::Filename, None),
        message::tier2(&steer, SearchKind::Content, Some("symbol")),
        message::tier2(
            &steer,
            SearchKind::Content,
            Some("TransformPass|ModulePass"),
        ),
        message::tier2(&steer, SearchKind::Content, Some("how retry works")),
        message::tier2(&steer, SearchKind::Content, Some("foo|bar")),
        message::tier2(&steer, SearchKind::Content, None),
        message::tier2(&steer, SearchKind::Filename, None),
    ]
    .join(" ");
    let phantoms = phantom_tools(&copy, &registered_tools());
    assert!(
        phantoms.is_empty(),
        "PreToolUse nudge copy names unknown tool(s) {phantoms:?}"
    );
}
