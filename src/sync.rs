//! File-sync engine shared by the `semctl index` command and the `semctl mcp`
//! auto-index (startup / watch / periodic).
//!
//! Walks a directory with [`walker`] (Git's view of a checkout, or the source
//! policy of a folder), sends a manifest the server diffs against what it
//! holds, then uploads only the changed files. A [`SyncCache`] keeps the hash
//! and the stamp of each file of the last scan. A scan reads and hashes only
//! the files whose stamp changed, and retains only new or changed content for
//! upload. A stamp holds the change time, so a restored modification time
//! cannot hide changed bytes.
//!
//! [`crate::engine::coordinator`] drives the auto-index lifecycle (startup
//! index, realtime watching, periodic re-sync) on top of this engine. This
//! module owns the reconcile itself and nothing about when it runs.

mod binding;
pub(crate) mod blocking;
mod cache;
mod owner;
mod parallel;
pub(crate) mod policy;
mod scan;
pub(crate) mod scratch;
mod source;
mod stamp;
#[cfg(test)]
mod tests;
mod upload;
pub(crate) mod walker;

pub(crate) use binding::{SyncRefusal, SyncTarget, refusal};
pub(crate) use cache::SyncCache;
pub(crate) use owner::{SyncOwner, SyncPause};

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};
use tracing::{debug, warn};

use crate::client::{Client, api};
use binding::Binding;
use cache::AcceptedManifest;
use scan::ScanResult;
pub(crate) use upload::UploadFailure;

/// The process-wide bounds one sync must respect.
///
/// A sync keeps its own limit of four parallel upload requests. That limit
/// bounds one checkout; these permits bound the process, so a thousand
/// checkouts syncing at once still open a bounded number of requests.
#[derive(Clone)]
pub(crate) struct SyncLimits {
    upload: Arc<Semaphore>,
}

impl SyncLimits {
    pub(crate) fn new(upload: Arc<Semaphore>) -> Self {
        Self { upload }
    }

    /// One in-flight upload request. See [`crate::engine::scheduler::permit`]
    /// for why a closed semaphore lets the upload proceed unbounded.
    async fn upload_permit(&self) -> Option<OwnedSemaphorePermit> {
        crate::engine::scheduler::permit(&self.upload).await
    }
}

/// How long the server may keep a manifest of this checkout without a local
/// change before a sync sends the manifest again. The server can lose or
/// replace what it holds without a local change: another client of the
/// checkout can send another manifest, or a person can delete files on the
/// server. Ten minutes costs one manifest for each checkout every ten minutes
/// while nothing changes.
const RECONCILE_EVERY: Duration = Duration::from_mins(10);

/// When a sync sends its manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ManifestPost {
    /// Always send it: a first sync, a new binding, or the request of a person.
    Always,
    /// Send it only when it differs from the last manifest that the server
    /// accepted from this cache, or when that acceptance is older than
    /// [`RECONCILE_EVERY`]. An automatic sync with no local change then sends
    /// no request after the scan.
    WhenChanged,
}

/// The manifest that a sync of `dir` would send now.
pub(crate) async fn local_manifest(dir: &Path) -> Result<Vec<api::ManifestEntry>> {
    let dir = crate::codebase::working_copy_root(dir).await;
    let source_id = crate::codebase::checkout_source_id(&dir).context("identify local checkout")?;
    let scanned = scan::run(dir, source_id, &SyncCache::persistent()).await?;
    Ok(scanned.manifest)
}

/// What [`sync_with_progress`] queued, for the caller to report on.
pub struct SyncOutcome {
    pub codebase_id: String,
    pub job_id: String,
    pub uploaded: usize,
    pub to_delete: usize,
    /// Requested files that the server did not receive. The job closes
    /// without them, and the next sync offers them again.
    pub(crate) failed: Vec<UploadFailure>,
}

impl SyncOutcome {
    /// Describe the requested files that the server did not receive. `None`
    /// means that the server received every requested file.
    pub(crate) fn upload_failures(&self) -> Option<String> {
        upload::failure_summary(self.uploaded, &self.failed)
    }
}

/// A user-visible milestone of a sync, from [`sync_with_progress`].
///
/// The coordinator keeps the latest milestone of the reconcile that is
/// running, and the daemon status carries it, so this is also a wire type.
/// [`Display`](fmt::Display) is the one source of its human text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncProgress {
    Preparing,
    Scanning {
        root: PathBuf,
    },
    Planning {
        files: usize,
        cached_files: usize,
    },
    Uploading {
        uploaded_files: usize,
        total_files: usize,
    },
    Finalizing,
}

impl fmt::Display for SyncProgress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Preparing => formatter.write_str("preparing index"),
            Self::Scanning { root } => write!(formatter, "scanning files in {}", root.display()),
            Self::Planning {
                files,
                cached_files,
            } => write!(
                formatter,
                "scanned {files} files ({cached_files} unchanged) — checking for changes"
            ),
            Self::Uploading {
                uploaded_files,
                total_files,
            } => write!(formatter, "uploading {uploaded_files}/{total_files} files"),
            Self::Finalizing => formatter.write_str("finalizing upload"),
        }
    }
}

/// Identifies the index job `sync_status` reports on. One coordinator keeps one
/// of these, so status for one checkout never reports another checkout's sync.
#[derive(Clone)]
pub(crate) struct LastJob {
    pub(crate) job_id: String,
}

/// Register (if new) the Local codebase for `dir`, walk it, diff against the
/// server, and upload the changed files. Returns once the embed job is queued —
/// the caller decides whether to poll it. Shared by the `semctl index` command
/// and the `semctl mcp` startup / watch / periodic auto-index.
///
/// `target` names the codebase and what the sync may do when the server
/// refuses it (see [`SyncTarget`]). A refusal that only a person can resolve
/// ends the sync with a [`SyncRefusal`] in the returned error.
///
/// Reports each scan, plan, and completed upload-batch milestone through
/// `on_progress`. A caller that does not show progress passes a closure that
/// ignores it.
///
/// `post` decides whether a manifest that the server already accepted is sent
/// again (see [`ManifestPost`]).
///
/// Holds the `cache` lock for the whole call: that gives exclusive cache access
/// *and* serializes overlapping syncs to one codebase into one job at a time.
/// Step-by-step progress is logged at `debug`; callers emit the `info`-level
/// summary so a no-op periodic tick stays quiet.
pub(crate) async fn sync_with_progress<F>(
    client: &Client,
    dir: &Path,
    target: SyncTarget,
    post: ManifestPost,
    cache: &Mutex<SyncCache>,
    limits: &SyncLimits,
    on_progress: F,
) -> Result<SyncOutcome>
where
    F: Fn(&SyncProgress),
{
    on_progress(&SyncProgress::Preparing);
    // A manifest is complete desired state. Always lift a path inside a Git
    // checkout to its worktree root so launching from `src/` cannot delete
    // everything outside `src/` from the server index.
    let dir = crate::codebase::working_copy_root(dir).await;
    let binding = Binding::resolve(client, &dir, target).await?;
    let source_id = crate::codebase::checkout_source_id(&dir).context("identify local checkout")?;
    let mut cache = cache.lock().await;
    debug!(codebase_id = %binding.codebase(), dir = %dir.display(), "indexing codebase");
    on_progress(&SyncProgress::Scanning { root: dir.clone() });

    // Git takes about as long as the scan of an unchanged checkout.
    let (scanned, vcs) = tokio::join!(
        scan::run(dir.clone(), source_id.clone(), &cache),
        crate::codebase::checkout_state(&dir),
    );
    let ScanResult {
        manifest,
        changed,
        cached_files,
        policy,
    } = scanned?;
    on_progress(&SyncProgress::Planning {
        files: manifest.len(),
        cached_files,
    });

    let mut request = api::SyncManifestRequest {
        files: manifest,
        source_id: source_id.clone(),
        vcs,
    };
    // The server reads the manifest as a set. One order makes equal sets
    // equal digests.
    request
        .files
        .sort_unstable_by(|left, right| left.path.cmp(&right.path));
    let digest = manifest_digest(binding.codebase(), &request)?;
    if post == ManifestPost::WhenChanged
        && let Some(accepted) = cache
            .accepted
            .as_ref()
            .filter(|accepted| accepted.digest == digest && accepted.at.elapsed() < RECONCILE_EVERY)
    {
        debug!(codebase_id = %accepted.codebase_id, "the server already holds this manifest");
        return Ok(SyncOutcome {
            codebase_id: accepted.codebase_id.clone(),
            job_id: accepted.job_id.clone(),
            uploaded: 0,
            to_delete: 0,
            failed: Vec::new(),
        });
    }
    let policy = blocking::run(move |cancellation| {
        policy.verify(&cancellation)?;
        Ok(policy)
    })
    .await
    .context("validate source policy before sync")?;
    let (posted, plan) = binding.plan(client, &dir, &request).await?;

    // A checkout whose remote was re-pointed belongs to a different project
    // than the one it was filed under, and the server moves it rather than
    // letting it go on writing into a codebase it has left. Everything after
    // this — the uploads, the cache, what gets reported — is about where the
    // checkout actually is now.
    let codebase_id = plan.codebase_id;
    if codebase_id != posted
        && let Err(error) = crate::config::cache_codebase(&dir, &codebase_id).await
    {
        // Continue because the server move is authoritative and recoverable.
        warn!(%error, "could not cache the moved codebase");
    }

    let files = upload::Files::new(dir, &plan.need_content, request.files, changed, policy)?;
    let delivery = upload::run(
        client,
        &codebase_id,
        &plan.job_id,
        files,
        &source_id,
        limits,
        &on_progress,
    )
    .await;
    if delivery.is_err() {
        cache.state.lock().await.distrust(&plan.need_content);
    }
    let delivery = delivery?;
    // A partial delivery must not let a later sync skip the files that the
    // server still asks for.
    cache.accepted = delivery.failed.is_empty().then(|| AcceptedManifest {
        digest,
        codebase_id: codebase_id.clone(),
        job_id: plan.job_id.clone(),
        at: tokio::time::Instant::now(),
    });
    Ok(SyncOutcome {
        codebase_id,
        job_id: plan.job_id,
        uploaded: delivery.uploaded,
        to_delete: plan.to_delete.len(),
        failed: delivery.failed,
    })
}

/// The digest of a manifest for `codebase`. Two syncs with equal digests send
/// equal requests to the same codebase.
fn manifest_digest(codebase: &str, request: &api::SyncManifestRequest) -> Result<blake3::Hash> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(codebase.as_bytes());
    hasher.update(&[0]);
    serde_json::to_writer(&mut hasher, request).context("encode the manifest digest")?;
    Ok(hasher.finalize())
}
