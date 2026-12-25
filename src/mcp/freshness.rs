//! The index freshness of the codebase that one call answered about.
//!
//! The local state comes from the checkout coordinator owned by the engine.
//! The server state comes from the last sync job of that checkout and from the
//! codebase summary. A terminal job does not change, so the server state is
//! cached on the coordinator by job id and repeated calls across sessions make
//! no extra request.

use serde::{Deserialize, Serialize};

use super::McpServer;
use super::budget::CallBudget;
use crate::client::{Client, api};
use crate::engine::coordinator::CheckoutCoordinator;

/// The footer of an index whose code graph lags its files.
pub(crate) const GRAPH_LAGS: &str =
    "(index freshness: the code graph lags the indexed files — graph results may be stale)";

/// The sync state of an index, as one call sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
            Self::Syncing => {
                Some("(index freshness: a sync is in progress — results may be incomplete)")
            }
            Self::LocalSyncFailed => {
                Some("(index freshness: the last local sync FAILED — results may be stale)")
            }
            Self::SyncFailed => {
                Some("(index freshness: the last sync FAILED — results may be stale)")
            }
        }
    }
}

/// The freshness of one call's codebase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Freshness {
    pub(crate) state: IndexState,
    /// The revision of the indexed copy, when the server reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) indexed_revision: Option<String>,
    /// `Some(false)` when the code graph lags the indexed files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) graph_fresh: Option<bool>,
}

impl Freshness {
    /// The footer line for a state or lagging graph that needs one, or `None`
    /// when the index and code graph are current.
    pub(crate) fn footer(&self) -> Option<&'static str> {
        self.state
            .footer()
            .or((self.graph_fresh == Some(false)).then_some(GRAPH_LAGS))
    }
}

/// What the server said about one sync job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ServerFreshness {
    pub(crate) state: IndexState,
    pub(crate) indexed_revision: Option<String>,
    pub(crate) graph_fresh: Option<bool>,
}

/// Resolve the freshness of `client`'s checkout from `coordinator`, using
/// `coordinator`'s cached terminal job state when available.
///
/// Returns `None` for canonical (rootless) requests, when no sync job has run,
/// or when the server does not answer. A local sync failure wins over cached
/// server state because a failed upload may have no new server job.
pub(crate) async fn resolve_freshness(
    coordinator: &CheckoutCoordinator,
    base: &Client,
    client: &Client,
) -> Option<Freshness> {
    client.local_root()?;
    let checkout = coordinator.status().await;
    if checkout.last_error.is_some() {
        return Some(Freshness {
            state: IndexState::LocalSyncFailed,
            indexed_revision: None,
            graph_fresh: None,
        });
    }
    let job_id = checkout.last_job_id?;
    let server = server_freshness(coordinator, base, client, &job_id).await?;
    Some(Freshness {
        state: server.state,
        indexed_revision: server.indexed_revision,
        graph_fresh: server.graph_fresh,
    })
}

async fn server_freshness(
    coordinator: &CheckoutCoordinator,
    base: &Client,
    client: &Client,
    job_id: &str,
) -> Option<ServerFreshness> {
    if let Some(cached) = coordinator.cached_freshness(job_id).await {
        return Some(cached);
    }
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
        coordinator
            .cache_freshness(job_id.to_string(), server.clone())
            .await;
    }
    Some(server)
}

impl McpServer {
    /// The freshness of `client`'s checkout, or `None` when this session keeps
    /// no checkout of it, no sync has run, or the server did not answer.
    pub(super) async fn freshness(
        &self,
        client: &Client,
        budget: &CallBudget,
    ) -> Option<Freshness> {
        client.local_root()?;
        let coordinator = self.leased_coordinator(client).await?;
        resolve_freshness(&coordinator, &self.base_for(budget), client).await
    }
}
