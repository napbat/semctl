//! The index freshness of the codebase that one call answered about.
//!
//! The local state comes from the coordinator that this session leases for
//! the checkout. The server state comes from the last sync job of that
//! checkout and from the codebase summary. A terminal job does not change, so
//! the server state is cached by job id and repeated calls make no request.

use std::sync::Arc;

use tokio::sync::Mutex;

use super::McpServer;
use super::budget::CallBudget;
use crate::client::{Client, api};

/// The sync state of an index, as one call sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IndexState {
    /// The last sync finished without an error.
    Current,
    /// A sync is queued or running. Results may be incomplete.
    Syncing,
    /// The last local scan or upload failed. Results may be stale.
    LocalSyncFailed,
    /// The last server job failed. Results may be stale.
    SyncFailed,
}

impl IndexState {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Syncing => "syncing",
            Self::LocalSyncFailed => "local_sync_failed",
            Self::SyncFailed => "sync_failed",
        }
    }

    /// The footer line for a state that needs one. A current index adds no
    /// text: the structured metadata already says so.
    pub(crate) fn footer(self) -> Option<&'static str> {
        match self {
            Self::Current => None,
            Self::Syncing => Some(
                "(index freshness: a sync is in progress — results may be incomplete; run sync_status)",
            ),
            Self::LocalSyncFailed => Some(
                "(index freshness: the last local sync FAILED — results may be stale; run sync_status)",
            ),
            Self::SyncFailed => Some(
                "(index freshness: the last sync FAILED — results may be stale; run sync_status)",
            ),
        }
    }
}

/// The freshness of one call's codebase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Freshness {
    pub(crate) state: IndexState,
    /// The revision of the indexed copy, when the server reports one.
    pub(crate) indexed_revision: Option<String>,
    /// `Some(false)` when the code graph lags the indexed files.
    pub(crate) graph_fresh: Option<bool>,
}

/// What the server said about one sync job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ServerFreshness {
    pub(super) state: IndexState,
    pub(super) indexed_revision: Option<String>,
    pub(super) graph_fresh: Option<bool>,
}

/// The server freshness of the last terminal job, keyed by its job id.
pub(super) type FreshnessCache = Arc<Mutex<Option<(String, ServerFreshness)>>>;

impl McpServer {
    /// The freshness of `client`'s checkout, or `None` when this session keeps
    /// no checkout of it, no sync has run, or the server did not answer. A
    /// local sync failure wins over the cached server state, because a failed
    /// upload may have no new job.
    pub(super) async fn freshness(
        &self,
        client: &Client,
        budget: &CallBudget,
    ) -> Option<Freshness> {
        client.local_root()?;
        let checkout = self.checkout_status(client).await?;
        if checkout.last_error.is_some() {
            return Some(Freshness {
                state: IndexState::LocalSyncFailed,
                indexed_revision: None,
                graph_fresh: None,
            });
        }
        let job_id = checkout.last_job_id?;
        let server = self.server_freshness(client, &job_id, budget).await?;
        Some(Freshness {
            state: server.state,
            indexed_revision: server.indexed_revision,
            graph_fresh: server.graph_fresh,
        })
    }

    /// The server state of `job_id`, from the cache when the job is terminal.
    /// `None` when the server did not answer.
    async fn server_freshness(
        &self,
        client: &Client,
        job_id: &str,
        budget: &CallBudget,
    ) -> Option<ServerFreshness> {
        if let Some((id, cached)) = self.shared.freshness.lock().await.as_ref()
            && id == job_id
        {
            return Some(cached.clone());
        }
        let base = self.base_for(budget);
        let job_path = format!("/v1/jobs/{job_id}");
        let summary_path = client
            .codebase_raw()
            .map(|codebase| format!("/v1/codebases/{codebase}"));
        let (status, summary) = tokio::join!(base.get::<api::JobStatus>(&job_path), async {
            match &summary_path {
                Some(path) => base.get::<api::CodebaseSummary>(path).await.ok(),
                None => None,
            }
        });
        let status = status.ok()?;
        let state = if status.error.is_some() {
            IndexState::SyncFailed
        } else if status.completed_at.is_some() {
            IndexState::Current
        } else {
            IndexState::Syncing
        };
        let server = ServerFreshness {
            state,
            indexed_revision: summary.as_ref().and_then(|s| s.revision.clone()),
            graph_fresh: summary.map(|summary| summary.graph_fresh),
        };
        // Cache only terminal states; a queued or running job changes.
        if state != IndexState::Syncing {
            *self.shared.freshness.lock().await = Some((job_id.to_string(), server.clone()));
        }
        Some(server)
    }
}
