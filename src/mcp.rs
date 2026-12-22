//! `semctl mcp` — MCP stdio server.
//!
//! Exposes the server's code-retrieval endpoints as MCP tools so an
//! editor / agent (Claude Code, etc.) can search and navigate the
//! indexed codebase. Each tool is a thin shim over [`crate::query`], which
//! delegates to the shared HTTP [`Client`]. Auth is whatever
//! `semctl auth login` stashed in the credentials file — the MCP host launches
//! `semctl mcp` and inherits that session.
//!
//! Retrieval bodies live in [`crate::query`]. Symbolic edit tools also consume
//! the server's immutable plan through [`crate::editing`] and apply it to the
//! bound checkout in the same approved MCP action.
//!
//! Nothing here owns a checkout. Keeping a working copy indexed belongs to
//! [`crate::engine`], which owns one coordinator per checkout for the whole
//! process. A session holds a lease on each checkout it uses, and that set of
//! leases is also what its first-index readiness waits on.

use anyhow::Result;
use rmcp::handler::server::router::tool::ToolRouter;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use tokio::sync::{Mutex, OnceCell, RwLock};
use tracing::{debug, info, warn};

use crate::cli::Cli;
use crate::client::{self, Client};
use crate::codebase::selector::{self, Selector, SelectorError};
use crate::engine::coordinator::{CoordinatorStatus, Trigger};
use crate::engine::registry::CheckoutKey;
use crate::engine::{Engine, EngineSettings};
use crate::query::{self, FailureKind, ToolError};
use crate::session::SessionContext;

mod budget;
mod edit_tools;
mod envelope;
mod freshness;
mod handler;
mod indexing;
mod pre_initialize;
pub(crate) mod profile;
pub(crate) mod readiness;
pub(crate) mod registry;
pub(crate) mod steering;
mod sync_notifications;
mod tool_types;
mod tools;

use budget::CallBudget;
use freshness::FreshnessCache;
use profile::ToolSelection;
use readiness::{
    InitialIndexGate, SessionLeases, initial_gate_for_path, ready_for_codebases, wait_for_gate,
};
use sync_notifications::{SyncNotifications, SyncStatusSession};

#[cfg(test)]
mod test_host;
#[cfg(test)]
mod tests;

#[derive(Clone)]
pub struct McpServer {
    shared: Arc<Shared>,
    tool_router: ToolRouter<Self>,
}

/// State shared across handler clones. The codebase binding is resolved lazily
/// and cached here, so a server that started unauthenticated (or before its
/// repo was reachable) self-heals on the first code-tool call after the problem
/// is fixed — e.g. after `semctl auth login` — without the host having to reconnect.
struct Shared {
    /// This session's invocation context. Every per-session value — working
    /// directory, credentials, re-sync interval, update-check choice — is read
    /// from here, never from the process.
    context: SessionContext,
    /// Client with no codebase bound (or the pinned one). Serves `list_domains`
    /// and is the template selected codebase clients are derived from.
    base: Client,
    /// Launch working-copy root we resolve the current codebase against, derived
    /// from `context.cwd`. Registration occurs only through the explicit
    /// `index_codebase` tool.
    ///
    /// Resolved lazily by [`McpServer::dir`]: the resolution spawns a Git
    /// process, and running it during construction held the daemon's attach
    /// answer behind it, which pushed a burst of cold attaches past the
    /// client's handshake deadline.
    dir: OnceCell<PathBuf>,
    /// Codebase pinned up front (`--codebase` / `SEMCTX_CODEBASE` / config).
    /// The launch cwd is never synced into it; a separately cached local root can
    /// still be watched safely.
    pinned: bool,
    /// The codebase-bound client, once resolved. Held across the resolve so
    /// concurrent first calls can't race into a double-registration.
    bound: Mutex<Option<Client>>,
    /// The shared engine. It owns every checkout this process keeps in sync,
    /// so a second session on the same checkout adds a lease and nothing else.
    engine: Arc<Engine>,
    /// The coordinators this session keeps alive. Dropping the map releases
    /// them, and the engine frees a coordinator no session holds any more.
    ///
    /// It is also this session's readiness scope: retrieval tools await the
    /// first-index gates of these checkouts and of no others. `sync_status`
    /// deliberately bypasses the gates so progress remains observable.
    leases: SessionLeases,
    /// Cached server freshness of the last terminal sync job. See
    /// [`McpServer::freshness`].
    freshness: FreshnessCache,
    sync_notifications: Arc<SyncNotifications>,
    /// The tools of this session, decided once when `initialize` names the
    /// client. See [`profile`].
    selection: OnceLock<ToolSelection>,
    /// Whether `tools/list` marks the preloaded tools for Claude Code. Set
    /// once by `initialize`: only for Claude Code, and only when the launch
    /// checkout has a known index, so an unindexed repository costs the
    /// session no schema.
    preload: OnceLock<bool>,
    /// The host of this session, set once by `initialize`.
    client: OnceLock<profile::McpClient>,
    /// The follow-up kinds that this session's results have named.
    follow_ups: steering::FollowUpsNamed,
}

impl McpServer {
    /// Build the server for one session.
    ///
    /// `engine` is shared with every other session in this process. Everything
    /// else here belongs to this session: its client, its launch directory, and
    /// its codebase binding.
    pub(crate) fn new(context: SessionContext, engine: Arc<Engine>) -> Result<Self> {
        let base = client::from_context(
            &context,
            engine.transport(),
            Some(engine.scheduler().remote_permits()),
        )?;
        // Pinned == a codebase was set up front (`--codebase` / `SEMCTX_CODEBASE`
        // / config). The launch directory may be unrelated, so it is never
        // synced into the pinned id. A cached checkout root for that id can
        // still be watched safely.
        let pinned = base.codebase_raw().is_some();
        // The launch working-copy root is deliberately not resolved here. The
        // daemon builds this server before it answers `attached`, so nothing
        // that spawns a process or walks the filesystem may run yet; the
        // first caller of [`Self::dir`] pays that cost instead.
        Ok(Self::assemble(
            context,
            base,
            OnceCell::new(),
            pinned,
            engine,
        ))
    }

    /// The parts of one session, already resolved. Tests use it to serve a
    /// session without reading the configuration or the filesystem.
    #[cfg(test)]
    fn with_parts(
        context: SessionContext,
        base: Client,
        dir: PathBuf,
        pinned: bool,
        engine: Arc<Engine>,
    ) -> Self {
        Self::assemble(context, base, OnceCell::new_with(Some(dir)), pinned, engine)
    }

    /// The one place a server is put together.
    fn assemble(
        context: SessionContext,
        base: Client,
        dir: OnceCell<PathBuf>,
        pinned: bool,
        engine: Arc<Engine>,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                context,
                base,
                dir,
                pinned,
                bound: Mutex::new(None),
                engine,
                leases: RwLock::new(HashMap::new()),
                freshness: Arc::new(Mutex::new(None)),
                sync_notifications: Arc::new(SyncNotifications::default()),
                selection: OnceLock::new(),
                preload: OnceLock::new(),
                client: OnceLock::new(),
                follow_ups: steering::FollowUpsNamed::default(),
            }),
            tool_router: tools::router(),
        }
    }

    /// Tie observers to the connection, even if handler clones outlive it.
    pub(crate) fn sync_status_session(&self) -> SyncStatusSession {
        SyncStatusSession(self.shared.sync_notifications.clone())
    }

    /// This session's launch working-copy root: what the current codebase is
    /// resolved against and, once indexed, auto-synced. Resolved once, on the
    /// first use.
    ///
    /// The resolution canonicalizes the launch directory and asks Git for its
    /// top level, which spawns a process. Deferring it keeps
    /// [`McpServer::new`] cheap, so the daemon's attach answer never waits on
    /// it. The session context always carries a launch directory.
    async fn dir(&self) -> &PathBuf {
        self.shared
            .dir
            .get_or_init(|| async {
                let launch = std::fs::canonicalize(&self.shared.context.cwd)
                    .unwrap_or_else(|_| self.shared.context.cwd.clone());
                crate::codebase::working_copy_root(&launch).await
            })
            .await
    }

    /// The session's base client, for this call only (see
    /// [`CallBudget::for_call`]).
    ///
    /// Use it for a request that this call makes and that nothing keeps. A
    /// client that a watcher or the binding keeps is cloned from `base` itself,
    /// without a deadline or a record.
    fn base_for(&self, budget: &CallBudget) -> Client {
        budget.for_call(self.shared.base.clone())
    }

    fn resolution_for(&self, op: &'static str, budget: &CallBudget) -> Client {
        if op == "current_context" {
            // Selector validation is part of the status probe, not a graph query.
            budget.for_call(self.shared.base.available_snapshot())
        } else {
            self.base_for(budget)
        }
    }

    /// The bound client when this session has one, else the base client, for
    /// this call only. Tools that list or search without a codebase use it.
    async fn bound_or_base(&self, budget: &CallBudget) -> Client {
        let bound = self.shared.bound.lock().await.clone();
        budget.for_call(bound.unwrap_or_else(|| self.shared.base.clone()))
    }

    /// Ask the engine for its one update check, on this session's behalf.
    ///
    /// Every session does this, in both roles: the engine answers the first
    /// caller and reuses the note for the rest.
    pub(crate) fn start_update_check(&self) {
        self.shared.engine.start_update_check(
            self.shared.context.server.clone(),
            self.shared.context.update_check,
        );
    }

    /// Resolve this session's codebase before the first tool call.
    ///
    /// Binding eagerly makes the happy path ready — codebase resolved and the
    /// checkout's reconcile started — before the host asks anything. It is one
    /// round-trip; the heavy walk and upload run in the checkout's
    /// coordinator, so serving still starts promptly.
    ///
    /// It binds without waiting for a first-index gate. The gate belongs to
    /// the checkout's coordinator, which is shared, so waiting here would hold
    /// this session behind another session's embedding and behind a gate that
    /// failed. A tool call still waits: [`Self::bound`] takes the same lock and
    /// reuses this bind, and then waits for readiness on its own behalf.
    ///
    /// Both roles run this as a task of its own and serve at once, so the host
    /// never waits for it. Best effort: on failure the session serves anyway
    /// and the code tools self-heal (see [`Self::bound`]).
    pub(crate) async fn bind_at_startup(&self) {
        let unbounded = CallBudget::unbounded();
        match self.bound_unchecked("bind_at_startup", &unbounded).await {
            Ok(_) if self.shared.pinned => info!(
                "codebase pinned explicitly; launch directory will not be synced into the pinned id"
            ),
            Ok(_) => {}
            Err(error) => {
                let reason = error.summary();
                warn!(%reason, "codebase not bound at startup; code tools will retry on demand");
            }
        }
    }

    /// The one-line "a newer semctl is published" prompt, if this session asked
    /// for the check and the engine found one.
    ///
    /// Taken once: it is a nudge, and repeated search results must not spend
    /// tokens on it. A session that turned the check off never reads it, so it
    /// cannot receive a notice another session asked for.
    async fn update_note(&self) -> Option<String> {
        if !self.shared.context.update_check {
            return None;
        }
        self.shared.engine.update_note().lock().await.take()
    }

    /// The client a code-graph tool should use, resolving the codebase if it
    /// isn't bound yet. A previously indexed folder carries durable consent and
    /// is synced/watched immediately without asking again. A genuinely unindexed
    /// folder is reported and never auto-registered. On failure it returns a
    /// [`ToolError`] whose detail distinguishes "not logged in" from "server
    /// unreachable" from "not indexed". The tool reports that error to the
    /// model. Self-healing: a later call retries from scratch.
    async fn bound(&self, op: &'static str, budget: &CallBudget) -> Result<Client, ToolError> {
        self.await_initial_path(op, self.dir().await, budget)
            .await?;
        let client = self.bound_unchecked(op, budget).await?;
        self.await_initial_client(op, &client, budget).await?;
        Ok(client)
    }

    /// The bound client, without a first-index wait.
    ///
    /// The binding that this server keeps, and that it hands to a watcher, has
    /// no deadline or partial-answer record. Only the returned copy has them.
    async fn bound_unchecked(
        &self,
        op: &'static str,
        budget: &CallBudget,
    ) -> Result<Client, ToolError> {
        // Held across the network round-trips below so concurrent first calls
        // queue and reuse one bind instead of each registering a codebase.
        let mut guard = self.shared.bound.lock().await;
        if let Some(c) = guard.as_ref() {
            return Ok(budget.for_call(c.clone()));
        }

        // Pinned: the codebase is already on `base`. Never associate it with the
        // launch cwd, which may be unrelated; only watch a cached root previously
        // recorded by an explicit index.
        if self.shared.pinned {
            // A pinned selector can be a directory path (`--codebase .`). It
            // resolves with the rules of a per-call selector.
            let c = match self.pinned_directory(op, budget).await? {
                Some(selected) => self
                    .shared
                    .base
                    .clone()
                    .with_codebase(selected.id)
                    .with_local_root(Some(selected.root)),
                None => attach_local_root(self.shared.base.clone(), &self.shared.context.cwd),
            };
            *guard = Some(c.clone());
            drop(guard);
            self.watch_checkout_once(&c).await;
            return Ok(budget.for_call(c));
        }

        let dir = self.dir().await.clone();

        // Honest, local pre-check: an unauthenticated server can't resolve
        // anything, and that failure has nothing to do with the codebase — so
        // say so, rather than the misleading "no codebase for this directory".
        match crate::auth::load_tokens(&self.shared.context.credentials) {
            Ok(None) => {
                return Err(ToolError::new(
                    op,
                    FailureKind::Unavailable,
                    "not logged in — run `semctl auth login`, then just retry (no reconnect needed)",
                ));
            }
            Err(e) => {
                return Err(ToolError::new(
                    op,
                    FailureKind::Unavailable,
                    format!("can't read stored credentials: {e:#}"),
                ));
            }
            Ok(Some(_)) => {}
        }

        // Authenticated: resolve against the server without registering on a
        // clean miss. Registration is reserved for the explicit index tool.
        let id = match crate::codebase::resolve(&self.resolution_for(op, budget), &dir).await {
            Ok(Some(r)) => {
                info!(codebase = %r.id, matched_by = r.how, dir = %dir.display(), "resolved codebase");
                r.id
            }
            // Not indexed: report it, don't silently register + upload. Indexing
            // is an explicit `semctl index`; a parent is used only when declared
            // an umbrella root (see `Config::cached_codebase_for`).
            Ok(None) => {
                return Err(ToolError::new(
                    op,
                    FailureKind::Unavailable,
                    format!(
                        "this folder isn't indexed as a semctl codebase. Do not index it \
                         automatically: ask the user to opt in, then call `index_codebase` \
                         (path `{}`). You can also pass an already-indexed directory path or \
                         codebase ID in any codebase-scoped tool's `codebase` argument",
                        dir.display()
                    ),
                ));
            }
            Err(e) => {
                return Err(ToolError::from_client(
                    op,
                    &e.context("can't reach the semctx server, or it rejected the request"),
                ));
            }
        };

        let client = attach_local_root(
            self.shared.base.clone().with_codebase(id),
            &self.shared.context.cwd,
        );
        *guard = Some(client.clone());
        // Watcher ownership takes the index registry lock. Do not retain the
        // binding lock while another index may need it to finish registration.
        drop(guard);
        // An umbrella root can differ from the launch directory. Start watching
        // the bound checkout only after resolution succeeds, including after a
        // login performed while this MCP server was already running.
        self.watch_checkout_once(&client).await;
        Ok(budget.for_call(client))
    }

    /// Resolve an optional per-call selector. Omitted means the launch/current
    /// codebase. An already-indexed directory is prior consent: resolve it without
    /// prompting or registering, then watch it for the rest of the session.
    /// Anything else is treated as a codebase id; when that id has a cached local
    /// checkout, that checkout is watched too.
    async fn client_for(
        &self,
        op: &'static str,
        selector: Option<&str>,
        budget: &CallBudget,
    ) -> Result<Client, ToolError> {
        let Some(raw) = selector.map(str::trim).filter(|s| !s.is_empty()) else {
            let client = self.bound(op, budget).await?;
            budget.observe_subject(&client);
            return Ok(client);
        };
        let client = match Selector::parse(&self.shared.context.cwd, raw)
            .map_err(|e| selector_error(op, e))?
        {
            Selector::Directory(dir) => {
                let dir = crate::codebase::working_copy_root(&dir).await;
                self.await_initial_path(op, &dir, budget).await?;
                self.client_for_directory(op, &dir, budget).await?
            }
            Selector::Id(_) => self.client_for_unchecked(op, Some(raw), budget).await?,
        };
        self.await_initial_client(op, &client, budget).await?;
        budget.observe_subject(&client);
        Ok(client)
    }

    /// [`Self::client_for`], answering about the copy `copy` names.
    ///
    /// `"canonical"` asks about what the project publishes; `"checkout"` and
    /// nothing ask about the checkout this MCP is running in, which is the
    /// tree the caller is looking at. Another value is an ignored argument.
    async fn client_for_copy(
        &self,
        op: &'static str,
        selector: Option<&str>,
        copy: Option<&str>,
        budget: &CallBudget,
    ) -> Result<Client, ToolError> {
        let canonical = budget.choice(&query::choices::COPY, copy) == Some("canonical");
        let client = self.client_for(op, selector, budget).await?;
        if !canonical {
            return Ok(client);
        }
        // The published copy is not the checkout, so the checkout's freshness
        // does not describe it.
        let client = client.for_canonical();
        budget.observe_subject(&client);
        Ok(client)
    }

    /// Resolve a selector without waiting for first-index readiness. Only status
    /// calls use this; retrieval calls must go through [`Self::client_for`].
    async fn client_for_unchecked(
        &self,
        op: &'static str,
        selector: Option<&str>,
        budget: &CallBudget,
    ) -> Result<Client, ToolError> {
        let Some(raw) = selector.map(str::trim).filter(|s| !s.is_empty()) else {
            return self.bound_unchecked(op, budget).await;
        };
        let id = match Selector::parse(&self.shared.context.cwd, raw)
            .map_err(|e| selector_error(op, e))?
        {
            Selector::Directory(dir) => return self.client_for_directory(op, &dir, budget).await,
            Selector::Id(id) => id,
        };
        let raw = id.as_str();

        match self
            .resolution_for(op, budget)
            .get_opt::<client::api::CodebaseSummary>(&format!("/v1/codebases/{raw}"))
            .await
        {
            Ok(Some(_)) => {
                let client = attach_local_root(
                    self.shared.base.clone().with_codebase(raw.to_string()),
                    &self.shared.context.cwd,
                );
                self.watch_checkout_once(&client).await;
                Ok(budget.for_call(client))
            }
            Ok(None) => Err(ToolError::new(
                op,
                FailureKind::InvalidArgument,
                format!(
                    "codebase `{raw}` was not found or is not accessible. Pass an immutable \
                     codebase ID or a local directory path; list_codebases shows the IDs you can use"
                ),
            )),
            Err(e) => Err(ToolError::from_client(
                op,
                &e.context(format!("can't resolve codebase id `{raw}`")),
            )),
        }
    }

    /// The client of the indexed codebase that holds `dir`, a canonical
    /// directory. The local checkout that holds `dir` is watched for the rest
    /// of the session. Using the MCP launch directory instead could watch and
    /// sync another checkout.
    async fn client_for_directory(
        &self,
        op: &'static str,
        dir: &Path,
        budget: &CallBudget,
    ) -> Result<Client, ToolError> {
        let selected = selector::resolve_directory(&self.resolution_for(op, budget), dir)
            .await
            .map_err(|e| selector_error(op, e))?;
        let client = self
            .shared
            .base
            .clone()
            .with_codebase(selected.id)
            .with_local_root(Some(selected.root.clone()));
        self.watch_once(client.clone(), selected.root).await;
        Ok(budget.for_call(client))
    }

    /// The codebase of a pinned selector that names a directory. `None` when
    /// the pinned selector is a codebase id.
    async fn pinned_directory(
        &self,
        op: &'static str,
        budget: &CallBudget,
    ) -> Result<Option<selector::Selected>, ToolError> {
        let Some(raw) = self.shared.base.codebase_raw() else {
            return Ok(None);
        };
        match Selector::parse(&self.shared.context.cwd, raw).map_err(|e| selector_error(op, e))? {
            Selector::Id(_) => Ok(None),
            Selector::Directory(dir) => {
                selector::resolve_directory(&self.resolution_for(op, budget), &dir)
                    .await
                    .map(Some)
                    .map_err(|e| selector_error(op, e))
            }
        }
    }

    /// Different checkouts can share a codebase id. A bound checkout waits for
    /// its own gate; a rootless request waits for all matching checkouts.
    async fn await_initial_client(
        &self,
        op: &'static str,
        client: &Client,
        budget: &CallBudget,
    ) -> Result<(), ToolError> {
        if let Some(root) = client.local_root() {
            self.await_initial_path(op, root, budget).await
        } else if let Some(id) = client.codebase_raw() {
            self.await_initial_codebase(op, id, budget).await
        } else {
            Ok(())
        }
    }

    /// Wait for the first index of the checkout at `dir`, when this session
    /// holds one. Under a bounded `budget` the wait is short, and a first index
    /// that is still running is an [`FailureKind::IndexPending`] error.
    async fn await_initial_path(
        &self,
        op: &'static str,
        dir: &Path,
        budget: &CallBudget,
    ) -> Result<(), ToolError> {
        let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        let gate = initial_gate_for_path(&self.shared.leases, &dir).await;
        match gate {
            Some(gate) => wait_for_gate(&gate, budget)
                .await
                .map_err(|not_ready| not_ready.into_tool_error(op)),
            None => Ok(()),
        }
    }

    async fn await_initial_codebase(
        &self,
        op: &'static str,
        id: &str,
        budget: &CallBudget,
    ) -> Result<(), ToolError> {
        ready_for_codebases(&self.shared.leases, &[id.to_string()], budget)
            .await
            .map(|_| ())
            .map_err(|not_ready| not_ready.into_tool_error(op))
    }

    /// Watch the checkout whose source identity the client sends with requests.
    async fn watch_checkout_once(&self, client: &Client) {
        if let Some(root) = client.local_root() {
            self.watch_once(client.clone(), root.to_path_buf()).await;
        }
    }

    /// Keep one canonical local root in sync for the rest of this session.
    ///
    /// The engine owns the coordinator, so this only adds a lease. Calling it
    /// again for the same checkout is free, and a checkout another session
    /// already attached keeps its warm cache and its existing watch.
    async fn watch_once(&self, client: Client, dir: PathBuf) {
        if client.codebase_raw().is_none() {
            return;
        }
        if let Err(reason) = self.attach(client, dir.clone()).await {
            warn!(root = %dir.display(), %reason, "could not keep this checkout in sync");
        }
    }

    /// Take a lease on `dir`'s coordinator and keep it with this session.
    async fn attach(
        &self,
        client: Client,
        dir: PathBuf,
    ) -> std::result::Result<CheckoutKey, String> {
        let lease = self
            .shared
            .engine
            .registry()
            .attach(client, dir, self.shared.context.resync_secs)
            .await?;
        let key = lease.key().clone();
        // A second lease on the same checkout is dropped here, which releases
        // it again: one session holds one lease per checkout.
        let mut leases = self.shared.leases.write().await;
        let lease = leases.entry(key.clone()).or_insert(lease);
        self.shared.sync_notifications.observe(lease.coordinator());
        Ok(key)
    }

    /// Claim `dir` for a first index and return the gate to report it through.
    ///
    /// The gate exists before the codebase is registered on the server, so a
    /// retrieval call that arrives during registration has something to wait on.
    async fn watch_first_once(
        &self,
        client: Client,
        dir: PathBuf,
    ) -> std::result::Result<Arc<InitialIndexGate>, String> {
        let (lease, gate) = self
            .shared
            .engine
            .registry()
            .attach_first_index(client, dir, self.shared.context.resync_secs)
            .await?;
        let key = lease.key().clone();
        let mut leases = self.shared.leases.write().await;
        let lease = leases.entry(key).or_insert(lease);
        self.shared.sync_notifications.observe(lease.coordinator());
        Ok(gate)
    }

    /// The coordinator this session leases for `client`, as a status snapshot.
    ///
    /// A client with a local root names its checkout exactly. A pinned client
    /// without one can only be answered by codebase: any leased coordinator
    /// bound to that id reports on the same index.
    async fn checkout_status(&self, client: &Client) -> Option<CoordinatorStatus> {
        let leases = self.shared.leases.read().await;
        if let Some(root) = client.local_root() {
            let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
            for lease in leases.values() {
                if lease.coordinator().root() == root {
                    return Some(lease.coordinator().status().await);
                }
            }
        }
        let codebase_id = client.codebase_raw()?;
        for lease in leases.values() {
            if lease.coordinator().codebase_id().await.as_deref() == Some(codebase_id) {
                return Some(lease.coordinator().status().await);
            }
        }
        None
    }

    /// Whether this session keeps a checkout of `client`'s codebase in sync.
    /// An edit then lands in an index that is already being reconciled.
    async fn watcher_active(&self, client: &Client) -> bool {
        let Some(codebase_id) = client.codebase_raw() else {
            return false;
        };
        let leases = self.shared.leases.read().await;
        for lease in leases.values() {
            if lease.coordinator().codebase_id().await.as_deref() == Some(codebase_id) {
                return true;
            }
        }
        false
    }

    /// Ask every checkout this session leases for `client`'s codebase to
    /// reconcile now.
    async fn trigger_sync(&self, client: &Client) {
        let Some(codebase_id) = client.codebase_raw() else {
            return;
        };
        let leases = self.shared.leases.read().await;
        for lease in leases.values() {
            if lease.coordinator().codebase_id().await.as_deref() == Some(codebase_id) {
                lease.coordinator().trigger(Trigger::Explicit);
            }
        }
    }
}

/// Resolve a path to a canonical directory for `op`. A relative path resolves
/// against the session's working directory, not against the process working
/// directory. One process can serve sessions invoked from different
/// directories, and it must never move its own.
fn canonical_directory(op: &'static str, cwd: &Path, path: &Path) -> Result<PathBuf, ToolError> {
    selector::canonical_directory(cwd, path).map_err(|e| selector_error(op, e))
}

/// The tool failure of a selector that names no usable codebase.
fn selector_error(op: &'static str, error: SelectorError) -> ToolError {
    match error {
        SelectorError::Lookup { dir, source } => ToolError::from_client(
            op,
            &source.context(format!("can't resolve codebase for {}", dir.display())),
        ),
        SelectorError::NotIndexed(dir) => ToolError::new(
            op,
            FailureKind::Unavailable,
            format!(
                "{} isn't indexed. Do not index it automatically: ask the user to opt in, then \
                 call `index_codebase` with that path",
                dir.display()
            ),
        ),
        error @ (SelectorError::Unreadable { .. }
        | SelectorError::NotDirectory(_)
        | SelectorError::InvalidId(_)) => {
            ToolError::new(op, FailureKind::InvalidArgument, error.to_string())
        }
    }
}

/// Entry point for the `semctl mcp` subcommand. Builds an authenticated
/// client, serves the tool surface over stdio, and blocks until the
/// host disconnects.
///
/// When no codebase is set explicitly (`SEMCTX_CODEBASE` / `--codebase`), it's
/// resolved from the host's launch directory cache; a cached *parent* counts
/// only when declared an umbrella root, and an unindexed folder resolves to
/// nothing so the startup hook/tools ask for user opt-in to `index_codebase`
/// rather than guessing by Git remote/name or auto-registering it (see
/// `bound`). A resolved codebase is then kept indexed by the engine's
/// coordinator for that checkout (see [`crate::engine::coordinator`]).
///
/// We do NOT abort the process when that binding fails. A failure (not logged
/// in, server down) is reported honestly by the code tools and retried on a
/// later call — meanwhile `list_domains` and code tools with an explicit codebase
/// selector work the moment auth is healthy, so killing the server would throw
/// those away too. Logs go to stderr (via the `tracing` subscriber); stdout is the
/// JSON-RPC channel and must stay clean.
pub async fn run(cli: &Cli, flags: profile::McpToolFlags) -> Result<()> {
    // The one place this process reads itself. Everything below takes the
    // session's values from `context`.
    let context = SessionContext::from_process(cli)?.with_tool_flags(flags);
    // One engine per process. In standalone mode it serves exactly one session;
    // the type and the ownership are the same either way.
    let engine = Engine::new(EngineSettings::from_environment())?;
    let server = McpServer::new(context, engine)?;
    let _sync_status = server.sync_status_session();

    // Detached, best-effort check for a newer published CLI.
    server.start_update_check();
    // Detached as well, so `initialize` is answered while the bind runs. This
    // process owns the task and aborts it when the host disconnects.
    let binding = tokio::spawn({
        let server = server.clone();
        async move { server.bind_at_startup().await }
    });

    // `serve_session` keeps the session open when the host sends a request,
    // such as `server/discover`, before `initialize`.
    let service = server
        .serve_session(rmcp::transport::stdio())
        .await
        .map_err(|e| anyhow::anyhow!("rmcp serve: {e}"))?;

    let outcome = service.waiting().await;
    binding.abort();
    outcome.map_err(|e| anyhow::anyhow!("rmcp wait: {e}"))?;
    Ok(())
}

/// Best-effort: look up the active codebase's local checkout root (recorded by
/// `semctl index`) and fold it into the client, so hit paths render as absolute
/// and the host can open them directly. A miss (canonical / server-pulled
/// codebase, or one never indexed locally) leaves paths codebase-relative.
///
/// `cwd` is the session's working directory. It picks the recorded checkout
/// that contains it when a codebase has several.
fn attach_local_root(client: Client, cwd: &Path) -> Client {
    let client = client.with_cached_local_root(Some(cwd));
    if let Some(r) = client.local_root() {
        debug!(root = %r.display(), "hit paths absolutized against local checkout");
    }
    client
}
