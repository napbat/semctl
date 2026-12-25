//! Trigger coalescing, first-index handling, and event relevance.
//!
//! The coordinator takes its reconcile through [`Reconciler`], so these tests
//! count runs and hold a run open without a server and without a checkout.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use notify::event::{CreateKind, ModifyKind, RemoveKind};
use notify::{Event, EventKind};
use tokio::sync::{Semaphore, mpsc};

use super::{
    CheckoutCoordinator, CoordinatorSetup, CoordinatorTask, PathBuf, Reconciled, Reconciler,
    SyncLimits, SyncOutcome, TRIGGER_CAPACITY, Trigger, initial_job_result, is_interesting, jitter,
    relevance,
};
use crate::client::{Client, api};
use crate::engine::registry::CheckoutKey;
use crate::mcp::readiness::{FirstIndexPhase, InitialIndexGate};
use crate::sync::policy::SourcePolicy;
use crate::sync::walker::IGNORE_FILE;
use crate::sync::{SyncProgress, blocking, policy};

/// Somewhere no test writes, so a coordinator that starts reading the
/// filesystem fails instead of touching a real checkout.
const TEST_ROOT: &str = "/semctl-test-checkout";

/// A reconcile that reports when it starts and finishes only when the test
/// lets it.
struct CountingReconciler {
    runs: AtomicUsize,
    /// How many embedding-job polls this reconciler was asked for.
    polls: AtomicUsize,
    active_polls: Arc<AtomicUsize>,
    changed: AtomicBool,
    started: mpsc::UnboundedSender<()>,
    /// Each run takes one permit. A test that adds none holds the run open.
    release: Arc<Semaphore>,
    /// Each job poll takes one permit, so a test can hold embedding open.
    finish_polls: Arc<Semaphore>,
    /// The milestone each run publishes before it waits for its release.
    milestone: Option<SyncProgress>,
    /// How each run ends: `None` succeeds, and `Some` fails with the reason.
    failure: Option<String>,
}

struct ActivePoll(Arc<AtomicUsize>);
impl Drop for ActivePoll {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl CountingReconciler {
    fn new() -> (Arc<Self>, Runs) {
        Self::build(None, None)
    }

    /// A reconcile that reports `milestone` when it starts, and fails with
    /// `failure` instead of succeeding when the test releases it.
    fn reporting(milestone: SyncProgress, failure: Option<&str>) -> (Arc<Self>, Runs) {
        Self::build(Some(milestone), failure.map(str::to_string))
    }

    fn build(milestone: Option<SyncProgress>, failure: Option<String>) -> (Arc<Self>, Runs) {
        let (started, starts) = mpsc::unbounded_channel();
        let release = Arc::new(Semaphore::new(0));
        let finish_polls = Arc::new(Semaphore::new(0));
        let reconciler = Arc::new(Self {
            runs: AtomicUsize::new(0),
            polls: AtomicUsize::new(0),
            active_polls: Arc::new(AtomicUsize::new(0)),
            changed: AtomicBool::new(false),
            started,
            release: release.clone(),
            finish_polls: finish_polls.clone(),
            milestone,
            failure,
        });
        (
            reconciler.clone(),
            Runs {
                starts,
                release,
                finish_polls,
            },
        )
    }

    fn count(&self) -> usize {
        self.runs.load(Ordering::Acquire)
    }

    fn polls(&self) -> usize {
        self.polls.load(Ordering::Acquire)
    }
}

/// The test's side of [`CountingReconciler`].
struct Runs {
    starts: mpsc::UnboundedReceiver<()>,
    release: Arc<Semaphore>,
    finish_polls: Arc<Semaphore>,
}

impl Runs {
    /// Let `count` runs finish.
    fn release(&self, count: usize) {
        self.release.add_permits(count);
    }

    /// Let `count` embedding-job polls finish.
    fn release_polls(&self, count: usize) {
        self.finish_polls.add_permits(count);
    }

    /// Wait for the next run to start.
    async fn next_start(&mut self) {
        tokio::time::timeout(Duration::from_secs(5), self.starts.recv())
            .await
            .expect("a reconcile must start")
            .expect("the coordinator must stay alive");
    }

    /// Fail if another run starts within a short window.
    async fn no_further_start(&mut self) {
        assert!(
            tokio::time::timeout(Duration::from_millis(80), self.starts.recv())
                .await
                .is_err(),
            "no further reconcile may run"
        );
    }
}

impl Reconciler for CountingReconciler {
    fn reconcile(&self, run: super::ReconcileRun) -> Reconciled {
        let attempt = self.runs.fetch_add(1, Ordering::AcqRel) + 1;
        let changed = self.changed.load(Ordering::Acquire);
        let _ = self.started.send(());
        let release = self.release.clone();
        let milestone = self.milestone.clone();
        let failure = self.failure.clone();
        Box::pin(async move {
            if let Some(milestone) = &milestone {
                run.progress.publish(milestone);
            }
            let permit = release.acquire().await;
            // Only a closed semaphore fails, and no test closes one.
            if let Ok(permit) = permit {
                permit.forget();
            }
            if let Some(reason) = failure {
                return Err(reason.into());
            }
            Ok(SyncOutcome {
                codebase_id: "codebase".to_string(),
                job_id: if changed {
                    format!("job-{attempt}")
                } else {
                    "job".to_string()
                },
                uploaded: usize::from(changed),
                to_delete: 0,
                failed: Vec::new(),
            })
        })
    }

    fn await_job(
        &self,
        _client: Client,
        _job_id: String,
        _observer: super::JobObserver,
    ) -> super::JobAwaited {
        self.polls.fetch_add(1, Ordering::AcqRel);
        let finish = self.finish_polls.clone();
        self.active_polls.fetch_add(1, Ordering::AcqRel);
        let active = ActivePoll(self.active_polls.clone());
        Box::pin(async move {
            let _active = active;
            // Only a closed semaphore fails, and no test closes one.
            if let Ok(permit) = finish.acquire().await {
                permit.forget();
            }
            Ok(())
        })
    }
}

/// A coordinator with no watcher, no periodic timer, and a counting reconcile.
/// The task is returned unstarted so a test can queue triggers first.
async fn coordinator(
    reconciler: Arc<dyn Reconciler>,
) -> (Arc<CheckoutCoordinator>, CoordinatorTask) {
    // A unit test must not depend on a timer.
    build(reconciler, None, Some(0)).await
}

/// [`coordinator`], with the first-index gate and the re-sync interval a test
/// needs.
async fn build(
    reconciler: Arc<dyn Reconciler>,
    gate: Option<Arc<InitialIndexGate>>,
    resync_secs: Option<u64>,
) -> (Arc<CheckoutCoordinator>, CoordinatorTask) {
    let client = Client::for_test("codebase", None);
    let (_sender, batches) = mpsc::channel(4);
    CheckoutCoordinator::new(CoordinatorSetup {
        key: CheckoutKey::for_client(&client, PathBuf::from(TEST_ROOT)).await,
        client,
        resync_secs,
        watch: Err("no watcher in tests".to_string()),
        batches,
        overflow: Arc::new(AtomicBool::new(false)),
        gate,
        reconciler,
        scan_permits: Arc::new(Semaphore::new(2)),
        limits: SyncLimits::new(Arc::new(Semaphore::new(2))),
    })
}

/// A burst is what a host produces when several tool calls resolve the same
/// checkout at once. It must cost one reconcile, not ten.
#[tokio::test]
async fn a_burst_of_triggers_becomes_one_reconcile() {
    let (reconciler, mut runs) = CountingReconciler::new();
    let (coordinator, task) = coordinator(reconciler.clone()).await;
    for _ in 0..10 {
        coordinator.trigger(Trigger::Explicit);
    }

    task.spawn();
    runs.release(10);
    runs.next_start().await;
    runs.no_further_start().await;

    assert_eq!(reconciler.count(), 1);
}

/// The run in progress already scanned, so it proves nothing for the caller.
#[tokio::test]
async fn settle_waits_for_a_later_run_and_for_its_job() {
    let (reconciler, mut runs) = CountingReconciler::new();
    reconciler.changed.store(true, Ordering::Release);
    let (coordinator, task) = coordinator(reconciler).await;
    task.spawn();
    coordinator.trigger(Trigger::Explicit);
    runs.next_start().await;
    let mut settled = tokio::spawn(async move { coordinator.settle().await });
    tokio::task::yield_now().await;
    runs.release(1);
    runs.next_start().await;
    runs.release(1);
    let early = tokio::time::timeout(Duration::from_millis(80), &mut settled).await;
    assert!(early.is_err(), "the job of the run still runs");
    runs.release_polls(2);
    settled.await.unwrap();
}

/// A trigger that arrives while a reconcile runs cannot be folded into it: the
/// scan already read the tree. It must produce exactly one follow-up.
#[tokio::test]
async fn a_trigger_during_a_run_produces_exactly_one_follow_up() {
    let (reconciler, mut runs) = CountingReconciler::new();
    let (coordinator, task) = coordinator(reconciler.clone()).await;
    task.spawn();

    coordinator.trigger(Trigger::Explicit);
    runs.next_start().await;
    for _ in 0..4 {
        coordinator.trigger(Trigger::Explicit);
    }

    runs.release(2);
    runs.next_start().await;
    runs.no_further_start().await;

    assert_eq!(reconciler.count(), 2);
}

/// An explicit sync after the startup index is a second reconcile, not a
/// coalesced one: the startup run was already in flight.
#[tokio::test]
async fn an_explicit_trigger_after_startup_runs_twice() {
    let (reconciler, mut runs) = CountingReconciler::new();
    let (coordinator, task) = coordinator(reconciler.clone()).await;
    task.spawn();

    coordinator.trigger(Trigger::Startup);
    runs.next_start().await;
    runs.release(1);
    coordinator.trigger(Trigger::Explicit);
    runs.next_start().await;
    runs.release(1);
    runs.no_further_start().await;

    assert_eq!(reconciler.count(), 2);
}

/// A trigger must never be lost quietly. When the queue is full, the overflow
/// flag carries the fact that something was dropped, and a run still happens.
#[tokio::test]
async fn a_full_trigger_queue_sets_overflow_and_still_runs() {
    let (reconciler, mut runs) = CountingReconciler::new();
    let (coordinator, task) = coordinator(reconciler.clone()).await;
    for _ in 0..=TRIGGER_CAPACITY {
        coordinator.trigger(Trigger::Explicit);
    }
    assert!(
        coordinator.status().await.trigger_overflow,
        "a dropped trigger must be recorded"
    );

    task.spawn();
    runs.release(2);
    runs.next_start().await;
    runs.no_further_start().await;

    assert_eq!(reconciler.count(), 1);
    assert!(
        !coordinator.status().await.trigger_overflow,
        "the run must clear the overflow it acted on"
    );
}

/// Status is what `sync_status` and the daemon report from.
#[tokio::test]
async fn status_reports_the_last_job_and_the_watcher_state() {
    let (reconciler, mut runs) = CountingReconciler::new();
    let (coordinator, task) = coordinator(reconciler).await;
    task.spawn();
    coordinator.trigger(Trigger::Startup);
    runs.release(1);
    runs.next_start().await;

    let status = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let status = coordinator.status().await;
            if status.last_job_id.is_some() {
                return status;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("a startup run always records its job");

    assert_eq!(status.last_job_id.as_deref(), Some("job"));
    assert_eq!(status.codebase_id.as_deref(), Some("codebase"));
    assert_eq!(
        status.watcher,
        super::WatcherState::Unavailable("no watcher in tests".to_string())
    );
    assert!(!status.running);
    assert!(status.last_error.is_none());
    assert!(status.to_string().contains("job job"));
}

/// Poll the coordinator's status until its first index reaches `expected`.
async fn wait_for_phase(coordinator: &CheckoutCoordinator, expected: FirstIndexPhase) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while coordinator.status().await.first_index.as_ref() != Some(&expected) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the first index must reach {expected}"));
}

/// Nothing waits for a first index any more, so status is the only way to
/// follow it. Each phase comes from the gate and from the last recorded job.
#[tokio::test]
async fn status_follows_a_first_index_through_its_phases() {
    let (reconciler, mut runs) = CountingReconciler::new();
    let gate = Arc::new(InitialIndexGate::pending());
    let (coordinator, task) = build(reconciler, Some(gate.clone()), Some(0)).await;
    assert_eq!(
        coordinator.status().await.first_index,
        Some(FirstIndexPhase::Registering)
    );
    task.spawn();
    coordinator.trigger(Trigger::Startup);

    gate.register_codebase("codebase".to_string()).await;
    runs.next_start().await;
    wait_for_phase(&coordinator, FirstIndexPhase::Syncing).await;

    runs.release(1);
    let embedding = FirstIndexPhase::Embedding {
        job_id: Some("job".to_string()),
    };
    wait_for_phase(&coordinator, embedding.clone()).await;
    assert!(
        coordinator
            .status()
            .await
            .to_string()
            .contains("first index embedding (job job)")
    );

    runs.release_polls(1);
    wait_for_phase(&coordinator, FirstIndexPhase::Ready).await;
}

/// A checkout that no `index_codebase` call claimed has no first index to
/// report.
#[tokio::test]
async fn status_has_no_first_index_phase_without_a_gate() {
    let (reconciler, _runs) = CountingReconciler::new();
    let (coordinator, _task) = coordinator(reconciler).await;

    let status = coordinator.status().await;

    assert_eq!(status.first_index, None);
    assert!(status.to_string().contains("first index (none)"));
}

fn uploading(uploaded_files: usize, total_files: usize) -> SyncProgress {
    SyncProgress::Uploading {
        uploaded_files,
        total_files,
    }
}

/// Wait for a published progress change, without polling the coordinator.
async fn wait_for_progress(coordinator: &CheckoutCoordinator, expected: Option<SyncProgress>) {
    let mut changes = coordinator.subscribe_status();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if coordinator.status().await.sync_progress == expected {
                return;
            }
            changes
                .changed()
                .await
                .expect("the coordinator owns its publisher");
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the sync progress must become {expected:?}"));
}

/// `sync_status` and `semctl daemon status` report how far the running
/// reconcile has come. The milestone must be visible while the reconcile runs
/// and gone when it ends.
#[tokio::test]
async fn status_shows_the_running_reconciles_progress_until_it_ends() {
    let (reconciler, mut runs) = CountingReconciler::reporting(uploading(3, 10), None);
    let (coordinator, task) = coordinator(reconciler).await;
    assert_eq!(coordinator.status().await.sync_progress, None);
    task.spawn();

    coordinator.trigger(Trigger::Explicit);
    runs.next_start().await;
    wait_for_progress(&coordinator, Some(uploading(3, 10))).await;
    let running = coordinator.status().await;
    assert!(running.running);
    assert!(
        running.to_string().contains("sync uploading 3/10 files"),
        "{running}"
    );

    runs.release(1);
    wait_for_progress(&coordinator, None).await;
    assert!(!coordinator.status().await.running);
    assert!(
        coordinator
            .status()
            .await
            .to_string()
            .contains("sync (none)")
    );
}

/// A failed reconcile must not leave its last milestone behind. The status
/// would otherwise show an upload that no longer runs.
#[tokio::test]
async fn a_failed_reconcile_clears_its_progress() {
    let (reconciler, mut runs) = CountingReconciler::reporting(uploading(3, 10), Some("boom"));
    let (coordinator, task) = coordinator(reconciler).await;
    coordinator
        .record(
            Trigger::Startup,
            &Ok(SyncOutcome {
                codebase_id: "codebase".into(),
                job_id: "previous-success".into(),
                uploaded: 1,
                to_delete: 0,
                failed: Vec::new(),
            }),
            &super::BindingEvidence::default(),
        )
        .await;
    task.spawn();

    coordinator.trigger(Trigger::Explicit);
    runs.next_start().await;
    wait_for_progress(&coordinator, Some(uploading(3, 10))).await;
    let mut changes = coordinator.subscribe_status();
    let recording = coordinator.run.lock().await;
    runs.release(1);
    assert!(
        tokio::time::timeout(Duration::from_millis(80), changes.changed())
            .await
            .is_err(),
        "clearing progress must wait until this attempt's outcome is recorded",
    );
    drop(recording);

    // The first cleared milestone must already carry this attempt's error,
    // even though the retained server job belongs to an earlier success.
    wait_for_progress(&coordinator, None).await;
    let status = coordinator.status().await;
    assert!(!status.running);
    assert_eq!(status.last_job_id.as_deref(), Some("previous-success"));
    assert_eq!(status.last_error.as_deref(), Some("boom"));
    assert_eq!(status.sync_progress, None);
}

/// Cancelling the coordinator drops the run in progress. Its milestone must go
/// with it.
#[tokio::test]
async fn a_cancelled_reconcile_clears_its_progress() {
    let (reconciler, mut runs) = CountingReconciler::reporting(uploading(3, 10), None);
    let (coordinator, task) = coordinator(reconciler).await;
    task.spawn();
    coordinator.trigger(Trigger::Explicit);
    runs.next_start().await;
    wait_for_progress(&coordinator, Some(uploading(3, 10))).await;

    coordinator.cancel();

    wait_for_progress(&coordinator, None).await;
    assert!(!coordinator.status().await.running);
}

/// The daemon status crosses the process boundary. A daemon that predates the
/// first-index and sync-progress fields sends neither, and the reader must
/// still decode its status.
#[test]
fn a_status_from_an_older_daemon_decodes_without_the_newer_fields() {
    let old = serde_json::json!({
        "root": "/work/checkout", "codebase_id": "codebase", "leases": 1,
        "watcher": "active", "last_job_id": null, "running": false,
        "pending_triggers": 0, "trigger_overflow": false,
        "last_outcome": null, "last_error": null,
    });

    let status: super::CoordinatorStatus =
        serde_json::from_value(old).expect("decode a status from an older daemon");

    assert_eq!(status.first_index, None);
    assert_eq!(status.sync_progress, None);
    assert_eq!(status.retry_after_secs, None);
    assert_eq!(status.embedding, None);
}

#[test]
fn a_status_carries_its_sync_progress_across_the_wire() {
    let current = serde_json::json!({
        "root": "/work/checkout", "codebase_id": "codebase", "leases": 1,
        "watcher": "active", "last_job_id": null, "running": true,
        "pending_triggers": 0, "trigger_overflow": false,
        "last_outcome": null, "last_error": null,
        "sync_progress": {"uploading": {"uploaded_files": 3, "total_files": 10}},
    });

    let status: super::CoordinatorStatus =
        serde_json::from_value(current).expect("decode a status with progress");
    let encoded = serde_json::to_value(&status).expect("encode the status");

    assert_eq!(status.sync_progress, Some(uploading(3, 10)));
    assert_eq!(
        encoded["sync_progress"],
        serde_json::json!({"uploading": {"uploaded_files": 3, "total_files": 10}})
    );
}

/// A second reconcile during embedding sees the same pending gate. It must not
/// start a second poll: the poll that finished last would otherwise decide the
/// result for every session, and a succeeded first index could turn failed.
#[tokio::test]
async fn a_second_run_does_not_poll_a_gate_that_is_already_polled() {
    let (reconciler, mut runs) = CountingReconciler::new();
    let gate = Arc::new(InitialIndexGate::pending());
    let (coordinator, task) = build(reconciler.clone(), Some(gate.clone()), Some(0)).await;
    gate.register_codebase("codebase".to_string()).await;
    task.spawn();

    coordinator.trigger(Trigger::Startup);
    runs.release(1);
    runs.next_start().await;
    // The second run starts after the first finished, so the first run's claim
    // on the gate is already taken when the second reports its job.
    coordinator.trigger(Trigger::Explicit);
    runs.release(1);
    runs.next_start().await;
    runs.no_further_start().await;

    assert_eq!(reconciler.count(), 2, "both runs must reconcile");
    assert_eq!(reconciler.polls(), 1, "one gate is polled once");

    runs.release_polls(1);
    let outcome = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(outcome) = gate.outcome().await {
                return outcome;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the one poll reports the first index");
    assert_eq!(outcome, Ok(()));
}

/// A checkout is re-indexed into a new codebase when the server deleted the
/// old one. The gate carries the new id, and reconciling into the stored one
/// would upload into a codebase that no longer exists.
#[tokio::test]
async fn the_gates_codebase_replaces_the_one_the_coordinator_holds() {
    let (reconciler, _runs) = CountingReconciler::new();
    let gate = Arc::new(InitialIndexGate::pending());
    let (coordinator, _task) = build(reconciler, Some(gate.clone()), Some(0)).await;
    assert_eq!(coordinator.codebase_id().await.as_deref(), Some("codebase"));

    gate.register_codebase("re-indexed".to_string()).await;

    assert!(coordinator.await_codebase(Some(&gate)).await);
    assert_eq!(
        coordinator.codebase_id().await.as_deref(),
        Some("re-indexed")
    );
}

/// A gate that ended without naming a codebase leaves the stored one in place,
/// so a later explicit sync still has somewhere to reconcile into.
#[tokio::test]
async fn a_gate_without_a_codebase_keeps_the_stored_one() {
    let (reconciler, _runs) = CountingReconciler::new();
    let gate = Arc::new(InitialIndexGate::pending());
    let (coordinator, _task) = build(reconciler, Some(gate.clone()), Some(0)).await;
    gate.finish(Err("embedding failed".to_string())).await;

    assert!(coordinator.await_codebase(Some(&gate)).await);
    assert_eq!(coordinator.codebase_id().await.as_deref(), Some("codebase"));
}

/// The interval reaches this timer from a session, so it is external data. An
/// interval that cannot name an instant must disable the backstop rather than
/// end the reconcile loop.
#[tokio::test]
async fn an_impossible_resync_interval_disables_the_periodic_timer() {
    let (reconciler, _runs) = CountingReconciler::new();
    let (coordinator, _task) = build(reconciler, None, Some(u64::MAX)).await;

    assert!(coordinator.periodic_timer().is_none());
}

/// The offset spreads coordinators without a random-number source, and one
/// checkout always picks the same offset.
#[test]
fn the_periodic_offset_is_stable_and_inside_one_interval() {
    let interval = Duration::from_mins(5);
    let first = jitter(std::path::Path::new("/work/first"), interval);
    let second = jitter(std::path::Path::new("/work/second"), interval);

    assert!(first < interval);
    assert!(second < interval);
    assert_ne!(first, second, "two checkouts must not tick together");
    assert_eq!(first, jitter(std::path::Path::new("/work/first"), interval));
}

fn test_policy(root: &std::path::Path) -> SourcePolicy {
    SourcePolicy::load(root, &blocking::Cancellation::default()).expect("load the source policy")
}

fn event(kind: EventKind) -> Event {
    Event::new(kind).add_path(PathBuf::from("src/lib.rs"))
}

#[test]
fn scan_access_does_not_schedule_another_sync() {
    let temp = tempfile::tempdir().expect("temporary checkout");
    let mut policy = test_policy(temp.path());

    for kind in [
        EventKind::Access(notify::event::AccessKind::Read),
        EventKind::Access(notify::event::AccessKind::Open(
            notify::event::AccessMode::Read,
        )),
        EventKind::Access(notify::event::AccessKind::Open(
            notify::event::AccessMode::Write,
        )),
        EventKind::Access(notify::event::AccessKind::Close(
            notify::event::AccessMode::Read,
        )),
    ] {
        assert!(
            !is_interesting(&[event(kind)], &mut policy),
            "accepted {kind:?}"
        );
    }
}

#[test]
fn mutations_still_schedule_a_sync() {
    let temp = tempfile::tempdir().expect("temporary checkout");
    let mut policy = test_policy(temp.path());

    for kind in [
        EventKind::Access(notify::event::AccessKind::Close(
            notify::event::AccessMode::Write,
        )),
        EventKind::Create(CreateKind::File),
        EventKind::Modify(ModifyKind::Any),
        EventKind::Remove(RemoveKind::File),
    ] {
        assert!(
            is_interesting(&[event(kind)], &mut policy),
            "rejected {kind:?}"
        );
    }
}

#[test]
fn vcs_events_remain_ignored() {
    let temp = tempfile::tempdir().expect("temporary checkout");
    let mut policy = test_policy(temp.path());
    let event =
        Event::new(EventKind::Modify(ModifyKind::Any)).add_path(PathBuf::from(".git/index"));

    assert!(!is_interesting(&[event], &mut policy));
}

#[test]
fn the_ignore_file_filters_watcher_events() {
    let temp = tempfile::tempdir().expect("temporary checkout");
    std::fs::write(temp.path().join(IGNORE_FILE), "private.txt\n").expect("write ignore rules");
    let mut policy = test_policy(temp.path());
    let event =
        Event::new(EventKind::Modify(ModifyKind::Any)).add_path(temp.path().join("private.txt"));
    assert!(!is_interesting(&[event], &mut policy));
}

#[test]
fn ignore_file_changes_always_schedule_a_scan() {
    let temp = tempfile::tempdir().expect("temporary checkout");
    std::fs::write(temp.path().join(".gitignore"), IGNORE_FILE).expect("write ignore rules");
    let mut policy = test_policy(temp.path());
    let event =
        Event::new(EventKind::Modify(ModifyKind::Any)).add_path(temp.path().join(IGNORE_FILE));
    assert!(is_interesting(&[event], &mut policy));
}

/// The batch check must apply the same rules the manifest applies, and it must
/// remember the rule files it read so the next batch can be filtered cheaply.
#[tokio::test]
async fn the_relevance_check_applies_the_source_policy() {
    let temp = tempfile::tempdir().expect("temporary checkout");
    let root = std::fs::canonicalize(temp.path()).expect("canonical checkout");
    std::fs::write(root.join(".gitignore"), "ignored.txt\n").expect("write ignore rules");

    let (relevant, observed) = relevance(
        &root,
        vec![Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.join("ignored.txt"))],
        HashSet::new(),
    )
    .await;
    assert!(!relevant, "an ignored file must not schedule a reconcile");
    assert!(
        observed.iter().any(|path| path.ends_with(".gitignore")),
        "the rule files it read must stay observed"
    );

    let (relevant, _) = relevance(
        &root,
        vec![Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.join("src/lib.rs"))],
        HashSet::new(),
    )
    .await;
    assert!(relevant, "a source edit must schedule a reconcile");
}

/// The incident loop on Windows: `git status` in a sync rewrites the index,
/// Windows reports the own modification of `.git`, and that event started the
/// next sync about once a second. A directory's own modification never
/// changes the manifest, but a new nested repository still does.
#[tokio::test]
async fn the_own_modification_of_a_directory_does_not_schedule_a_sync() {
    let temp = tempfile::tempdir().expect("temporary checkout");
    let root = std::fs::canonicalize(temp.path()).expect("canonical checkout");
    let status = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(&root)
        .status()
        .expect("run git init");
    assert!(status.success());
    std::fs::create_dir_all(root.join("nested/.git")).expect("create a nested repository");

    for (name, kind, path, expected) in [
        (
            "the .git directory",
            EventKind::Modify(ModifyKind::Any),
            root.join(".git"),
            false,
        ),
        (
            "the checkout root",
            EventKind::Modify(ModifyKind::Any),
            root.clone(),
            false,
        ),
        (
            "a new nested repository",
            EventKind::Create(CreateKind::Folder),
            root.join("nested/.git"),
            true,
        ),
    ] {
        let (relevant, _) =
            relevance(&root, vec![Event::new(kind).add_path(path)], HashSet::new()).await;
        assert_eq!(relevant, expected, "{name}");
    }
}

/// A private scratch file must not even cost a policy load.
#[tokio::test]
async fn private_scratch_events_are_never_relevant() {
    let temp = tempfile::tempdir().expect("temporary checkout");
    let root = std::fs::canonicalize(temp.path()).expect("canonical checkout");
    let scratch = root.join(".semctl-0123456789ab-0.edit");
    assert!(policy::is_private_path(&scratch));

    let (relevant, _) = relevance(
        &root,
        vec![Event::new(EventKind::Create(CreateKind::File)).add_path(scratch)],
        HashSet::new(),
    )
    .await;

    assert!(!relevant);
}

fn job(completed: bool, failed: i64, error: Option<&str>) -> api::JobStatus {
    api::JobStatus {
        files_to_embed: 3,
        files_to_delete: 0,
        files_embedded: if completed { 3 - failed } else { 1 },
        files_deleted: 0,
        files_failed: failed,
        files_skipped: 0,
        chunk_count: completed.then_some(12),
        error: error.map(str::to_string),
        current_stage: None,
        operations_per_second: None,
        started_at: Some("2026-07-31T00:00:00Z".into()),
        completed_at: completed.then(|| "2026-07-31T00:00:01Z".into()),
    }
}

/// Retrieval must never run against a partial first index.
#[test]
fn first_index_requires_terminal_success() {
    assert!(initial_job_result("j", &job(false, 0, None)).is_none());
    assert_eq!(initial_job_result("j", &job(true, 0, None)), Some(Ok(())));
    assert!(
        initial_job_result("j", &job(true, 1, None))
            .expect("a completed job is terminal")
            .expect_err("failed files must fail the gate")
            .contains("1 failed file")
    );
    assert!(
        initial_job_result("j", &job(true, 0, Some("worker died")))
            .expect("an errored job is terminal")
            .expect_err("a job error must fail the gate")
            .contains("worker died")
    );
}

async fn wait_for_embedding(
    coordinator: &CheckoutCoordinator,
    job_id: &str,
    state: super::embedding::EmbeddingState,
) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if coordinator
                .status()
                .await
                .embedding
                .as_ref()
                .is_some_and(|job| job.job_id == job_id && job.state == state)
            {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the current embedding job must reach the expected state");
}

async fn wait_for_active_polls(reconciler: &CountingReconciler, expected: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while reconciler.active_polls.load(Ordering::Acquire) != expected {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("owned job observers must start or cancel");
}

#[tokio::test]
async fn later_embedding_jobs_do_not_block_reconcile_and_superseded_polls_are_cancelled() {
    use super::embedding::EmbeddingState;
    let (reconciler, mut runs) = CountingReconciler::new();
    reconciler.changed.store(true, Ordering::Release);
    let (coordinator, task) = build(reconciler.clone(), None, Some(0)).await;
    task.spawn();
    coordinator.trigger(Trigger::Startup);
    runs.next_start().await;
    runs.release(1);
    wait_for_embedding(&coordinator, "job-1", EmbeddingState::Queued).await;
    wait_for_active_polls(&reconciler, 1).await;
    runs.release_polls(1);
    wait_for_embedding(&coordinator, "job-1", EmbeddingState::Completed).await;

    coordinator.trigger(Trigger::Explicit);
    runs.next_start().await;
    assert!(coordinator.status().await.running);
    runs.release(1);
    wait_for_embedding(&coordinator, "job-2", EmbeddingState::Queued).await;
    wait_for_active_polls(&reconciler, 1).await;
    // The next local run remains responsive while job-2 is held open.
    coordinator.trigger(Trigger::Explicit);
    runs.next_start().await;
    runs.release(1);
    wait_for_embedding(&coordinator, "job-3", EmbeddingState::Queued).await;
    wait_for_active_polls(&reconciler, 1).await;
    assert_eq!(reconciler.polls(), 3);

    drop(coordinator);
    wait_for_active_polls(&reconciler, 0).await;
}

#[tokio::test]
async fn the_historical_first_gate_cannot_complete_a_newer_meaningful_job() {
    use super::embedding::EmbeddingState;
    let (reconciler, mut runs) = CountingReconciler::new();
    reconciler.changed.store(true, Ordering::Release);
    let gate = Arc::new(InitialIndexGate::pending());
    let (coordinator, task) = build(reconciler.clone(), Some(gate.clone()), Some(0)).await;
    gate.register_codebase("codebase".to_string()).await;
    task.spawn();
    coordinator.trigger(Trigger::Startup);
    runs.next_start().await;
    runs.release(1);
    wait_for_active_polls(&reconciler, 1).await;

    coordinator.trigger(Trigger::Explicit);
    runs.next_start().await;
    runs.release(1);
    wait_for_embedding(&coordinator, "job-2", EmbeddingState::Queued).await;
    wait_for_active_polls(&reconciler, 2).await;
    // Semaphore waiters are FIFO: the first gate's older job finishes first.
    runs.release_polls(1);
    wait_for_phase(&coordinator, FirstIndexPhase::Ready).await;
    wait_for_embedding(&coordinator, "job-2", EmbeddingState::Queued).await;
    runs.release_polls(1);
    wait_for_embedding(&coordinator, "job-2", EmbeddingState::Completed).await;
}

#[tokio::test]
async fn explicit_coordinator_cancellation_stops_the_current_job_observer() {
    let (reconciler, mut runs) = CountingReconciler::new();
    let (coordinator, task) = build(reconciler.clone(), None, Some(0)).await;
    task.spawn();
    coordinator.trigger(Trigger::Startup);
    runs.next_start().await;
    runs.release(1);
    wait_for_active_polls(&reconciler, 1).await;
    coordinator.cancel();
    wait_for_active_polls(&reconciler, 0).await;
    assert!(matches!(
        coordinator.status().await.watcher,
        super::WatcherState::Unavailable(_)
    ));
}
