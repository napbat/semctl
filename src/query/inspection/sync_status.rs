//! The `sync_status` report: the persisted catalog, the local sync of the
//! checkout, and the last server job.

use std::fmt::Write;

use super::{CatalogTotals, FILES_PAGE_MAX, fetch_files_page, human_bytes};
use crate::client::{Client, api};
use crate::engine::coordinator::CoordinatorStatus;
use crate::mcp::readiness::FirstIndexPhase;
use crate::query::render::{markdown_code, render_fenced, strip_verbatim_prefix};
use crate::query::{QueryOutput, QueryPresentation, ToolError, bound_codebase, display};
use crate::sync::{REFUSAL_RESUMES, SyncProgress};

/// Persisted index totals plus the latest sync run queued by this MCP session.
/// The catalog totals are deliberately independent of the latest job: a no-op
/// sync has a 0-file plan even when the codebase already contains thousands of
/// indexed files.
///
/// The coordinator snapshot supplies local progress and failures. A failed
/// scan or upload must remain visible even when the previous server job passed.
pub async fn sync_status(
    client: &Client,
    checkout: Option<&CoordinatorStatus>,
    presentation: QueryPresentation,
) -> Result<QueryOutput, ToolError> {
    let codebase_id = bound_codebase(client, "sync_status")?;
    let totals = catalog_totals(client, codebase_id).await;
    let job_id = checkout.and_then(|status| status.last_job_id.as_deref());
    let job = match job_id {
        Some(id) => Some((
            id,
            client
                .get::<api::JobStatus>(&format!("/v1/jobs/{id}"))
                .await,
        )),
        None => None,
    };

    let first_index = checkout.and_then(|status| status.first_index.as_ref());
    let local_error = checkout.and_then(|status| status.last_error.as_deref());
    let job_status = job.as_ref().and_then(|(_, result)| result.as_ref().ok());
    let status_error = job
        .as_ref()
        .and_then(|(_, result)| result.as_ref().err())
        .or(totals.as_ref().err());
    let root = checkout
        .map(|status| status.root.as_path())
        .or(client.local_root());
    // A basename is only a display label for this already-bound checkout, never
    // an identity lookup. The full root and immutable id remain below.
    let label = root
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy());
    let mut out = format!(
        "{} · {}",
        markdown_code(label.as_deref().unwrap_or(codebase_id)),
        headline(checkout, job_status, status_error.is_some(), &totals),
    );
    let local_attempt = checkout.is_some_and(|status| {
        status.running
            || status.sync_progress.is_some()
            || matches!(
                status.first_index,
                Some(FirstIndexPhase::Registering | FirstIndexPhase::Syncing)
            )
    });
    if let Some(progress) = checkout.and_then(|status| status.sync_progress.as_ref()) {
        write!(out, " · {}", markdown_code(&progress.to_string()))
            .expect("writing to a String cannot fail");
    } else if !local_attempt && let Some(status) = job_status {
        out.push_str(" · last server job: ");
        render_job_counts(&mut out, status);
    }
    let diagnostic = match first_index {
        Some(FirstIndexPhase::Failed { reason }) => Some(reason.as_str()),
        _ => local_error,
    }
    .or_else(|| {
        if local_attempt {
            None
        } else {
            job_status.and_then(|status| status.error.as_deref())
        }
    });
    if let Some(reason) = diagnostic {
        write!(out, " · {}", diagnostic_preview(reason)).expect("writing to a String cannot fail");
    }
    out.push_str("  \n");
    render_sync_recovery(&mut out, checkout, job_status, local_attempt, status_error);
    out.push_str("\n### Status evidence\n\n");
    writeln!(out, "Codebase: {}  ", markdown_code(codebase_id))
        .expect("writing to a String cannot fail");
    if let Some(root) = root {
        writeln!(
            out,
            "Local root: {}  ",
            markdown_code(&strip_verbatim_prefix(root.display().to_string()))
        )
        .expect("writing to a String cannot fail");
    }
    if let Some(phase) = first_index {
        writeln!(out, "{}  ", first_index_line(phase)).expect("writing to a String cannot fail");
    }
    if let Some(progress) = checkout.and_then(|status| status.sync_progress.as_ref()) {
        writeln!(out, "{}  ", markdown_code(&current_sync_line(progress)))
            .expect("writing to a String cannot fail");
    }
    render_sync_state(&mut out, checkout, &totals, job_status);
    render_local_sync_failures(&mut out, checkout);
    render_sync_job(
        &mut out,
        checkout,
        job.as_ref().map(|(id, result)| (*id, result)),
    );
    let display = if presentation == QueryPresentation::Inspector {
        display::status(
            client,
            checkout,
            &totals,
            job.as_ref().map(|(id, result)| (*id, result)),
        )
    } else {
        None
    };
    Ok(QueryOutput::new(out, display))
}

/// Keep corrective actions beside the compact failure preview, not repeated
/// throughout the expanded evidence.
fn render_sync_recovery(
    out: &mut String,
    checkout: Option<&CoordinatorStatus>,
    job_status: Option<&api::JobStatus>,
    local_attempt: bool,
    status_error: Option<&anyhow::Error>,
) {
    let first_failed = checkout
        .is_some_and(|status| matches!(status.first_index, Some(FirstIndexPhase::Failed { .. })));
    let local_failed = checkout.is_some_and(|status| status.last_error.is_some());
    if let Some(pause) = checkout.and_then(|status| status.paused.as_ref()) {
        writeln!(
            out,
            "Automatic sync paused: {}  \nnext: {}  ",
            pause.reason, pause.next
        )
        .expect("writing to a String cannot fail");
    } else if first_failed {
        out.push_str("Correct the reported failure, then call `index_codebase` for this codebase to retry the failed first index.  \n");
    } else if let Some(refusal) = checkout.and_then(|status| status.refusal.as_ref()) {
        writeln!(
            out,
            "Automatic sync stopped; no retry is scheduled. next: {}  \n{REFUSAL_RESUMES}  ",
            refusal.next
        )
        .expect("writing to a String cannot fail");
    } else if local_failed {
        if let Some(seconds) = checkout.and_then(|status| status.retry_after_secs) {
            writeln!(
                out,
                "Correct the local failure; next local sync attempt in {seconds} s.  "
            )
            .expect("writing to a String cannot fail");
        } else {
            out.push_str("Correct the local failure; no retry delay reported.  \n");
        }
    }
    if let Some(status) = job_status.filter(|status| job_phase(status) == JobPhase::Failed) {
        out.push_str("Last server job failed");
        if (local_attempt || local_failed || first_failed)
            && let Some(reason) = &status.error
        {
            write!(out, ": {}", diagnostic_preview(reason))
                .expect("writing to a String cannot fail");
        }
        if status.files_failed > 0 {
            write!(out, ": {} failed files", status.files_failed)
                .expect("writing to a String cannot fail");
        }
        out.push_str("; correct the server failure before retrying.  \n");
    }
    if let Some(error) = status_error {
        writeln!(
            out,
            "Status unavailable: {}; resolve access/connectivity and call `sync_status` again.  ",
            diagnostic_preview(&error.to_string()),
        )
        .expect("writing to a String cannot fail");
    }
}

/// Keep the native collapsed preview short; the fenced diagnostic below is raw.
fn diagnostic_preview(reason: &str) -> String {
    let line = reason
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("(empty diagnostic)");
    let mut preview: String = line.chars().take(160).collect();
    if line.chars().nth(160).is_some() {
        preview.push('…');
    }
    markdown_code(&preview)
}

/// Catalog totals are persisted evidence, not a current sync's work counters.
fn render_sync_state(
    out: &mut String,
    checkout: Option<&CoordinatorStatus>,
    totals: &anyhow::Result<CatalogTotals>,
    job: Option<&api::JobStatus>,
) {
    match totals {
        Ok(totals) => {
            writeln!(
                out,
                "Persisted catalog: {} files; {} ({} bytes); {}.  ",
                totals.files,
                human_bytes(totals.bytes),
                totals.bytes,
                totals.counts,
            )
            .expect("writing to a String cannot fail");
            if totals.counts.skipped > 0 {
                out.push_str("Skipped files are complete: listed and readable, with no symbol or chunk (for example build output).  \n");
            }
        }
        Err(_) => out.push_str("Persisted catalog totals: unknown (request failed).  \n"),
    }
    if let Some(chunks) = job.and_then(|status| status.chunk_count) {
        writeln!(out, "Chunks reported by last server job: {chunks}.  ")
            .expect("writing to a String cannot fail");
    }
    let watch = match checkout.map(|status| &status.watcher) {
        Some(crate::engine::coordinator::WatcherState::Active) => "active".to_string(),
        Some(crate::engine::coordinator::WatcherState::Unavailable(reason)) => {
            format!("not active ({reason}); periodic reconciliation may still run")
        }
        None => "not active (no local checkout selected)".to_string(),
    };
    writeln!(out, "Local checkout watch: {}  ", markdown_code(&watch))
        .expect("writing to a String cannot fail");
    if let Some(status) = checkout {
        writeln!(
            out,
            "Local reconcile: {}; pending triggers: {}{}; leases: {}.  ",
            if status.running || status.sync_progress.is_some() {
                "running"
            } else {
                "idle"
            },
            status.pending_triggers,
            if status.trigger_overflow {
                " (overflowed; changes coalesced)"
            } else {
                ""
            },
            status.leases,
        )
        .expect("writing to a String cannot fail");
        if let Some(seconds) = status.retry_after_secs {
            writeln!(
                out,
                "Retry schedule: next local sync attempt in {seconds} s.  "
            )
            .expect("writing to a String cannot fail");
        }
        if let Some(outcome) = &status.last_outcome {
            out.push_str("\nLast local outcome:\n\n");
            render_fenced(out, outcome, None);
        }
        if let crate::engine::coordinator::WatcherState::Unavailable(reason) = &status.watcher {
            out.push_str("\nWatcher diagnostic:\n\n");
            render_fenced(out, reason, None);
        }
    }
    if let Err(error) = totals {
        out.push_str("\n### Catalog totals unavailable\n\n");
        render_fenced(out, &error.to_string(), None);
        out.push_str("\nResolve the reported access/connectivity error, then call `sync_status` again; unknown totals are not zero.\n");
    }
}

/// Keep complete local diagnostics and the first-index retry gate together,
/// independent of any server job left over from an earlier reconcile.
fn render_local_sync_failures(out: &mut String, checkout: Option<&CoordinatorStatus>) {
    let Some(status) = checkout else { return };
    let first_failed = matches!(status.first_index, Some(FirstIndexPhase::Failed { .. }));
    if let Some(error) = &status.last_error
        && !matches!(&status.first_index, Some(FirstIndexPhase::Failed { reason }) if reason == error)
    {
        out.push_str("\n### Local scan/upload failure\n\n");
        render_fenced(out, error, None);
        out.push_str(
            "\nCorrect the reported local access, authentication, or server connectivity failure. ",
        );
        if !first_failed {
            if status.refusal.is_some() {
                out.push_str(
                    "Another attempt cannot succeed until a person acts, so no retry is scheduled.\n",
                );
            } else if status.retry_after_secs.is_some() {
                out.push_str("Retained work retries on the reported schedule.\n");
            } else {
                out.push_str(
                    "No retry delay was reported; inspect a later `sync_status` snapshot.\n",
                );
            }
        }
    }
    if let Some(FirstIndexPhase::Failed { reason }) = &status.first_index {
        out.push_str("\n### First-index failure\n\n");
        render_fenced(out, reason, None);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum JobPhase {
    Pending,
    Running,
    Done,
    Failed,
}

/// Timestamps and failure evidence take precedence over the wire status enum.
pub(super) fn job_phase(job: &api::JobStatus) -> JobPhase {
    if job.error.is_some() || job.files_failed > 0 {
        JobPhase::Failed
    } else if job.completed_at.is_some() {
        JobPhase::Done
    } else if job.started_at.is_some() {
        JobPhase::Running
    } else {
        JobPhase::Pending
    }
}

pub(super) fn render_job(job_id: &str, j: &api::JobStatus) -> String {
    let phase = job_phase(j);
    let label = match phase {
        JobPhase::Failed => "**Failed**",
        JobPhase::Done => "**Done**",
        JobPhase::Running => "**Running**",
        JobPhase::Pending => "**Pending**",
    };
    let mut out = format!("{label} · Server job {} · ", markdown_code(job_id));
    render_job_counts(&mut out, j);
    out.push_str("  \n");
    if let Some(started) = &j.started_at {
        writeln!(out, "Started: {}  ", markdown_code(started))
            .expect("writing to a String cannot fail");
    }
    if let Some(completed) = &j.completed_at {
        writeln!(out, "Completed: {}  ", markdown_code(completed))
            .expect("writing to a String cannot fail");
    }
    if let Some(error) = &j.error {
        out.push_str("\nServer diagnostic:\n\n");
        render_fenced(&mut out, error, None);
    }
    if phase == JobPhase::Done && j.files_to_embed == Some(0) && j.files_to_delete == Some(0) {
        out.push_str(
            "\nThis job reported no planned work; this does not establish checkout freshness.\n",
        );
    }
    out
}

/// Named wire counters are evidence, not a derived completion ratio.
fn render_job_counts(out: &mut String, job: &api::JobStatus) {
    let pending = job.files_pending();
    for (index, (label, count)) in [
        ("embedded", Some(job.files_embedded)),
        ("skipped", Some(job.files_skipped)),
        ("failed", Some(job.files_failed)),
        ("pending", pending),
        ("deleted", job.files_deleted),
        ("planned embed", job.files_to_embed),
        ("planned delete", job.files_to_delete),
    ]
    .into_iter()
    .enumerate()
    {
        if index > 0 {
            out.push_str("; ");
        }
        write!(out, "{label} ").expect("writing to a String cannot fail");
        match count {
            Some(value) => write!(out, "{value}").expect("writing to a String cannot fail"),
            None => out.push_str("unknown"),
        }
    }
    if let Some(stage) = job.current_stage.as_deref() {
        write!(out, "; stage {}", markdown_code(stage)).expect("writing to a String cannot fail");
    }
    if let Some(rate) = job.operations_per_second {
        write!(out, "; {rate:.2} files/s").expect("writing to a String cannot fail");
    }
}

/// A recorded server job may predate the current local attempt. Preserve its
/// units, outcome and diagnostic without treating it as that attempt's result.
fn render_sync_job(
    out: &mut String,
    checkout: Option<&CoordinatorStatus>,
    job: Option<(&str, &anyhow::Result<api::JobStatus>)>,
) {
    match job {
        Some((id, Ok(status))) => {
            out.push_str("\n### Last recorded server job\n\n");
            if checkout.is_some_and(|local| {
                local.running || local.sync_progress.is_some() || local.last_error.is_some()
                    || matches!(local.first_index, Some(FirstIndexPhase::Registering | FirstIndexPhase::Syncing))
            }) {
                out.push_str("This job may precede the current local attempt.\n\n");
            }
            out.push_str(&render_job(id, status));
        }
        Some((id, Err(error))) => {
            writeln!(
                out,
                "\n### Server job status unknown\n\nLast sync run {}: status could not be read.\n",
                markdown_code(id)
            )
            .expect("writing to a String cannot fail");
            render_fenced(out, &error.to_string(), None);
            out.push_str("\nResolve the reported access/connectivity error, then call `sync_status` again; the job outcome remains unknown.\n");
        }
        None if checkout.is_some_and(|status| status.last_error.is_some()) => out.push_str(
            "\nNo server job queued; the local sync failed before it recorded a job.\n",
        ),
        None if checkout.is_some() => out.push_str(
            "\nNo server job queued yet; local scanning/preparation or retained work may still be pending.\n",
        ),
        None => out.push_str(
            "\nNo server job queued by this MCP session; local progress and checkout freshness are unknown.\n",
        ),
    }
}

/// Local failures and active work take precedence over a previously recorded
/// server job. Neither an HTTP success nor catalog totals prove indexing passed.
pub(super) fn sync_summary(
    checkout: Option<&CoordinatorStatus>,
    job: Option<&api::JobStatus>,
    unavailable: bool,
) -> &'static str {
    let first = checkout.and_then(|status| status.first_index.as_ref());
    if matches!(first, Some(FirstIndexPhase::Failed { .. })) {
        return "**First index failed — retrieval not ready**";
    }
    if checkout.is_some_and(|status| status.paused.is_some()) {
        return "**Local sync paused — this semctl does not sync the checkout**";
    }
    if checkout.is_some_and(|status| status.refusal.is_some()) {
        return "**Local sync stopped — indexed results may be stale**";
    }
    if checkout.is_some_and(|status| status.last_error.is_some()) {
        return "**Local sync failed — indexed results may be stale**";
    }
    if checkout.is_some_and(|status| status.running || status.sync_progress.is_some()) {
        return "**Local sync running — indexing not yet complete**";
    }
    match first {
        Some(FirstIndexPhase::Registering) => {
            return "**First index registering — retrieval not ready**";
        }
        Some(FirstIndexPhase::Syncing) => {
            return "**First index syncing — waiting for local work; retrieval not ready**";
        }
        _ => {}
    }
    let phase = job.map(job_phase);
    if phase == Some(JobPhase::Failed) {
        return "**Server indexing failed — indexed results may be stale**";
    }
    if matches!(first, Some(FirstIndexPhase::Embedding { .. })) {
        if phase == Some(JobPhase::Done) {
            return "**First index awaiting readiness — retrieval not ready**";
        }
        return match job.and_then(|job| job.current_stage.as_deref()) {
            Some("Graph") => "**First index building graph — retrieval not ready**",
            Some("Paused") => "**First index paused — retrieval not ready**",
            _ => "**First index embedding — retrieval not ready**",
        };
    }
    if unavailable {
        return "**Status incomplete — server state unknown**";
    }
    if matches!(phase, Some(JobPhase::Pending | JobPhase::Running)) {
        return match job.and_then(|job| job.current_stage.as_deref()) {
            Some("Graph") => "**Server building graph — not yet complete**",
            Some("Paused") => "**Server indexing paused — not yet complete**",
            _ if phase == Some(JobPhase::Running) => {
                "**Server indexing running — not yet complete**"
            }
            _ => "**Server indexing queued — not yet complete**",
        };
    }
    if checkout.is_some_and(|status| status.pending_triggers > 0 || status.trigger_overflow) {
        return "**Local sync pending — indexed results may be stale**";
    }
    if matches!(first, Some(FirstIndexPhase::Ready)) {
        return "**Ready** · Retrieval available; checkout freshness not established";
    }
    if phase == Some(JobPhase::Done) {
        return "**Last server job done** · Checkout freshness not established";
    }
    UNKNOWN_SUMMARY
}

pub(super) fn first_index_line(phase: &FirstIndexPhase) -> String {
    match phase {
        FirstIndexPhase::Failed { .. } => "First index: failed".into(),
        _ => format!("First index: {}", markdown_code(&phase.to_string())),
    }
}

/// Reuse the engine's milestones and authoritative upload-batch counters.
pub(super) fn current_sync_line(progress: &SyncProgress) -> String {
    format!("Current sync: {progress}")
}

/// Before its own first sync completes (a fresh `semctl mcp` on an indexed
/// checkout), the session has no job evidence. The server's persisted catalog
/// then answers: every file settled (embedded or skipped) with none pending or
/// failed is an indexed copy.
fn headline(
    checkout: Option<&CoordinatorStatus>,
    job: Option<&api::JobStatus>,
    unavailable: bool,
    totals: &anyhow::Result<CatalogTotals>,
) -> &'static str {
    let summary = sync_summary(checkout, job, unavailable);
    if summary != UNKNOWN_SUMMARY {
        return summary;
    }
    match totals {
        Ok(totals)
            if totals.files > 0
                && totals.counts.embedded + totals.counts.skipped == u64::from(totals.files) =>
        {
            "**Indexed** · Server copy complete; checkout freshness not established"
        }
        _ => summary,
    }
}

const UNKNOWN_SUMMARY: &str = "**Indexing state unknown — no completion reported**";

async fn catalog_totals(client: &Client, codebase_id: &str) -> anyhow::Result<CatalogTotals> {
    let mut page = 0u32;
    let mut bytes = 0i64;
    let mut counts = api::CatalogCounts::default();
    loop {
        let p = fetch_files_page(client, codebase_id, page, FILES_PAGE_MAX).await?;
        let got = p.items.len();
        let files = p.total;
        for file in &p.items {
            bytes = bytes.saturating_add(file.size.max(0));
            counts.add(file);
        }
        page += 1;
        if got == 0 || page.saturating_mul(FILES_PAGE_MAX) >= files {
            return Ok(CatalogTotals {
                files,
                bytes,
                counts,
            });
        }
    }
}
