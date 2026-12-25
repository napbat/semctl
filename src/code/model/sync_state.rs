//! The sync state of the checkout, as `repo.status()` reports it.

use serde::{Deserialize, Serialize};

use crate::engine::coordinator::{CoordinatorStatus, EmbeddingState};
use crate::mcp::readiness::FirstIndexPhase;
use crate::sync::{SyncPause, SyncRefusal};

/// What the coordinator of a checkout does now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SyncPhase {
    /// Nothing to do.
    Idle,
    /// A sync is due.
    Queued,
    /// The first index has no codebase yet.
    Registering,
    /// A scan or an upload runs.
    Syncing,
    /// The server indexes the uploaded files.
    Embedding,
    /// The last sync or its server job failed.
    Failed,
    /// The sync stopped until a person acts.
    Refused,
    /// This process does not sync the checkout.
    Paused,
}

/// The sync state of one checkout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SyncStateData {
    /// What runs now.
    pub(crate) phase: SyncPhase,
    /// How far it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) progress: Option<String>,
    /// Why the last sync, or its server job, failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_error: Option<String>,
    /// The refusal that stopped the sync.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) refusal: Option<SyncRefusal>,
    /// Why this process does not sync.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) paused: Option<SyncPause>,
}

impl From<CoordinatorStatus> for SyncStateData {
    fn from(status: CoordinatorStatus) -> Self {
        let phase = phase(&status);
        let embedding = status.embedding;
        let embedded = embedding.as_ref().and_then(|job| {
            Some(format!(
                "indexed {}/{} files on the server",
                job.files_embedded?, job.files_to_embed?
            ))
        });
        let first_index_error = match status.first_index {
            Some(FirstIndexPhase::Failed { reason }) => Some(reason),
            _ => None,
        };
        Self {
            phase,
            progress: status
                .sync_progress
                .map(|progress| progress.to_string())
                .or(embedded.filter(|_| phase == SyncPhase::Embedding)),
            last_error: status
                .last_error
                .or(first_index_error)
                .or_else(|| embedding.and_then(|job| job.error)),
            refusal: status.refusal,
            paused: status.paused,
        }
    }
}

fn phase(status: &CoordinatorStatus) -> SyncPhase {
    let job = status.embedding.as_ref().map(|job| &job.state);
    if status.refusal.is_some() {
        SyncPhase::Refused
    } else if status.paused.is_some() {
        SyncPhase::Paused
    } else if matches!(status.first_index, Some(FirstIndexPhase::Registering)) {
        SyncPhase::Registering
    } else if status.running {
        SyncPhase::Syncing
    } else if matches!(job, Some(EmbeddingState::Queued | EmbeddingState::Running))
        || matches!(status.first_index, Some(FirstIndexPhase::Embedding { .. }))
    {
        SyncPhase::Embedding
    } else if status.pending_triggers > 0
        || status.trigger_overflow
        || matches!(status.first_index, Some(FirstIndexPhase::Syncing))
    {
        SyncPhase::Queued
    } else if status.last_error.is_some()
        || matches!(
            job,
            Some(EmbeddingState::Failed | EmbeddingState::Unavailable)
        )
        || matches!(status.first_index, Some(FirstIndexPhase::Failed { .. }))
    {
        SyncPhase::Failed
    } else {
        SyncPhase::Idle
    }
}
