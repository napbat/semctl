//! Shared execution pipeline for the `code` tool.
//!
//! MCP sessions (`McpServer::code`), daemon RPC requests (`Request::Code`),
//! and standalone CLI runs (`semctl code`) all execute through this module.
//! Every caller shares the same checkout resolution, first-index readiness
//! wait, partial-answer qualification, coordinator-cached freshness, and
//! update notice handling.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use tracing::{debug, info, warn};

use super::model::{CodeMetrics, CodeRequest};
use super::{LiveTarget, qualify_partial_text, resolve_fixture_root, run_code, run_live_code};
use crate::client::{self, Client, PartialAnswer};
use crate::codebase::selector::{self, Selector};
use crate::engine::Engine;
use crate::engine::coordinator::CheckoutCoordinator;
use crate::engine::registry::{CheckoutKey, CoordinatorLease};
use crate::mcp::budget::{CallBudget, call_budget};
use crate::mcp::freshness::{Freshness, resolve_freshness};
use crate::mcp::readiness::{wait_for_codebase, wait_for_gate};
use crate::mcp::selector_error;
use crate::query::{FailureKind, ToolError};
use crate::session::SessionContext;

/// Whether one-shot execution runs inside the shared daemon or in an ephemeral
/// standalone CLI process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExecutionMode {
    /// Shared long-lived daemon: reuse warm coordinators and attach new
    /// checkouts so realtime watching and freshness caching stay active.
    Shared,
    /// Ephemeral standalone CLI process: skip starting background watchers and
    /// sync loops that would be torn down immediately on exit.
    Standalone,
}

/// Input parameters for one `code` execution.
#[derive(Debug, Clone)]
pub(crate) struct CodeInput {
    /// TypeScript or JavaScript program source.
    pub(crate) js: String,
    /// Optional output token cap.
    pub(crate) budget: Option<u32>,
    /// Optional codebase id or indexed local directory selector.
    pub(crate) codebase: Option<String>,
}

/// Complete rendered output and metadata of one `code` execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CodeExecution {
    /// Rendered answer text (already qualified when `warnings` is non-empty).
    pub(crate) text: String,
    /// Partial-answer warning lines without the `note: ` prefix.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) warnings: Vec<String>,
    /// Index freshness of the queried checkout, when local and known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) freshness: Option<Freshness>,
    /// Whether the answer is complete (no warnings, no budget cut, and current index).
    pub(crate) complete: bool,
    /// Optional one-line update notice when a newer `semctl` release exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) update_note: Option<String>,
    /// Execution metrics for diagnostics and `--json` output.
    pub(crate) metrics: CodeMetrics,
}

impl CodeExecution {
    /// Render plain text for CLI stdout, matching MCP text blocks.
    pub(crate) fn render_plain_text(&self) -> String {
        let mut out = self.text.clone();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        if let Some(note) = &self.update_note {
            let _ = writeln!(out, "{note}");
        }
        for warning in &self.warnings {
            let _ = writeln!(out, "note: {warning}");
        }
        if let Some(footer) = self.freshness.as_ref().and_then(Freshness::footer) {
            let _ = writeln!(out, "{footer}");
        }
        out
    }
}

/// Execute one one-shot `code` request against the shared [`Engine`].
///
/// Used by the daemon's `Request::Code` handler ([`ExecutionMode::Shared`])
/// and by standalone `semctl code` ([`ExecutionMode::Standalone`]).
pub(crate) async fn execute(
    context: &SessionContext,
    engine: &Arc<Engine>,
    input: CodeInput,
    mode: ExecutionMode,
) -> Result<CodeExecution, ToolError> {
    let deadline = context.tool_deadline;
    let budget = call_budget(Instant::now(), deadline);
    match budget
        .run(Box::pin(execute_inner(
            context, engine, input, mode, &budget,
        )))
        .await
    {
        Ok(result) => result,
        Err(_elapsed) => Err(ToolError::new(
            "code",
            FailureKind::Unavailable,
            format!(
                "no answer within the {} s call deadline",
                deadline.as_secs()
            ),
        )),
    }
}

async fn execute_inner(
    context: &SessionContext,
    engine: &Arc<Engine>,
    input: CodeInput,
    mode: ExecutionMode,
    budget: &CallBudget,
) -> Result<CodeExecution, ToolError> {
    if context.code_fixture.is_some() {
        return execute_fixture(context, engine, &input, None).await;
    }

    let base = client::from_context(
        context,
        engine.transport(),
        Some(engine.scheduler().remote_permits()),
    )
    .map_err(|error| ToolError::new("code", FailureKind::Unavailable, format!("{error:#}")))?;

    let (client, fallback_root, lease) = resolve_live(
        context,
        engine,
        &base,
        input.codebase.as_deref(),
        mode,
        budget,
    )
    .await?;
    let coordinator = lease.as_ref().map(|held| held.coordinator().clone());
    let ready = Box::pin(await_first_index(
        engine,
        &base,
        client.codebase_raw().map(str::to_owned),
        coordinator.clone(),
        mode,
        budget,
    ));
    let target = LiveTarget {
        client,
        fallback_root,
        coordinator,
        ready,
    };
    let request = CodeRequest::new(input.js, input.budget);
    execute_live_resolved(context, engine, &base, target, budget, request).await
}

/// Execute one offline fixture `code` call against `engine`'s fixture cache.
pub(crate) async fn execute_fixture(
    context: &SessionContext,
    engine: &Arc<Engine>,
    input: &CodeInput,
    fallback_dir: Option<PathBuf>,
) -> Result<CodeExecution, ToolError> {
    let fixture_path = context.code_fixture.as_ref().ok_or_else(|| {
        ToolError::new(
            "code",
            FailureKind::InvalidArgument,
            "no fixture path configured",
        )
    })?;
    let selector = input
        .codebase
        .as_deref()
        .or(context.codebase.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let root = if selector.is_some() {
        resolve_fixture_root(&context.cwd, selector)
    } else if let Some(dir) = fallback_dir {
        dir
    } else {
        context.cwd.clone()
    };
    let backend = engine
        .load_fixture(fixture_path.clone(), context.code_simulate_rtt)
        .await
        .map_err(|error| {
            ToolError::new(
                "code",
                FailureKind::InvalidArgument,
                format!("failed to load fixture: {error:#}"),
            )
        })?;
    let request = CodeRequest::new(input.js.clone(), input.budget);
    let output = Box::pin(run_code(root, backend.as_ref(), request, Vec::new())).await?;
    let complete = !is_cut(&output.text);
    Ok(CodeExecution {
        text: output.text,
        warnings: Vec::new(),
        freshness: None,
        complete,
        update_note: None,
        metrics: output.metrics,
    })
}

/// Run a resolved live `code` call and assemble warnings, freshness, and notes.
///
/// Both `McpServer::code` and [`execute`] call this function so MCP, daemon
/// IPC, and standalone CLI produce identical semantics.
pub(crate) async fn execute_live_resolved(
    context: &SessionContext,
    engine: &Arc<Engine>,
    base: &Client,
    mut target: LiveTarget<'_>,
    budget: &CallBudget,
    request: CodeRequest,
) -> Result<CodeExecution, ToolError> {
    let client = target.client.clone();
    let coordinator = target.coordinator.clone();
    target.client = budget.for_call(target.client);
    let mut output = Box::pin(run_live_code(target, request)).await?;
    let mut partial = budget.take_partial_answers();
    if let Some(coordinator) = &coordinator
        && partial.iter().any(PartialAnswer::needs_local_sync)
        && let Some(progress) = coordinator.status().await.sync_progress
    {
        for answer in &mut partial {
            answer.set_local_sync(&progress);
        }
    }
    if !partial.is_empty() {
        output.text = qualify_partial_text(&output.text);
    }
    let warnings: Vec<String> = partial.iter().map(ToString::to_string).collect();
    let freshness = match &coordinator {
        Some(coordinator) => {
            resolve_freshness(coordinator, &budget.for_call(base.clone()), &client).await
        }
        None => None,
    };
    let update_note = if context.update_check {
        engine.update_note().lock().await.take()
    } else {
        None
    };
    let complete = warnings.is_empty()
        && !is_cut(&output.text)
        && freshness.as_ref().and_then(Freshness::footer).is_none();
    Ok(CodeExecution {
        text: output.text,
        warnings,
        freshness,
        complete,
        update_note,
        metrics: output.metrics,
    })
}

/// Resolve the target codebase client, local fallback root, and optional
/// coordinator lease for a one-shot live `code` request. It does not wait for
/// a first index to complete: see [`await_first_index`].
async fn resolve_live(
    context: &SessionContext,
    engine: &Arc<Engine>,
    base: &Client,
    codebase_arg: Option<&str>,
    mode: ExecutionMode,
    budget: &CallBudget,
) -> Result<(Client, PathBuf, Option<CoordinatorLease>), ToolError> {
    let explicit = codebase_arg.map(str::trim).filter(|s| !s.is_empty());
    if let Some(raw) = explicit {
        return resolve_explicit_selector(context, engine, base, raw, mode, budget).await;
    }
    if let Some(pinned) = base.codebase_raw() {
        return resolve_pinned(context, engine, base, pinned, mode, budget).await;
    }
    resolve_launch_checkout(context, engine, base, mode, budget).await
}

/// Wait for the first index of the resolved checkout. A codebase without a
/// leased checkout waits for each first index of that codebase in the engine.
async fn await_first_index(
    engine: &Arc<Engine>,
    base: &Client,
    codebase_id: Option<String>,
    coordinator: Option<Arc<CheckoutCoordinator>>,
    mode: ExecutionMode,
    budget: &CallBudget,
) -> Result<(), ToolError> {
    if let Some(coordinator) = coordinator {
        return match coordinator.gate().await {
            Some(gate) => wait_for_gate(&gate, budget)
                .await
                .map_err(|not_ready| not_ready.into_tool_error("code")),
            None => Ok(()),
        };
    }
    match codebase_id {
        Some(id) if mode == ExecutionMode::Shared => {
            await_codebase_gates(engine, base, &id, budget).await
        }
        _ => Ok(()),
    }
}

async fn resolve_explicit_selector(
    context: &SessionContext,
    engine: &Arc<Engine>,
    base: &Client,
    raw: &str,
    mode: ExecutionMode,
    budget: &CallBudget,
) -> Result<(Client, PathBuf, Option<CoordinatorLease>), ToolError> {
    match Selector::parse(&context.cwd, raw).map_err(|error| selector_error("code", error))? {
        Selector::Directory(dir) => {
            resolve_directory_checkout(context, engine, base, &dir, mode, budget).await
        }
        Selector::Id(id) => resolve_explicit_id(context, engine, base, &id, mode, budget).await,
    }
}

async fn resolve_pinned(
    context: &SessionContext,
    engine: &Arc<Engine>,
    base: &Client,
    pinned: &str,
    mode: ExecutionMode,
    budget: &CallBudget,
) -> Result<(Client, PathBuf, Option<CoordinatorLease>), ToolError> {
    match Selector::parse(&context.cwd, pinned).map_err(|error| selector_error("code", error))? {
        Selector::Directory(dir) => {
            resolve_directory_checkout(context, engine, base, &dir, mode, budget).await
        }
        Selector::Id(_) => {
            let client = attach_local_root(base.clone(), &context.cwd);
            let lease = attach_client_checkout(context, engine, &client, mode).await;
            let fallback = launch_dir(&context.cwd).await;
            Ok((client, fallback, lease))
        }
    }
}

async fn resolve_explicit_id(
    context: &SessionContext,
    engine: &Arc<Engine>,
    base: &Client,
    id: &str,
    mode: ExecutionMode,
    budget: &CallBudget,
) -> Result<(Client, PathBuf, Option<CoordinatorLease>), ToolError> {
    match budget
        .for_call(base.clone())
        .get_opt::<client::api::CodebaseSummary>(&format!("/v1/codebases/{id}"))
        .await
    {
        Ok(Some(_)) => {
            let client = attach_local_root(base.clone().with_codebase(id.to_owned()), &context.cwd);
            let lease = attach_client_checkout(context, engine, &client, mode).await;
            let fallback = launch_dir(&context.cwd).await;
            Ok((client, fallback, lease))
        }
        Ok(None) => Err(ToolError::new(
            "code",
            FailureKind::InvalidArgument,
            format!(
                "codebase `{id}` was not found or is not accessible. Pass an immutable \
                 codebase ID or a local directory path"
            ),
        )),
        Err(error) => Err(ToolError::from_client(
            "code",
            &error.context(format!("can't resolve codebase id `{id}`")),
        )),
    }
}

async fn resolve_directory_checkout(
    context: &SessionContext,
    engine: &Arc<Engine>,
    base: &Client,
    dir: &Path,
    mode: ExecutionMode,
    budget: &CallBudget,
) -> Result<(Client, PathBuf, Option<CoordinatorLease>), ToolError> {
    let root = crate::codebase::working_copy_root(dir).await;
    if mode == ExecutionMode::Shared
        && let Some((client, lease)) = warm_checkout(engine, base, &root, budget).await?
    {
        return Ok((client, root, Some(lease)));
    }
    let selected = selector::resolve_directory(&budget.for_call(base.clone()), &root)
        .await
        .map_err(|error| selector_error("code", error))?;
    let client = base
        .clone()
        .with_codebase(selected.id)
        .with_local_root(Some(selected.root.clone()));
    let lease = attach_client_checkout(context, engine, &client, mode).await;
    Ok((client, selected.root, lease))
}

async fn resolve_launch_checkout(
    context: &SessionContext,
    engine: &Arc<Engine>,
    base: &Client,
    mode: ExecutionMode,
    budget: &CallBudget,
) -> Result<(Client, PathBuf, Option<CoordinatorLease>), ToolError> {
    let dir = launch_dir(&context.cwd).await;
    if mode == ExecutionMode::Shared
        && let Some((client, lease)) = warm_checkout(engine, base, &dir, budget).await?
    {
        return Ok((client, dir, Some(lease)));
    }

    match crate::auth::load_tokens(&context.credentials) {
        Ok(None) => {
            return Err(ToolError::new(
                "code",
                FailureKind::Unavailable,
                "not logged in — run `semctl auth login`, then just retry (no reconnect needed)",
            ));
        }
        Err(error) => {
            return Err(ToolError::new(
                "code",
                FailureKind::Unavailable,
                format!("can't read stored credentials: {error:#}"),
            ));
        }
        Ok(Some(_)) => {}
    }

    let id = match crate::codebase::resolve(&budget.for_call(base.clone()), &dir).await {
        Ok(Some(resolved)) => {
            info!(
                codebase = %resolved.id,
                matched_by = resolved.how,
                dir = %dir.display(),
                "resolved codebase"
            );
            resolved.id
        }
        Ok(None) => {
            return Err(ToolError::new(
                "code",
                FailureKind::Unavailable,
                format!(
                    "this folder isn't indexed as a semctl codebase. Do not index it \
                     automatically: ask the user to opt in, then call `index_codebase` \
                     (path `{}`). You can also pass an already-indexed directory path or \
                     codebase ID in `code`'s `codebase` argument",
                    dir.display()
                ),
            ));
        }
        Err(error) => {
            return Err(ToolError::from_client(
                "code",
                &error.context("can't reach the semctx server, or it rejected the request"),
            ));
        }
    };

    let client = attach_local_root(base.clone().with_codebase(id), &context.cwd);
    let lease = attach_client_checkout(context, engine, &client, mode).await;
    Ok((client, dir, lease))
}

/// Reuse a warm coordinator for `(base, root)` if one already exists in the
/// engine registry. A first index that still registers its codebase is waited
/// for, because no request can name the codebase before.
async fn warm_checkout(
    engine: &Arc<Engine>,
    base: &Client,
    root: &Path,
    budget: &CallBudget,
) -> Result<Option<(Client, CoordinatorLease)>, ToolError> {
    let key = CheckoutKey::for_client(base, root.to_path_buf()).await;
    let Some(lease) = engine.registry().lease_existing(&key) else {
        return Ok(None);
    };
    let mut registered = None;
    if let Some(gate) = lease.coordinator().gate().await {
        wait_for_codebase(&gate, budget)
            .await
            .map_err(|not_ready| not_ready.into_tool_error("code"))?;
        registered = gate.codebase().await;
    }
    let status = lease.coordinator().status().await;
    if status.refusal.is_some() {
        return Ok(None);
    }
    let Some(id) = status.codebase_id.or(registered) else {
        return Ok(None);
    };
    let client = base
        .clone()
        .with_codebase(id)
        .with_local_root(Some(lease.coordinator().root().to_path_buf()));
    Ok(Some((client, lease)))
}

/// Lease the coordinator of the local checkout of `client`. A standalone
/// process, or a client without a checkout, has none.
async fn attach_client_checkout(
    context: &SessionContext,
    engine: &Arc<Engine>,
    client: &Client,
    mode: ExecutionMode,
) -> Option<CoordinatorLease> {
    if mode == ExecutionMode::Standalone {
        return None;
    }
    let root = client.local_root()?;
    engine
        .registry()
        .attach(client.clone(), root.to_path_buf(), context.resync_secs)
        .await
        .inspect_err(|reason| {
            warn!(root = %root.display(), %reason, "could not keep this checkout in sync");
        })
        .ok()
}

/// Wait on any first-index gate in the shared engine registry that matches
/// `codebase_id` under the same server, tenant, and credential scope.
async fn await_codebase_gates(
    engine: &Arc<Engine>,
    base: &Client,
    codebase_id: &str,
    budget: &CallBudget,
) -> Result<(), ToolError> {
    let probe = CheckoutKey::for_client(base, PathBuf::new()).await;
    for coordinator in engine.registry().coordinators() {
        if !coordinator.key().same_scope_as(&probe) {
            continue;
        }
        if coordinator.codebase_id().await.as_deref() != Some(codebase_id) {
            continue;
        }
        if let Some(gate) = coordinator.gate().await {
            wait_for_gate(&gate, budget)
                .await
                .map_err(|not_ready| not_ready.into_tool_error("code"))?;
        }
    }
    Ok(())
}

async fn launch_dir(cwd: &Path) -> PathBuf {
    let canonical = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    crate::codebase::working_copy_root(&canonical).await
}

fn attach_local_root(client: Client, cwd: &Path) -> Client {
    let client = client.with_cached_local_root(Some(cwd));
    if let Some(root) = client.local_root() {
        debug!(root = %root.display(), "hit paths absolutized against local checkout");
    }
    client
}

/// Whether rendered `code` text hit its output token cap.
pub(crate) fn is_cut(text: &str) -> bool {
    text.contains("\nCUT\n") || text.ends_with("\nCUT")
}
