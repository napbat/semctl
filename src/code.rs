//! The single `code` tool runtime: speculative replay-and-batch execution of
//! short JavaScript programs over a local working tree and a remote code graph.
//!
//! Because every `code` program is read-only, `semctl` runs it speculatively
//! against a per-call cache. Missing graph and semantic lookups return empty on
//! the current pass and collect into one deduplicated batch request. After the
//! backend answers that batch for one pinned snapshot, the program replays until
//! no lookup misses.

pub(crate) mod backend;
mod js;
mod kinds;
pub(crate) mod local;
pub(crate) mod model;
mod render;
mod rewrite;
pub(crate) mod service;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use backend::{CodeBackend, LiveRestBackend, Readiness};
use local::LocalTree;
use model::{
    BatchQuery, CODE_EXEC_TIMEOUT, CodeMetrics, CodeOutput, CodeRequest, FileDigest, GraphCache,
    LookupKey,
};

use crate::client::Client;
use crate::engine::coordinator::CheckoutCoordinator;
use crate::query::{FailureKind, ToolError};

/// Replace complete-graph headers rendered by [`render`] when the server
/// returned a partial graph or fallback copy answer.
pub(crate) fn qualify_partial_text(text: &str) -> String {
    text.replace(" (complete)", " (partial graph)")
}

/// Resolve the local working-tree root for an offline fixture run from `cwd`
/// and an optional directory selector.
pub(crate) fn resolve_fixture_root(cwd: &Path, selector: Option<&str>) -> PathBuf {
    if let Some(raw) = selector.map(str::trim).filter(|raw| !raw.is_empty()) {
        let candidate = PathBuf::from(raw);
        let resolved = if candidate.is_absolute() {
            candidate
        } else {
            cwd.join(candidate)
        };
        if resolved.is_dir() {
            return resolved;
        }
    }
    cwd.to_path_buf()
}

/// The codebase and the checkout that one live `code` call answers about.
pub(crate) struct LiveTarget<'a> {
    /// The client of the codebase.
    pub(crate) client: Client,
    /// The working tree of a codebase without a local checkout.
    pub(crate) fallback_root: PathBuf,
    /// The coordinator that syncs the checkout.
    pub(crate) coordinator: Option<Arc<CheckoutCoordinator>>,
    /// The wait for the first index.
    pub(crate) ready: Readiness<'a>,
}

// `Client` has no `Debug`: it holds credentials.
impl std::fmt::Debug for LiveTarget<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LiveTarget")
            .field("codebase", &self.client.codebase_raw())
            .field("fallback_root", &self.fallback_root)
            .finish_non_exhaustive()
    }
}

/// Run one `code` program against a resolved live target, sharing root and
/// codebase extraction between CLI (`semctl code`) and MCP (`tools::code`).
pub(crate) async fn run_live_code(
    target: LiveTarget<'_>,
    request: CodeRequest,
) -> Result<CodeOutput, ToolError> {
    let LiveTarget {
        client,
        fallback_root,
        coordinator,
        ready,
    } = target;
    // The coordinator of another checkout says nothing about a codebase that
    // the call names by id alone.
    let coordinator = coordinator.filter(|_| client.local_root().is_some());
    let root = client.local_root().map_or(fallback_root, Path::to_path_buf);
    let codebase_id = client
        .codebase_raw()
        .ok_or_else(|| {
            ToolError::new(
                "code",
                FailureKind::InvalidArgument,
                format!("no indexed codebase resolved for {}", root.display()),
            )
        })?
        .to_owned();
    let backend = LiveRestBackend::new(client, codebase_id)
        .synced_by(coordinator)
        .ready_after(ready);
    let backend_ref: &dyn CodeBackend = &backend;
    run_code(root, backend_ref, request, Vec::new()).await
}

/// Sets its cancellation flag on drop so cancelling [`run_code`] interrupts a
/// running blocking JavaScript or local-scan pass immediately.
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Execute one `code` program against `root` and `backend`.
pub(crate) async fn run_code(
    root: PathBuf,
    backend: &dyn CodeBackend,
    request: CodeRequest,
    dirty_files: Vec<FileDigest>,
) -> Result<CodeOutput, ToolError> {
    let started = Instant::now();
    let call_now_ms = unix_epoch_ms();
    let cancelled = Arc::new(AtomicBool::new(false));
    let _cancel_guard = CancelOnDrop(Arc::clone(&cancelled));
    let (prepared, mut local) = prepare_workspace(root, request.js.clone()).await?;

    let mut rewritten = prepared.rewritten;
    let mut allow_bare_fallback = prepared.allow_bare_fallback;
    let mut cache = GraphCache::default();
    let mut fetched: BTreeSet<LookupKey> = BTreeSet::new();
    let mut metrics = CodeMetrics::default();
    let mut js_elapsed = Duration::ZERO;
    let mut round = 0usize;

    loop {
        let remaining_exec = CODE_EXEC_TIMEOUT.saturating_sub(js_elapsed);
        if remaining_exec.is_zero() || cancelled.load(Ordering::Relaxed) {
            metrics.total_ms = elapsed_ms(started);
            return Ok(CodeOutput {
                text: "InternalError: interrupted\n".to_owned(),
                metrics,
            });
        }
        let js_src = rewritten.clone();
        let budget = request.budget;
        let pass_cancelled = Arc::clone(&cancelled);
        let js_start = Instant::now();
        let (pass, next_cache, next_local) = tokio::task::spawn_blocking(move || {
            js::run_pass(
                &js_src,
                budget,
                call_now_ms,
                remaining_exec,
                &pass_cancelled,
                cache,
                local,
            )
        })
        .await
        .map_err(|error| {
            ToolError::new(
                "code",
                FailureKind::Unavailable,
                format!("JavaScript evaluation task failed: {error}"),
            )
        })?;
        js_elapsed = js_elapsed.saturating_add(js_start.elapsed());
        metrics.js_ms = u64::try_from(js_elapsed.as_millis()).unwrap_or(u64::MAX);
        cache = next_cache;
        local = next_local;

        if round == 0 && pass.syntax_error && allow_bare_fallback {
            rewritten = rewrite::wrap_find_literal(&prepared.stripped);
            allow_bare_fallback = false;
            continue;
        }

        let mut missing = pass.missing;
        let rendered = render::render_output(
            &pass.printed,
            &pass.notes,
            pass.failure.as_deref(),
            request.budget,
            &cache,
            &mut local,
            &mut missing,
        );

        let newly_missing: BTreeSet<LookupKey> = missing
            .into_iter()
            .filter(|key| !fetched.contains(key))
            .collect();

        if newly_missing.is_empty() {
            metrics.total_ms = elapsed_ms(started);
            return Ok(CodeOutput {
                text: rendered,
                metrics,
            });
        }

        let query = BatchQuery {
            lookups: newly_missing.clone(),
            dirty_files: if round == 0 {
                dirty_files.clone()
            } else {
                Vec::new()
            },
            snapshot_pin: cache.snapshot_pin.clone(),
        };
        let response = backend.fetch_batch(query).await?;
        round += 1;
        metrics.rounds += 1;
        metrics.lookups += newly_missing.len();
        metrics.wire_bytes += response.wire_bytes;
        fetched.extend(newly_missing);
        cache.merge(response);
    }
}

fn unix_epoch_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

async fn prepare_workspace(
    root: PathBuf,
    raw_js: String,
) -> Result<(rewrite::PreparedProgram, LocalTree), ToolError> {
    tokio::task::spawn_blocking(move || {
        let prepared = rewrite::prepare_program(&raw_js);
        let local = LocalTree::open(root);
        (prepared, local)
    })
    .await
    .map_err(|error| {
        ToolError::new(
            "code",
            FailureKind::Unavailable,
            format!("working-tree scan task failed: {error}"),
        )
    })
}

fn elapsed_ms(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;
