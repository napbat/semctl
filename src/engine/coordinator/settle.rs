//! The wait for a reconcile that sees the checkout as it is now.

use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::watch;

use super::{CheckoutCoordinator, EmbeddingState, Trigger};

/// Numbers the callers that wait for a run. A run that starts after a caller
/// took its number scans what that caller saw on disk.
pub(super) struct RunTickets {
    taken: AtomicU64,
    /// The last number that a finished run covers.
    covered: watch::Sender<u64>,
}

impl RunTickets {
    pub(super) fn new() -> Self {
        Self {
            taken: AtomicU64::new(0),
            covered: watch::Sender::new(0),
        }
    }

    /// The numbers that a run covers when it starts now.
    pub(super) fn starting(&self) -> u64 {
        self.taken.load(Ordering::Acquire)
    }

    pub(super) fn finished(&self, covered: u64) {
        self.covered.send_replace(covered);
    }
}

impl CheckoutCoordinator {
    /// Sync what is not synced, and wait until the server job of the last
    /// change ends. A failed, refused, or paused sync also ends the wait: the
    /// caller must check what the index holds. The caller bounds the wait.
    pub(crate) async fn settle(&self) {
        let mut covered = self.tickets.covered.subscribe();
        let ticket = self.tickets.taken.fetch_add(1, Ordering::AcqRel) + 1;
        // A watch run sends no manifest that the server already accepted. It
        // does not pass the cooldown of a failed sync, so then ask explicitly.
        let retrying = self.run.lock().await.retry_at.is_some();
        self.trigger(if retrying {
            Trigger::Explicit
        } else {
            Trigger::Watch
        });
        if covered
            .wait_for(|covered| *covered >= ticket)
            .await
            .is_err()
        {
            return;
        }
        let mut changes = self.progress.subscribe();
        while self.progress.embedding().is_some_and(|job| {
            matches!(job.state, EmbeddingState::Queued | EmbeddingState::Running)
        }) {
            if changes.changed().await.is_err() {
                return;
            }
        }
    }
}
