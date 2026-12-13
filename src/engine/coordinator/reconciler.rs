//! How a coordinator does its work: the reconcile, the job poll, the binding
//! evidence, and the sync owner check.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use tokio::sync::Mutex;
use tracing::warn;

use super::{BindingEvidence, JobObserver, ProgressSlot, ReconcileError, wait_for_embedding_job};
use crate::client::Client;
use crate::sync::{
    self, ManifestPost, SyncCache, SyncLimits, SyncOutcome, SyncOwner, SyncPause, SyncTarget,
};

/// One reconcile request, with everything the reconcile owns.
pub(crate) struct ReconcileRun {
    pub(crate) client: Client,
    pub(crate) root: PathBuf,
    /// The codebase to sync into, and what the sync may do when the server
    /// refuses it.
    pub(crate) target: SyncTarget,
    /// Whether the sync sends a manifest that the server already accepted.
    pub(crate) post: ManifestPost,
    pub(crate) cache: Arc<Mutex<SyncCache>>,
    pub(crate) limits: SyncLimits,
    /// Where the reconcile reports its milestones for status callers.
    pub(crate) progress: Arc<ProgressSlot>,
}

/// A reconcile in progress. Boxed and `'static`, so an implementation must own
/// everything it needs instead of borrowing itself.
pub(crate) type Reconciled =
    Pin<Box<dyn Future<Output = Result<SyncOutcome, ReconcileError>> + Send>>;
/// A job poll in progress.
pub(crate) type JobAwaited = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;
/// A read of the local binding evidence in progress.
pub(crate) type EvidenceRead = Pin<Box<dyn Future<Output = BindingEvidence> + Send>>;
/// A check of the sync owner rules in progress.
pub(crate) type OwnershipRead = Pin<Box<dyn Future<Output = Result<(), SyncPause>> + Send>>;

/// How a coordinator does its work.
///
/// Production uses [`SyncReconciler`]. Tests use a counting fake, so the
/// trigger, coalescing, and cancellation behavior can be checked without a
/// server and without a checkout.
pub(crate) trait Reconciler: Send + Sync + 'static {
    /// Walk the checkout, diff it against the server, and upload what changed.
    fn reconcile(&self, run: ReconcileRun) -> Reconciled;

    /// Observe one embedding job without blocking the reconcile loop.
    fn await_job(&self, client: Client, job_id: String, observer: JobObserver) -> JobAwaited;

    /// Read the local facts that the binding of the checkout at `root`
    /// depends on. See [`BindingEvidence`]. The default knows no facts, so a
    /// fake that does not test them never sees them change.
    fn binding_evidence(&self, _root: PathBuf, _stored_login: bool) -> EvidenceRead {
        Box::pin(std::future::ready(BindingEvidence::default()))
    }

    /// Whether this process may sync now (see [`SyncOwner`]). The default
    /// always may, so a fake that does not test ownership never pauses.
    fn ownership(&self) -> OwnershipRead {
        Box::pin(std::future::ready(Ok(())))
    }
}

/// The production reconciler: the shared sync engine, the job poll, and the
/// sync owner rules of this process.
#[derive(Debug)]
pub(crate) struct SyncReconciler {
    owner: Arc<SyncOwner>,
}

impl SyncReconciler {
    pub(crate) fn new() -> Self {
        Self {
            owner: Arc::new(SyncOwner::for_this_process()),
        }
    }
}

impl Reconciler for SyncReconciler {
    fn reconcile(&self, run: ReconcileRun) -> Reconciled {
        Box::pin(async move {
            sync::sync_with_progress(
                &run.client,
                &run.root,
                run.target,
                run.post,
                &run.cache,
                &run.limits,
                |progress| run.progress.publish(progress),
            )
            .await
            .map_err(ReconcileError::from_sync)
        })
    }

    fn await_job(&self, client: Client, job_id: String, observer: JobObserver) -> JobAwaited {
        Box::pin(async move { wait_for_embedding_job(&client, &job_id, &observer).await })
    }

    fn binding_evidence(&self, root: PathBuf, stored_login: bool) -> EvidenceRead {
        Box::pin(async move {
            // Two small files, read off the runtime worker. A failed read
            // counts as unknown evidence, which the next read can change.
            tokio::task::spawn_blocking(move || BindingEvidence::read(&root, stored_login))
                .await
                .unwrap_or_default()
        })
    }

    fn ownership(&self) -> OwnershipRead {
        let owner = self.owner.clone();
        Box::pin(async move {
            let admitted = owner.admit().await?;
            if admitted.sweep_legacy {
                // Detached: the stop requests must not delay this sync, and
                // each one is logged where it happens.
                tokio::spawn(async {
                    let stopped = crate::daemon::control::stop_legacy_daemons().await;
                    if !stopped.is_empty() {
                        warn!(
                            count = stopped.len(),
                            "stopped the daemons of legacy semctl versions"
                        );
                    }
                });
            }
            Ok(())
        })
    }
}

/// A reconcile that never finishes.
///
/// Tests that check ownership rather than reconciling use it: a coordinator
/// built with it keeps exactly the state the test gave it, and it needs neither
/// a server nor a checkout on disk.
#[cfg(test)]
pub(crate) struct IdleReconciler;

#[cfg(test)]
impl Reconciler for IdleReconciler {
    fn reconcile(&self, _run: ReconcileRun) -> Reconciled {
        Box::pin(std::future::pending())
    }

    fn await_job(&self, _client: Client, _job_id: String, _observer: JobObserver) -> JobAwaited {
        Box::pin(std::future::pending())
    }
}
