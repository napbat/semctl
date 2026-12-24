//! Paused-time checks of automatic failure retries, refusals, sync owner
//! pauses, and immediate requests.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::StatusCode;
use tokio::sync::{Semaphore, mpsc};

use crate::client::{ApiFailure, Client};
use crate::engine::coordinator::{
    BindingEvidence, CheckoutCoordinator, CoordinatorSetup, EvidenceRead, JobAwaited,
    OwnershipRead, ReconcileError, ReconcileRun, Reconciled, Reconciler, TRIGGER_CAPACITY, Trigger,
    manifest_post,
};
use crate::engine::registry::CheckoutKey;
use crate::mcp::readiness::InitialIndexGate;
use crate::sync::{
    ManifestPost, SyncLimits, SyncOutcome, SyncPause, SyncRefusal, SyncTarget, UploadFailure,
};

#[derive(Clone, Copy)]
enum Outcome {
    Complete,
    Failure,
    /// A gateway answered `503`, classified the way the production reconciler
    /// classifies a failed sync.
    Unavailable,
    /// The server refused the codebase for the signed-in account.
    Refused,
    Partial,
}

struct ScriptedReconciler {
    outcomes: Mutex<VecDeque<Outcome>>,
    starts: mpsc::UnboundedSender<()>,
    count: AtomicUsize,
    /// The target of each reconcile, in order.
    targets: Mutex<Vec<SyncTarget>>,
    /// What the coordinator reads as its local binding evidence.
    evidence: Mutex<BindingEvidence>,
    /// The manifest policy of each reconcile, in order.
    posts: Mutex<Vec<ManifestPost>>,
    /// What the sync owner check answers. `None` admits the run.
    pause: Mutex<Option<SyncPause>>,
}

impl ScriptedReconciler {
    fn targets(&self) -> Vec<SyncTarget> {
        self.targets
            .lock()
            .expect("test target lock must not be poisoned")
            .clone()
    }

    fn posts(&self) -> Vec<ManifestPost> {
        self.posts
            .lock()
            .expect("test post lock must not be poisoned")
            .clone()
    }

    fn set_pause(&self, pause: Option<SyncPause>) {
        *self
            .pause
            .lock()
            .expect("test pause lock must not be poisoned") = pause;
    }

    fn set_login(&self, generation: u64) {
        self.evidence
            .lock()
            .expect("test evidence lock must not be poisoned")
            .login = Some(generation);
    }
}

fn refusal() -> SyncRefusal {
    SyncRefusal {
        codebase_id: Some("codebase".to_string()),
        blocked_by: None,
        reason: "The signed-in account has no codebase for the checkout.".to_string(),
        next: "Run `semctl index`.".to_string(),
    }
}

impl Reconciler for ScriptedReconciler {
    fn reconcile(&self, run: ReconcileRun) -> Reconciled {
        self.count.fetch_add(1, Ordering::AcqRel);
        self.targets
            .lock()
            .expect("test target lock must not be poisoned")
            .push(run.target);
        self.posts
            .lock()
            .expect("test post lock must not be poisoned")
            .push(run.post);
        let _ = self.starts.send(());
        let outcome = self
            .outcomes
            .lock()
            .expect("test outcome lock must not be poisoned")
            .pop_front()
            .expect("each reconcile must have a scripted outcome");
        Box::pin(async move {
            match outcome {
                Outcome::Failure => return Err("server unavailable".to_string().into()),
                Outcome::Unavailable => {
                    let failure = ApiFailure::new(
                        StatusCode::SERVICE_UNAVAILABLE,
                        None,
                        None,
                        "the server is unavailable".to_string(),
                    );
                    return Err(ReconcileError::from_sync(anyhow::Error::new(failure)));
                }
                Outcome::Refused => return Err(ReconcileError::Refused(refusal())),
                Outcome::Complete | Outcome::Partial => {}
            }
            Ok(SyncOutcome {
                codebase_id: "codebase".to_string(),
                job_id: "job".to_string(),
                uploaded: 0,
                to_delete: 0,
                failed: if matches!(outcome, Outcome::Partial) {
                    vec![UploadFailure {
                        path: "src/lib.rs".to_string(),
                        reason: "server unavailable".to_string(),
                    }]
                } else {
                    Vec::new()
                },
            })
        })
    }

    fn await_job(
        &self,
        _client: Client,
        _job_id: String,
        _observer: super::super::JobObserver,
    ) -> JobAwaited {
        Box::pin(async { Ok(()) })
    }

    fn binding_evidence(&self, _root: PathBuf, _stored_login: bool) -> EvidenceRead {
        let evidence = self
            .evidence
            .lock()
            .expect("test evidence lock must not be poisoned")
            .clone();
        Box::pin(std::future::ready(evidence))
    }

    fn ownership(&self) -> OwnershipRead {
        let pause = self
            .pause
            .lock()
            .expect("test pause lock must not be poisoned")
            .clone();
        Box::pin(std::future::ready(pause.map_or(Ok(()), Err)))
    }
}

struct Fixture {
    coordinator: Arc<CheckoutCoordinator>,
    reconciler: Arc<ScriptedReconciler>,
    starts: mpsc::UnboundedReceiver<()>,
    scan_permits: Arc<Semaphore>,
}

impl Fixture {
    async fn new(outcomes: impl IntoIterator<Item = Outcome>) -> Self {
        Self::with_gate(outcomes, None).await
    }

    async fn with_gate(
        outcomes: impl IntoIterator<Item = Outcome>,
        gate: Option<Arc<InitialIndexGate>>,
    ) -> Self {
        let (started, starts) = mpsc::unbounded_channel();
        let reconciler = Arc::new(ScriptedReconciler {
            outcomes: Mutex::new(outcomes.into_iter().collect()),
            starts: started,
            count: AtomicUsize::new(0),
            targets: Mutex::new(Vec::new()),
            evidence: Mutex::new(BindingEvidence {
                login: Some(1),
                cached: Some("codebase".to_string()),
            }),
            posts: Mutex::new(Vec::new()),
            pause: Mutex::new(None),
        });
        let client = Client::for_test("codebase", None);
        let (_sender, batches) = mpsc::channel(4);
        let scan_permits = Arc::new(Semaphore::new(2));
        let (coordinator, task) = CheckoutCoordinator::new(CoordinatorSetup {
            key: CheckoutKey::for_client(&client, PathBuf::from("/semctl-retry-test-checkout"))
                .await,
            client,
            resync_secs: Some(0),
            watch: Err("no watcher in tests".to_string()),
            batches,
            overflow: Arc::new(AtomicBool::new(false)),
            gate,
            reconciler: reconciler.clone(),
            scan_permits: scan_permits.clone(),
            limits: SyncLimits::new(Arc::new(Semaphore::new(2))),
        });
        task.spawn();
        Self {
            coordinator,
            reconciler,
            starts,
            scan_permits,
        }
    }

    async fn assert_start(&mut self) {
        tokio::task::yield_now().await;
        self.starts.try_recv().expect("a reconcile must start now");
    }

    async fn assert_no_start(&mut self) {
        tokio::task::yield_now().await;
        assert!(
            self.starts.try_recv().is_err(),
            "no reconcile may start yet"
        );
    }

    async fn assert_retry(&self, seconds: Option<u64>) {
        tokio::task::yield_now().await;
        assert_eq!(self.coordinator.status().await.retry_after_secs, seconds);
    }
}

#[tokio::test(start_paused = true)]
async fn automatic_failures_coalesce_bursts_and_retry_with_bounded_backoff() {
    let mut fixture = Fixture::new(std::iter::repeat_n(Outcome::Failure, 7)).await;
    fixture.coordinator.trigger(Trigger::Startup);
    fixture.assert_start().await;

    for delay in [5, 10, 20, 40, 60, 60] {
        fixture.assert_retry(Some(delay)).await;
        for _ in 0..100 {
            fixture.coordinator.trigger(Trigger::Watch);
        }
        fixture.assert_no_start().await;
        tokio::time::advance(Duration::from_secs(delay - 1)).await;
        fixture.assert_no_start().await;
        tokio::time::advance(Duration::from_secs(1)).await;
        fixture.assert_start().await;
    }

    assert_eq!(fixture.reconciler.count.load(Ordering::Acquire), 7);
}

#[tokio::test(start_paused = true)]
async fn a_failed_startup_retries_without_a_periodic_timer_or_new_events() {
    let mut fixture = Fixture::new([Outcome::Failure, Outcome::Complete]).await;
    fixture.coordinator.trigger(Trigger::Startup);
    fixture.assert_start().await;
    fixture.assert_retry(Some(5)).await;

    tokio::time::advance(Duration::from_secs(4)).await;
    fixture.assert_no_start().await;
    tokio::time::advance(Duration::from_secs(1)).await;
    fixture.assert_start().await;
    fixture.assert_retry(None).await;
}

#[tokio::test(start_paused = true)]
async fn an_explicit_request_bypasses_cooldown_even_when_the_trigger_queue_is_full() {
    let mut fixture = Fixture::new([Outcome::Failure, Outcome::Failure]).await;
    fixture.coordinator.trigger(Trigger::Watch);
    fixture.assert_start().await;
    fixture.assert_retry(Some(5)).await;
    for _ in 0..TRIGGER_CAPACITY {
        fixture.coordinator.trigger(Trigger::Watch);
    }
    fixture.coordinator.trigger(Trigger::Explicit);

    fixture.assert_start().await;
    fixture.assert_retry(Some(10)).await;
    fixture.assert_no_start().await;
}

#[tokio::test(start_paused = true)]
async fn a_complete_retry_resets_the_delay_for_the_next_failure() {
    let mut fixture = Fixture::new([
        Outcome::Failure,
        Outcome::Failure,
        Outcome::Complete,
        Outcome::Failure,
        Outcome::Complete,
    ])
    .await;
    fixture.coordinator.trigger(Trigger::Watch);
    fixture.assert_start().await;
    tokio::time::advance(Duration::from_secs(5)).await;
    fixture.assert_start().await;
    fixture.assert_retry(Some(10)).await;
    tokio::time::advance(Duration::from_secs(10)).await;
    fixture.assert_start().await;
    fixture.assert_retry(None).await;
    assert!(fixture.coordinator.status().await.last_error.is_none());
    tokio::time::advance(Duration::from_secs(60)).await;
    fixture.assert_no_start().await;

    fixture.coordinator.trigger(Trigger::Watch);
    fixture.assert_start().await;
    fixture.assert_retry(Some(5)).await;
    tokio::time::advance(Duration::from_secs(5)).await;
    fixture.assert_start().await;
    fixture.assert_retry(None).await;
}

#[tokio::test(start_paused = true)]
async fn a_partial_upload_retains_work_and_retries_after_the_cooldown() {
    let mut fixture = Fixture::new([Outcome::Partial, Outcome::Complete]).await;
    fixture.coordinator.trigger(Trigger::Watch);
    fixture.assert_start().await;
    fixture.assert_retry(Some(5)).await;
    let status = fixture.coordinator.status().await;
    assert!(status.last_error.is_some());
    assert!(status.to_string().contains("retry in 5s"));
    let encoded = serde_json::to_value(&status).expect("encode retry status");
    assert_eq!(encoded["retry_after_secs"], 5);

    tokio::time::advance(Duration::from_secs(5)).await;
    fixture.assert_start().await;
    fixture.assert_retry(None).await;
    assert!(fixture.coordinator.status().await.last_error.is_none());
}

#[tokio::test(start_paused = true)]
async fn renewing_a_failed_first_index_bypasses_the_existing_cooldown() {
    let gate = Arc::new(InitialIndexGate::pending());
    gate.register_codebase("codebase".to_string()).await;
    let mut fixture =
        Fixture::with_gate([Outcome::Failure, Outcome::Complete], Some(gate.clone())).await;
    fixture.coordinator.trigger(Trigger::Startup);
    fixture.assert_start().await;
    fixture.assert_retry(Some(5)).await;
    tokio::task::yield_now().await;
    assert!(matches!(gate.outcome().await, Some(Err(_))));

    let renewed = fixture.coordinator.renew_first_index_gate().await;
    renewed.register_codebase("codebase".to_string()).await;
    fixture.assert_start().await;
    fixture.assert_retry(None).await;
    assert!(!Arc::ptr_eq(&gate, &renewed));
}

#[tokio::test(start_paused = true)]
async fn a_cooldown_holds_no_scan_permit_or_strong_coordinator_handle() {
    let mut fixture = Fixture::new([Outcome::Failure]).await;
    fixture.coordinator.trigger(Trigger::Watch);
    fixture.assert_start().await;
    fixture.assert_retry(Some(5)).await;
    assert_eq!(fixture.scan_permits.available_permits(), 2);
    let weak = Arc::downgrade(&fixture.coordinator);

    drop(fixture.coordinator);
    tokio::task::yield_now().await;

    assert!(weak.upgrade().is_none());
    tokio::time::advance(Duration::from_secs(60)).await;
    assert!(fixture.starts.try_recv().is_err());
    assert_eq!(fixture.reconciler.count.load(Ordering::Acquire), 1);
}

#[tokio::test(start_paused = true)]
async fn cancelling_during_a_cooldown_stops_the_retry() {
    let mut fixture = Fixture::new([Outcome::Failure]).await;
    fixture.coordinator.trigger(Trigger::Watch);
    fixture.assert_start().await;
    fixture.assert_retry(Some(5)).await;

    fixture.coordinator.cancel();
    tokio::time::advance(Duration::from_secs(60)).await;

    fixture.assert_no_start().await;
    assert_eq!(fixture.reconciler.count.load(Ordering::Acquire), 1);
}

#[tokio::test(start_paused = true)]
async fn a_transient_503_still_retries_with_backoff() {
    let mut fixture = Fixture::new([
        Outcome::Unavailable,
        Outcome::Unavailable,
        Outcome::Complete,
    ])
    .await;
    fixture.coordinator.trigger(Trigger::Startup);
    fixture.assert_start().await;
    fixture.assert_retry(Some(5)).await;
    assert!(fixture.coordinator.status().await.refusal.is_none());

    tokio::time::advance(Duration::from_secs(5)).await;
    fixture.assert_start().await;
    fixture.assert_retry(Some(10)).await;
    tokio::time::advance(Duration::from_secs(10)).await;
    fixture.assert_start().await;
    fixture.assert_retry(None).await;
}

/// The reported defect: a sync into a codebase that the server refused for the
/// signed-in account repeated every few seconds, forever.
#[tokio::test(start_paused = true)]
async fn a_refused_sync_is_not_retried_by_timers_edits_or_requests() {
    let mut fixture = Fixture::new([Outcome::Refused]).await;
    fixture.coordinator.trigger(Trigger::Startup);
    fixture.assert_start().await;
    fixture.assert_retry(None).await;
    let status = fixture.coordinator.status().await;
    assert_eq!(status.refusal, Some(refusal()));
    assert!(
        status.to_string().contains("next: Run `semctl index`."),
        "{status}"
    );

    for _ in 0..30 {
        fixture.coordinator.trigger(Trigger::Watch);
        fixture.coordinator.trigger(Trigger::Explicit);
        tokio::time::advance(Duration::from_secs(10)).await;
        fixture.assert_no_start().await;
    }
    assert_eq!(fixture.reconciler.count.load(Ordering::Acquire), 1);
}

/// A new login can belong to another account, so a refused checkout resolves
/// its binding again after one, without an edit or a request.
#[tokio::test(start_paused = true)]
async fn a_refused_checkout_resolves_its_binding_again_after_a_new_login() {
    let mut fixture = Fixture::new([Outcome::Refused, Outcome::Complete]).await;
    fixture.coordinator.trigger(Trigger::Startup);
    fixture.assert_start().await;
    tokio::time::advance(Duration::from_secs(30)).await;
    fixture.assert_no_start().await;

    fixture.reconciler.set_login(2);
    tokio::time::advance(Duration::from_secs(10)).await;
    fixture.assert_start().await;
    fixture.assert_retry(None).await;
    assert!(fixture.coordinator.status().await.refusal.is_none());
    assert_eq!(
        fixture.reconciler.targets(),
        [
            SyncTarget::Bound("codebase".to_string()),
            SyncTarget::Rebind("codebase".to_string()),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_new_login_resolves_the_binding_again_before_the_next_sync() {
    let mut fixture = Fixture::new([Outcome::Complete, Outcome::Complete, Outcome::Complete]).await;
    fixture.coordinator.trigger(Trigger::Startup);
    fixture.assert_start().await;
    fixture.reconciler.set_login(2);
    fixture.coordinator.trigger(Trigger::Explicit);
    fixture.assert_start().await;
    fixture.coordinator.trigger(Trigger::Explicit);
    fixture.assert_start().await;

    assert_eq!(
        fixture.reconciler.targets(),
        [
            SyncTarget::Bound("codebase".to_string()),
            SyncTarget::Rebind("codebase".to_string()),
            SyncTarget::Bound("codebase".to_string()),
        ]
    );
}

/// `index_codebase` on a refused checkout is the user's explicit request, so
/// its first index runs at once, into the codebase it registered.
#[tokio::test(start_paused = true)]
async fn a_new_first_index_runs_a_refused_checkout() {
    let mut fixture = Fixture::new([Outcome::Refused, Outcome::Complete]).await;
    fixture.coordinator.trigger(Trigger::Startup);
    fixture.assert_start().await;

    let gate = fixture.coordinator.renew_first_index_gate().await;
    gate.register_codebase("registered".to_string()).await;
    fixture.assert_start().await;

    assert_eq!(
        fixture.reconciler.targets().last(),
        Some(&SyncTarget::Bound("registered".to_string()))
    );
    assert!(fixture.coordinator.status().await.refusal.is_none());
}

/// The incident: a process of an older semctl version kept syncing after a
/// newer version took over. A paused process sends nothing, whatever asks it,
/// and syncs again by itself once the owner rules admit it. Its first run
/// after the pause sends the manifest even without a change, because the
/// other version may have changed what the server holds.
#[tokio::test(start_paused = true)]
async fn a_paused_process_sends_nothing_and_resumes_when_it_owns_sync_again() {
    let mut fixture = Fixture::new([Outcome::Complete]).await;
    let pause = SyncPause {
        reason: "semctl 0.5.0 owns local sync for this configuration.".to_string(),
        next: "Restart the agent session.".to_string(),
    };
    fixture.reconciler.set_pause(Some(pause.clone()));
    fixture.coordinator.trigger(Trigger::Startup);
    fixture.assert_no_start().await;
    let status = fixture.coordinator.status().await;
    assert_eq!(status.paused, Some(pause));
    assert!(
        status
            .to_string()
            .contains("next: Restart the agent session."),
        "{status}"
    );

    for _ in 0..6 {
        fixture.coordinator.trigger(Trigger::Watch);
        fixture.coordinator.trigger(Trigger::Explicit);
        tokio::time::advance(Duration::from_secs(10)).await;
        fixture.assert_no_start().await;
    }

    fixture.reconciler.set_pause(None);
    tokio::time::advance(Duration::from_secs(10)).await;
    fixture.assert_start().await;
    assert_eq!(fixture.coordinator.status().await.paused, None);
    assert_eq!(fixture.reconciler.posts(), [ManifestPost::Always]);
}

#[test]
fn only_an_automatic_run_into_a_bound_codebase_may_skip_an_accepted_manifest() {
    let bound = SyncTarget::Bound("codebase".to_string());
    let rebind = SyncTarget::Rebind("codebase".to_string());
    for (trigger, target, resumed, expected) in [
        (Trigger::Watch, &bound, false, ManifestPost::WhenChanged),
        (Trigger::Periodic, &bound, false, ManifestPost::WhenChanged),
        (Trigger::Startup, &bound, false, ManifestPost::Always),
        (Trigger::Explicit, &bound, false, ManifestPost::Always),
        (Trigger::Watch, &rebind, false, ManifestPost::Always),
        (
            Trigger::Watch,
            &SyncTarget::Register,
            false,
            ManifestPost::Always,
        ),
        (Trigger::Periodic, &bound, true, ManifestPost::Always),
    ] {
        assert_eq!(
            manifest_post(trigger, target, resumed),
            expected,
            "{trigger:?} {target:?} resumed {resumed}"
        );
    }
}
