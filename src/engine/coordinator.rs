//! One checkout's reconcile loop.
//!
//! A coordinator owns everything about keeping one working copy in sync: its
//! content cache, its watch registration, its last job, its first-index gate,
//! and one task that runs reconciles. Sessions do not own any of that. They
//! hold a lease, and the coordinator behaves the same whether one session or a
//! thousand are attached.
//!
//! Every trigger goes through one bounded channel into that one task. The task
//! drains the channel before each run, so a burst of triggers becomes one
//! reconcile, and a trigger that arrives during a run becomes exactly one
//! follow-up reconcile.
//!
//! Ownership and cancellation:
//!
//! - The task holds a [`std::sync::Weak`] handle to the coordinator. When the
//!   registry drops the last strong handle, the trigger senders go with it, the
//!   task's next receive ends, and the task returns. The task can therefore
//!   never keep its own coordinator alive.
//! - [`CheckoutCoordinator::cancel`] is the explicit path, in this order: abort
//!   the task, then release the watch registration, then let the last handle
//!   drop the client. A reconcile that is already running finishes its current
//!   filesystem operation and then observes cancellation through
//!   [`crate::sync::blocking`], which keeps every lock the operation holds
//!   until it exits.
//!
//! Lock order inside a coordinator is: watch state, gate, codebase id, last
//! job, run state. No call holds two of them across an await except
//! [`CheckoutCoordinator::renew_first_index_gate`], which holds the gate slot
//! while it reads that gate's own state.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Notify, Semaphore, mpsc};
use tokio::task::JoinHandle;
use tokio::time::{Interval, MissedTickBehavior, interval_at};
use tracing::{debug, info, warn};

use super::registry::CheckoutKey;
use super::scheduler;
use super::watch_hub::{WatchBatch, WatchRegistration};
use crate::client::Client;
use crate::mcp::freshness::ServerFreshness;
use crate::mcp::readiness::InitialIndexGate;
use crate::sync::{
    LastJob, ManifestPost, SyncCache, SyncLimits, SyncOutcome, SyncPause, SyncProgress, SyncTarget,
};

mod binding;
mod embedding;
mod progress;
mod reconcile_loop;
mod reconciler;
mod relevance;
mod settle;
mod status;

use binding::{Admission, BindingState};
pub(crate) use binding::{BindingEvidence, ReconcileError};

#[cfg(test)]
pub(crate) use embedding::initial_job_result;
use embedding::wait_for_embedding_job;
pub(crate) use embedding::{EmbeddingState, JobObserver};
pub(crate) use progress::ProgressSlot;
use reconcile_loop::{ReconcileLoop, RunResult};
#[cfg(test)]
pub(crate) use reconciler::{EvidenceRead, IdleReconciler, JobAwaited, OwnershipRead, Reconciled};
pub(crate) use reconciler::{ReconcileRun, Reconciler, SyncReconciler};
#[cfg(test)]
use relevance::is_interesting;
use relevance::{refresh_external_watches, relevance};
use settle::RunTickets;
pub(crate) use status::CoordinatorStatus;

/// Reasons a reconcile can be due, before any coalescing.
const TRIGGER_CAPACITY: usize = 64;

/// Interval for the periodic re-sync when no watcher is available. A session
/// overrides it with `SEMCTX_MCP_RESYNC_SECS`, which reaches the coordinator as
/// `resync_secs`; `0` disables the timer. Watch events, explicit triggers, and
/// failure retries remain active.
const DEFAULT_RESYNC_SECS: u64 = 60;

/// An active watcher reports real edits within the debounce window, so the
/// periodic re-sync is only a backstop against events the platform dropped.
/// Running it five times less often is what makes 1,000 watched checkouts
/// affordable.
const WATCHED_RESYNC_MULTIPLIER: u64 = 5;

/// How often owned embedding observers poll the server.
const JOB_POLL_EVERY: Duration = Duration::from_millis(500);

/// Why a reconcile is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Trigger {
    /// The coordinator was just created.
    Startup,
    /// The watcher reported a relevant change.
    Watch,
    /// The periodic backstop fired.
    Periodic,
    /// A tool asked for a sync.
    Explicit,
}

impl Trigger {
    fn bypasses_cooldown(self) -> bool {
        matches!(self, Self::Startup | Self::Explicit)
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Startup => "startup",
            Self::Watch => "watch",
            Self::Periodic => "periodic",
            Self::Explicit => "explicit",
        }
    }
}

/// Whether this checkout has a realtime watcher.
///
/// The daemon status line carries this value, so it is also a wire type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WatcherState {
    Active,
    /// No watcher, and why. The periodic re-sync runs at its short interval.
    Unavailable(String),
}

/// The watch registration, or the reason there is none.
enum Watch {
    Active(WatchRegistration),
    Unavailable(String),
}

/// What the last reconcile did.
#[derive(Default)]
struct RunState {
    retry_at: Option<tokio::time::Instant>,
    last_outcome: Option<String>,
    last_error: Option<String>,
    /// The login the binding was confirmed under, and a refusal that stops
    /// automatic syncs.
    binding: BindingState,
    /// Why this process does not sync now: another semctl version owns local
    /// sync, or this executable was replaced.
    paused: Option<SyncPause>,
}

/// Everything one coordinator needs to exist. The registry fills it; the watch
/// registration is already decided, because registering is blocking work that
/// must not happen under the registry's lock.
pub(crate) struct CoordinatorSetup {
    pub(crate) key: CheckoutKey,
    pub(crate) client: Client,
    pub(crate) resync_secs: Option<u64>,
    pub(crate) watch: Result<WatchRegistration, String>,
    pub(crate) batches: mpsc::Receiver<WatchBatch>,
    pub(crate) overflow: Arc<AtomicBool>,
    pub(crate) gate: Option<Arc<InitialIndexGate>>,
    pub(crate) reconciler: Arc<dyn Reconciler>,
    pub(crate) scan_permits: Arc<Semaphore>,
    pub(crate) limits: SyncLimits,
}

/// One checkout's owner.
pub(crate) struct CheckoutCoordinator {
    key: CheckoutKey,
    root: PathBuf,
    /// The attached client. Its codebase selection is applied per run from
    /// `codebase_id`, which the server can move.
    client: Client,
    /// The codebase this checkout is filed under. It starts as whatever the
    /// attached client named, and every successful reconcile confirms it: the
    /// server can move a checkout to another codebase.
    codebase_id: Mutex<Option<String>>,
    cache: Arc<Mutex<SyncCache>>,
    last_job: Mutex<Option<LastJob>>,
    /// Cached terminal server freshness of the last completed sync job, keyed
    /// by job id so repeated calls across sessions make no extra status query.
    freshness: Mutex<Option<(String, ServerFreshness)>>,
    gate: Mutex<Option<Arc<InitialIndexGate>>>,
    watch: StdMutex<Watch>,
    triggers: mpsc::Sender<Trigger>,
    /// Set when a trigger or a watch batch was dropped. The next run is then
    /// unconditional, because what was dropped cannot be judged.
    overflow: Arc<AtomicBool>,
    /// A full queue must not lose an explicit request's cooldown bypass.
    immediate_overflow: Arc<AtomicBool>,
    /// Wake the loop if a full queue is drained before overflow is recorded.
    overflow_ready: Arc<Notify>,
    run: Mutex<RunState>,
    /// The latest milestone of the reconcile that is running.
    progress: Arc<ProgressSlot>,
    tickets: RunTickets,
    leases: AtomicUsize,
    /// When the lease count last reached zero, for the registry's sweeper.
    released_at: StdMutex<Option<Instant>>,
    task: StdMutex<Option<JoinHandle<()>>>,
    /// The detached poll that finishes a first-index gate.
    gate_task: StdMutex<Option<JoinHandle<()>>>,
    /// The latest later-job observer. Superseding work cancels this task.
    job_task: StdMutex<Option<JoinHandle<()>>>,
    resync_secs: Option<u64>,
}

impl CheckoutCoordinator {
    /// Build a coordinator and the task that will serve it.
    ///
    /// The task is returned unstarted so the caller can queue triggers first.
    /// That also keeps creation free of "half-started" states: either the
    /// caller publishes the coordinator and starts the task, or it drops both.
    pub(crate) fn new(setup: CoordinatorSetup) -> (Arc<Self>, CoordinatorTask) {
        let (triggers, trigger_receiver) = mpsc::channel(TRIGGER_CAPACITY);
        let root = setup.key.root().to_path_buf();
        let watch = match setup.watch {
            Ok(registration) => Watch::Active(registration),
            Err(reason) => {
                warn!(root = %root.display(), %reason, "no realtime watch; using the short periodic re-sync");
                Watch::Unavailable(reason)
            }
        };
        let progress = Arc::new(ProgressSlot::new());
        if let Some(gate) = &setup.gate {
            gate.observe_status(&progress);
        }
        let coordinator = Arc::new(Self {
            key: setup.key,
            root,
            // The codebase the attached client already names. A first index
            // has none yet: its caller registers one through the gate.
            codebase_id: Mutex::new(setup.client.codebase_raw().map(str::to_string)),
            client: setup.client,
            cache: Arc::new(Mutex::new(SyncCache::default())),
            last_job: Mutex::new(None),
            freshness: Mutex::new(None),
            gate: Mutex::new(setup.gate),
            watch: StdMutex::new(watch),
            triggers,
            overflow: setup.overflow,
            immediate_overflow: Arc::new(AtomicBool::new(false)),
            overflow_ready: Arc::new(Notify::new()),
            run: Mutex::new(RunState::default()),
            progress,
            tickets: RunTickets::new(),
            leases: AtomicUsize::new(0),
            released_at: StdMutex::new(None),
            task: StdMutex::new(None),
            gate_task: StdMutex::new(None),
            job_task: StdMutex::new(None),
            resync_secs: setup.resync_secs,
        });
        let task = CoordinatorTask {
            coordinator: coordinator.clone(),
            triggers: trigger_receiver,
            batches: setup.batches,
            reconciler: setup.reconciler,
            scan_permits: setup.scan_permits,
            limits: setup.limits,
        };
        (coordinator, task)
    }

    pub(crate) fn key(&self) -> &CheckoutKey {
        &self.key
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// The indexable files of the last scan named `file_name`. See
    /// [`SyncCache::indexable_named`]. A reconcile in progress holds the
    /// cache, so the answer is `None` instead of a wait.
    pub(crate) fn indexable_named(&self, file_name: &str, limit: usize) -> Option<Vec<String>> {
        self.cache
            .try_lock()
            .ok()?
            .indexable_named(file_name, limit)
    }

    /// The codebase this checkout is filed under.
    pub(crate) async fn codebase_id(&self) -> Option<String> {
        self.codebase_id.lock().await.clone()
    }

    /// Cached server freshness for `job_id`, when this coordinator already
    /// recorded a terminal state for that job.
    pub(crate) async fn cached_freshness(&self, job_id: &str) -> Option<ServerFreshness> {
        let guard = self.freshness.lock().await;
        guard
            .as_ref()
            .filter(|(id, _)| id == job_id)
            .map(|(_, freshness)| freshness.clone())
    }

    /// Record a terminal server freshness state for `job_id`.
    pub(crate) async fn cache_freshness(&self, job_id: String, freshness: ServerFreshness) {
        *self.freshness.lock().await = Some((job_id, freshness));
    }

    /// Record a job without running a reconcile, for tests that check how a
    /// recorded job is reported.
    #[cfg(test)]
    pub(crate) async fn set_last_job(&self, job_id: &str) {
        *self.last_job.lock().await = Some(LastJob {
            job_id: job_id.to_string(),
        });
    }

    /// Ask for a reconcile.
    ///
    /// Never waits and never fails. A full queue already holds more reasons to
    /// run than one run can consume, so the trigger is folded into the
    /// overflow flag instead of blocking the caller.
    pub(crate) fn trigger(&self, trigger: Trigger) {
        if self.triggers.try_send(trigger).is_err() {
            self.overflow.store(true, Ordering::Release);
            if trigger.bypasses_cooldown() {
                self.immediate_overflow.store(true, Ordering::Release);
            }
            self.overflow_ready.notify_one();
        }
        self.progress.notify_status();
    }

    /// The gate an `index_codebase` caller waits on.
    ///
    /// A pending or successful gate is returned unchanged, so two callers share
    /// one first index. A failed gate is replaced with a fresh pending one and
    /// a startup run is queued: a first index that failed must be retryable,
    /// and the failure must not be inherited by the next caller.
    pub(crate) async fn renew_first_index_gate(&self) -> Arc<InitialIndexGate> {
        let mut slot = self.gate.lock().await;
        if let Some(gate) = slot.as_ref()
            && !matches!(gate.outcome().await, Some(Err(_)))
        {
            return gate.clone();
        }
        let gate = Arc::new(InitialIndexGate::pending());
        gate.observe_status(&self.progress);
        *slot = Some(gate.clone());
        drop(slot);
        self.progress.notify_status();
        self.trigger(Trigger::Startup);
        gate
    }

    /// The gate of a first index in progress, completed, or failed here.
    pub(crate) async fn gate(&self) -> Option<Arc<InitialIndexGate>> {
        self.gate.lock().await.clone()
    }

    pub(crate) fn subscribe_status(&self) -> tokio::sync::watch::Receiver<Option<SyncProgress>> {
        self.progress.subscribe()
    }

    pub(crate) fn watcher_state(&self) -> WatcherState {
        match &*lock(&self.watch) {
            Watch::Active(_) => WatcherState::Active,
            Watch::Unavailable(reason) => WatcherState::Unavailable(reason.clone()),
        }
    }

    /// Everything a status caller needs. Each field is read on its own, so this
    /// call holds no two coordinator locks at once.
    pub(crate) async fn status(&self) -> CoordinatorStatus {
        let codebase_id = self.codebase_id.lock().await.clone();
        let last_job_id = self
            .last_job
            .lock()
            .await
            .as_ref()
            .map(|job| job.job_id.clone());
        let first_index = if let Some(gate) = self.gate().await {
            Some(gate.phase(last_job_id.as_deref()).await)
        } else {
            None
        };
        let run = self.run.lock().await;
        CoordinatorStatus {
            root: self.root.clone(),
            codebase_id,
            leases: self.leases.load(Ordering::Acquire),
            watcher: self.watcher_state(),
            last_job_id,
            running: self.progress.running(),
            first_index,
            sync_progress: self.progress.latest(),
            embedding: self.progress.embedding(),
            pending_triggers: self.triggers.max_capacity() - self.triggers.capacity(),
            trigger_overflow: self.overflow.load(Ordering::Acquire),
            last_outcome: run.last_outcome.clone(),
            last_error: run.last_error.clone(),
            retry_after_secs: run.retry_at.map(|deadline| {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0)
            }),
            refusal: run.binding.refusal().cloned(),
            paused: run.paused.clone(),
        }
    }

    /// Take one lease. Only [`super::registry::CoordinatorLease`] calls this.
    pub(super) fn hold_lease(&self) {
        self.leases.fetch_add(1, Ordering::AcqRel);
        self.progress.notify_status();
    }

    /// Release one lease and record when the last one went.
    pub(super) fn release_lease(&self) {
        if self.leases.fetch_sub(1, Ordering::AcqRel) == 1 {
            *lock(&self.released_at) = Some(Instant::now());
        }
        self.progress.notify_status();
    }

    /// Whether no session has held this coordinator for at least `grace`.
    ///
    /// A coordinator that was never released is never idle, which covers the
    /// window between creation and the first lease.
    pub(super) fn idle_for(&self, grace: Duration) -> bool {
        self.leases.load(Ordering::Acquire) == 0
            && lock(&self.released_at).is_some_and(|released| released.elapsed() >= grace)
    }

    /// Stop this coordinator, in the documented order.
    ///
    /// A reconcile that is running finishes its current filesystem operation
    /// and then observes cancellation; it cannot be interrupted between
    /// acquiring a lock and releasing it.
    pub(super) fn cancel(&self) {
        // 1. The loop. Aborting stops further runs and cancels the reconcile
        //    the loop is awaiting.
        abort(&self.task);
        // A first-index poll belongs to a caller that holds a lease, so a
        // cancelled coordinator has no gate waiter left to orphan.
        abort(&self.gate_task);
        abort(&self.job_task);
        // 2. The watch registration, so no event can reach a dead loop.
        let released = std::mem::replace(
            &mut *lock(&self.watch),
            Watch::Unavailable("coordinator cancelled".to_string()),
        );
        if let Watch::Active(registration) = released {
            release_watch(registration);
        }
        // 3. The client goes with the last handle to this coordinator.
        self.progress.notify_status();
        debug!(root = %self.root.display(), "coordinator cancelled");
    }

    /// The periodic backstop, or `None` when the session disabled it.
    fn periodic_timer(&self) -> Option<Interval> {
        let secs = self.resync_secs.unwrap_or(DEFAULT_RESYNC_SECS);
        if secs == 0 {
            info!("periodic re-sync disabled (SEMCTX_MCP_RESYNC_SECS=0)");
            return None;
        }
        let multiplier = match self.watcher_state() {
            WatcherState::Active => WATCHED_RESYNC_MULTIPLIER,
            WatcherState::Unavailable(_) => 1,
        };
        let period = Duration::from_secs(secs.saturating_mul(multiplier));
        // The interval comes from a session, so it is external data. An
        // interval that cannot name an instant disables the backstop rather
        // than ending this loop with an arithmetic overflow; the session's
        // startup run and its explicit triggers still reconcile.
        let Some(first) = period
            .checked_add(jitter(&self.root, period))
            .and_then(|offset| Instant::now().checked_add(offset))
        else {
            warn!(
                secs = period.as_secs(),
                "periodic re-sync interval is out of range; the periodic re-sync is disabled"
            );
            return None;
        };
        info!(secs = period.as_secs(), "periodic re-sync enabled");
        let mut timer = interval_at(tokio::time::Instant::from_std(first), period);
        timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Some(timer)
    }

    /// The client for one reconcile: the attached client, bound to the codebase
    /// this checkout is currently filed under.
    async fn request_client(&self) -> Client {
        match self.codebase_id.lock().await.clone() {
            Some(id) => self.client.clone().with_codebase(id),
            None => self.client.clone(),
        }
    }

    /// The codebase to reconcile into, or `None` when there is nothing to
    /// reconcile into yet.
    ///
    /// A first index has no codebase until its caller registers one. Waiting
    /// for that registration is what keeps the coordinator from racing the
    /// caller into a second codebase for the same checkout.
    async fn await_codebase(&self, gate: Option<&Arc<InitialIndexGate>>) -> bool {
        let Some(gate) = gate else {
            // No first index is in progress. `sync` resolves or registers the
            // codebase itself, which is the `semctl index` contract.
            return true;
        };
        // A present gate is always awaited, and its codebase wins over the one
        // this coordinator holds. A checkout is re-indexed into a new codebase
        // when the server deleted the old one, and the gate carries that new
        // id; reconciling into the stored id would upload into a codebase that
        // no longer exists.
        if let Some(id) = gate.registered_codebase().await {
            *self.codebase_id.lock().await = Some(id);
            return true;
        }
        // The caller finished the gate before it named a codebase. A codebase
        // this coordinator already holds still names something to reconcile
        // into; with none there is nothing to sync into, and registering one
        // here would index a checkout nobody asked to index.
        let stored = self.codebase_id.lock().await.clone();
        if stored.is_none() {
            debug!(root = %self.root.display(), "first index ended before it named a codebase");
        }
        stored.is_some()
    }

    /// The local facts that this checkout's binding depends on.
    async fn binding_evidence(&self, reconciler: &Arc<dyn Reconciler>) -> BindingEvidence {
        reconciler
            .binding_evidence(self.root.clone(), self.key.uses_stored_login())
            .await
    }

    /// Apply the sync owner rules before a run (see [`crate::sync::SyncOwner`]).
    ///
    /// `None` means that this process does not sync now. The reason is kept
    /// for status, and a first index that waits for this run fails with it,
    /// so its caller does not wait for a run that cannot come. `Some(true)`
    /// means that this run ends a pause: another version may have changed
    /// what the server holds meanwhile.
    async fn admit_owner(&self, reconciler: &Arc<dyn Reconciler>) -> Option<bool> {
        let ownership = reconciler.ownership().await;
        let mut state = self.run.lock().await;
        match ownership {
            Ok(()) => {
                let resumed = state.paused.take().is_some();
                if resumed {
                    info!(root = %self.root.display(), "this semctl owns local sync again; automatic sync resumes");
                }
                Some(resumed)
            }
            Err(pause) => {
                if state.paused.as_ref() != Some(&pause) {
                    warn!(
                        root = %self.root.display(),
                        reason = %pause.reason,
                        next = %pause.next,
                        "automatic sync paused; this process keeps serving its sessions",
                    );
                }
                state.paused = Some(pause.clone());
                drop(state);
                if let Some(gate) = self.gate().await {
                    gate.finish(Err(format!("local sync paused: {pause}")))
                        .await;
                }
                None
            }
        }
    }

    /// One reconcile, from admission to recorded result.
    async fn run_once(
        self: &Arc<Self>,
        trigger: Trigger,
        reconciler: &Arc<dyn Reconciler>,
        scan_permits: &Arc<Semaphore>,
        limits: &SyncLimits,
    ) -> RunResult {
        let Some(resumed) = self.admit_owner(reconciler).await else {
            return RunResult::Paused;
        };
        let evidence = self.binding_evidence(reconciler).await;
        let admission = self.run.lock().await.binding.admit(trigger, &evidence);
        let Admission::Run { resume } = admission else {
            return RunResult::Skipped;
        };
        let gate = self.gate().await;
        if !self.await_codebase(gate.as_ref()).await {
            return RunResult::Done;
        }
        let codebase = self.codebase_id.lock().await.clone();
        let client = self.request_client().await;
        let target = {
            let mut state = self.run.lock().await;
            state.retry_at = None;
            state.binding.target(codebase, &evidence, resume)
        };
        let post = manifest_post(trigger, &target, resumed);
        // Clearing follows recording, so observers cannot see an old success
        // between a failed upload's last milestone and its error.
        let progress = self.progress.scope();
        // The permit bounds concurrent scans across every checkout in the
        // process. It is held for the whole reconcile, including its uploads,
        // because the scan's retained content is what the bound protects.
        let permit = scheduler::permit(scan_permits).await;
        let result = reconciler
            .reconcile(ReconcileRun {
                client: client.clone(),
                root: self.root.clone(),
                target,
                post,
                cache: self.cache.clone(),
                limits: limits.clone(),
                progress: self.progress.clone(),
            })
            .await;
        drop(permit);
        let meaningful_job = self.record(trigger, &result, &evidence).await;
        if let Err(ReconcileError::Refused(refusal)) = &result {
            // Read after the run: the sync dropped the refused codebase from
            // the cache, and that change must not count as new evidence.
            let evidence = self.binding_evidence(reconciler).await;
            self.run
                .lock()
                .await
                .binding
                .refuse(refusal.clone(), evidence);
        }
        let gate_claimed = match &gate {
            Some(gate) if gate.outcome().await.is_none() => gate.claim_poll().await,
            _ => false,
        };
        // Replace old completion evidence before running clears, so a newly
        // uploaded job can never briefly inherit the prior job's green state.
        let observer = meaningful_job
            .as_ref()
            .or_else(|| {
                gate_claimed
                    .then(|| result.as_ref().ok().map(|outcome| &outcome.job_id))
                    .flatten()
            })
            .map(|job| self.progress.observe_job(job.clone()));
        if observer.is_some()
            && let Some(previous) = lock(&self.job_task).take()
        {
            previous.abort();
        }
        drop(progress);
        let run_result = match &result {
            Ok(outcome) if outcome.failed.is_empty() => RunResult::Done,
            Ok(_) | Err(ReconcileError::Transient(_)) => RunResult::Retry,
            Err(ReconcileError::Refused(_)) => RunResult::Refused,
        };
        // Any run can report a first index, because a run only starts once the
        // gate has named its codebase. Keying this on the trigger kind would
        // lose the report whenever another reason won the coalescing race, and
        // the caller would then wait for a result nothing produces. `gate` was
        // read before the run, so a gate installed during a run is reported by
        // the run that gate queued.
        if gate_claimed && let Some(gate) = gate {
            self.finish_gate(
                gate,
                reconciler,
                client,
                result
                    .map(|outcome| outcome.job_id)
                    .map_err(|error| error.report()),
                observer,
            );
        } else if let (Some(job_id), Some(observer)) = (meaningful_job, observer) {
            let reconciler = reconciler.clone();
            let handle = tokio::spawn(async move {
                let result = reconciler.await_job(client, job_id, observer.clone()).await;
                observer.finished(&result);
            });
            if let Some(previous) = lock(&self.job_task).replace(handle) {
                previous.abort();
            }
        }
        let status = self.status().await.to_string();
        debug!(%status, trigger = trigger.as_str(), "reconcile finished");
        run_result
    }

    /// Record what a reconcile did, for status and for the search footer.
    ///
    /// Startup, changed content, a new binding, and local-failure recovery
    /// record a job for observation. A successful no-op retains the last
    /// meaningful job and does not add a server poll.
    async fn record(
        &self,
        trigger: Trigger,
        result: &Result<SyncOutcome, ReconcileError>,
        evidence: &BindingEvidence,
    ) -> Option<String> {
        let binding_changed = match result {
            Ok(outcome) => {
                self.codebase_id.lock().await.as_deref() != Some(outcome.codebase_id.as_str())
            }
            Err(_) => false,
        };
        let mut state = self.run.lock().await;
        match result {
            Ok(outcome) => {
                let changed = outcome.uploaded > 0 || outcome.to_delete > 0;
                let observe = trigger == Trigger::Startup
                    || changed
                    || binding_changed
                    || state.last_error.is_some();
                if trigger == Trigger::Startup {
                    info!(
                        codebase = %outcome.codebase_id,
                        job = %outcome.job_id,
                        uploaded = outcome.uploaded,
                        to_delete = outcome.to_delete,
                        "auto-index queued",
                    );
                } else if changed {
                    info!(
                        uploaded = outcome.uploaded,
                        to_delete = outcome.to_delete,
                        job = %outcome.job_id,
                        trigger = trigger.as_str(),
                        "re-sync pushed changes",
                    );
                } else {
                    debug!(trigger = trigger.as_str(), "re-sync: no changes");
                }
                state.last_outcome = Some(format!(
                    "{} uploaded {} file(s), {} to delete",
                    trigger.as_str(),
                    outcome.uploaded,
                    outcome.to_delete
                ));
                // A partial upload still queued its job, so the run counts. The
                // missing files stay visible until a later sync delivers them.
                state.last_error = outcome.upload_failures();
                state.binding.confirm(evidence);
                if let Some(failures) = &state.last_error {
                    warn!(error = %failures, trigger = trigger.as_str(), "auto-index uploaded part of the sync");
                }
                drop(state);
                *self.codebase_id.lock().await = Some(outcome.codebase_id.clone());
                if observe {
                    *self.last_job.lock().await = Some(LastJob {
                        job_id: outcome.job_id.clone(),
                    });
                    return Some(outcome.job_id.clone());
                }
            }
            Err(ReconcileError::Transient(error)) => {
                let reason = format!("{error:#}");
                warn!(error = %reason, trigger = trigger.as_str(), "auto-index failed; serving existing index");
                state.last_error = Some(reason);
            }
            Err(ReconcileError::Refused(refusal)) => {
                warn!(
                    error = %refusal.reason,
                    next = %refusal.next,
                    trigger = trigger.as_str(),
                    "auto-index refused; automatic sync stopped until the login or the cached codebase changes",
                );
                state.last_error = Some(refusal.reason.clone());
            }
        }
        None
    }

    /// Hand a run's result to the first-index gate, if it is still waiting for
    /// one.
    ///
    /// Detached: embedding can take minutes, and the loop must stay free to
    /// pick up edits made while it runs. The handle is kept so cancellation
    /// stops the poll.
    ///
    /// Exactly one run polls one gate. A second reconcile that starts while
    /// embedding runs sees the same pending gate, and a second poll would both
    /// replace the tracked handle and let the poll that finished last decide
    /// the result. The claim is taken before the task is spawned, so the
    /// handle this call records always belongs to the poll that reports.
    fn finish_gate(
        self: &Arc<Self>,
        gate: Arc<InitialIndexGate>,
        reconciler: &Arc<dyn Reconciler>,
        client: Client,
        job: Result<String, String>,
        observer: Option<JobObserver>,
    ) {
        let reconciler = reconciler.clone();
        let handle = tokio::spawn(async move {
            if gate.outcome().await.is_some() {
                // Its caller already reported a failure of its own.
                return;
            }
            let result = match job {
                Ok(job_id) => {
                    let observer = observer
                        .as_ref()
                        .expect("a successful first-index run owns an observer");
                    let result = reconciler.await_job(client, job_id, observer.clone()).await;
                    observer.finished(&result);
                    result
                }
                Err(reason) => Err(format!("initial scan/upload failed: {reason}")),
            };
            gate.finish(result).await;
        });
        if let Some(previous) = lock(&self.gate_task).replace(handle) {
            previous.abort();
        }
    }
}

impl Drop for CheckoutCoordinator {
    fn drop(&mut self) {
        // Reaching here means the loop's weak handle is dead, so it cannot run
        // again. Abort anyway: it may be parked in a reconcile that would
        // otherwise keep scanning a checkout nothing is serving.
        for slot in [&mut self.task, &mut self.gate_task, &mut self.job_task] {
            if let Some(task) = slot
                .get_mut()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
            {
                task.abort();
            }
        }
    }
}

/// The unstarted reconcile loop of one coordinator.
pub(crate) struct CoordinatorTask {
    coordinator: Arc<CheckoutCoordinator>,
    triggers: mpsc::Receiver<Trigger>,
    batches: mpsc::Receiver<WatchBatch>,
    reconciler: Arc<dyn Reconciler>,
    scan_permits: Arc<Semaphore>,
    limits: SyncLimits,
}

impl CoordinatorTask {
    /// Start the loop and give its handle to the coordinator.
    ///
    /// The loop keeps only a weak handle, so the task cannot keep the
    /// coordinator alive: when the registry releases the last strong handle,
    /// the trigger senders go with it and the loop ends by itself.
    pub(crate) fn spawn(self) {
        let Self {
            coordinator,
            triggers,
            batches,
            reconciler,
            scan_permits,
            limits,
        } = self;
        let loop_state = ReconcileLoop {
            coordinator: Arc::downgrade(&coordinator),
            triggers,
            batches,
            reconciler,
            scan_permits,
            limits,
        };
        let handle = tokio::spawn(loop_state.run());
        *lock(&coordinator.task) = Some(handle);
    }
}

/// Whether a run sends a manifest that the server already accepted.
///
/// Only an automatic run into a confirmed binding may skip it. A first run, a
/// request of a person, a new binding, and the end of a pause send it: each
/// can find the server in another state than the last accepted manifest left.
fn manifest_post(trigger: Trigger, target: &SyncTarget, resumed: bool) -> ManifestPost {
    let automatic = matches!(trigger, Trigger::Watch | Trigger::Periodic);
    if automatic && !resumed && matches!(target, SyncTarget::Bound(_)) {
        ManifestPost::WhenChanged
    } else {
        ManifestPost::Always
    }
}

/// Spread the first tick of 1,000 coordinators across one interval.
///
/// The fraction is a digest of the root, so it needs no random-number source
/// and one checkout always picks the same offset. The caller adds it to a full
/// interval, which also keeps the backstop from re-scanning immediately after
/// the startup run.
fn jitter(root: &Path, interval: Duration) -> Duration {
    let digest = blake3::hash(root.as_os_str().as_encoded_bytes());
    let mut bucket = [0_u8; 8];
    bucket.copy_from_slice(&digest.as_bytes()[..8]);
    let fraction = u128::from(u64::from_le_bytes(bucket) % 1000);
    Duration::from_nanos(u64::try_from(interval.as_nanos() * fraction / 1000).unwrap_or(u64::MAX))
}

/// A poisoned coordinator lock means a previous holder panicked while holding a
/// watch handle, a join handle, or an instant. Recovering keeps the checkout
/// served; refusing would strand it with no way to cancel it.
fn lock<T>(value: &StdMutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Give up a watch registration on the blocking pool.
///
/// Releasing a registration takes the watch hub's mutex, and another
/// registration can hold that mutex while it walks a tree. `cancel` runs on a
/// runtime worker — the registry's idle sweeper and a draining daemon both
/// call it — so dropping the registration there would block a worker for the
/// length of that walk.
///
/// Without a runtime the drop happens here, on the caller's own thread, which
/// is already outside any runtime.
fn release_watch(registration: WatchRegistration) {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn_blocking(move || drop(registration));
        }
        Err(_) => drop(registration),
    }
}

fn abort(slot: &StdMutex<Option<JoinHandle<()>>>) {
    if let Some(task) = lock(slot).take() {
        task.abort();
    }
}

#[cfg(test)]
mod tests;
