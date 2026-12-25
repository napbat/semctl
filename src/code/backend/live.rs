//! Live REST adapter for [`super::CodeBackend`].
//!
//! Fans out missing lookups concurrently over the existing `semctx` REST
//! endpoints (coalescing multi-name lookups via `/graph/batch`) until the
//! dedicated server-side batch endpoint (`napbat/semctx#251`) lands.

mod graph;
mod repo;

use std::pin::Pin;
use std::sync::Arc;

use tokio::sync::{Mutex, Semaphore};

use crate::client::{Client, api};
use crate::code::kinds::{is_doc_or_attr_line, normalize_kind, owner_from_qual};
use crate::code::local::is_test_symbol;
use crate::code::model::{
    BatchQuery, BatchResponse, CallGraphData, CallersAnswer, CatalogFilesPageData, ClusterData,
    CodebaseInfoData, DomainInfoData, ExternalLinkData, FileImportsAnswer, IncomingRefs, LookupKey,
    MeaningHit, NameLookup, PlanData, ProjectGraphData, Reference, RepoStatusData, SearchResultHit,
    SearchSpec, ServerFileData, ServerGrepHit, ServerGrepSpec, ServerReadSpec, Symbol,
    SymbolEdgeData, SymbolSearchSpec, TreeNodeData, TypeHierarchyData, UnusedPageData,
};
use crate::engine::coordinator::CheckoutCoordinator;
use crate::query::{FailureKind, SymbolChange, ToolError, plan_change};

use super::{BatchFuture, CodeBackend, estimate_symbols_bytes};

/// Maximum concurrent HTTP requests issued by [`LiveRestBackend`] while
/// fanning out unbatched REST lookups, preventing per-call request storms from
/// overwhelming the server or docstore.
const MAX_CONCURRENT_REST_REQUESTS: usize = 8;

/// Maximum concurrent plan requests of one program. Each server node makes two
/// plans at a time, so more requests only wait there or get a `503`.
const MAX_CONCURRENT_PLANS: usize = 2;

/// A wait for the index of the codebase, which ends in an error when the index
/// is not ready in time.
pub(crate) type Readiness<'a> = Pin<Box<dyn Future<Output = Result<(), ToolError>> + Send + 'a>>;

/// Live adapter over the current `semctx` REST endpoints.
pub(crate) struct LiveRestBackend<'a> {
    client: Client,
    codebase: String,
    /// The coordinator that syncs the checkout, for `repo.status()`.
    coordinator: Option<Arc<CheckoutCoordinator>>,
    /// The wait that comes before the first lookup that reads the index.
    ready: Mutex<Option<Readiness<'a>>>,
}

impl std::fmt::Debug for LiveRestBackend<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LiveRestBackend")
            .field("codebase", &self.codebase)
            .finish_non_exhaustive()
    }
}

impl<'a> LiveRestBackend<'a> {
    /// Construct a live adapter bound to `client` and `codebase`.
    pub(crate) fn new(client: Client, codebase: String) -> Self {
        Self {
            client,
            codebase,
            coordinator: None,
            ready: Mutex::new(None),
        }
    }

    /// Report the sync state of `coordinator` in the status.
    pub(crate) fn synced_by(mut self, coordinator: Option<Arc<CheckoutCoordinator>>) -> Self {
        self.coordinator = coordinator;
        self
    }

    /// Wait for `ready` before the first lookup that reads the index. The
    /// status does not read it, so it also answers during a first index.
    pub(crate) fn ready_after(mut self, ready: Readiness<'a>) -> Self {
        self.ready = Mutex::new(Some(ready));
        self
    }
}

enum LookupOutcome {
    ByName(String, NameLookup, usize),
    ByNameBatch(Vec<(String, NameLookup)>, usize),
    ByFile(String, Vec<Symbol>, usize),
    Symbol(String, Option<Box<Symbol>>, usize),
    SymbolBatch(Vec<(String, Option<Symbol>)>, usize),
    RefsTo(String, IncomingRefs, usize),
    RefsToBatch(Vec<(String, IncomingRefs)>, usize),
    RefsToNamespace(String, String, IncomingRefs, usize),
    Callers(String, CallersAnswer, usize),
    RefsFrom(String, Vec<Reference>, Vec<Symbol>, usize),
    Implementors(String, Vec<Symbol>, usize),
    TypeMembers(String, Vec<Symbol>, usize),
    ByMeaning(String, Vec<MeaningHit>, usize),
    Search(Box<SearchSpec>, Vec<SearchResultHit>, usize),
    SymbolSearch(Box<SymbolSearchSpec>, Vec<Symbol>, usize),
    SymbolAt(String, u32, Option<u32>, Option<Box<Symbol>>, usize),
    CallPath(String, String, Option<Vec<Symbol>>, usize),
    FileImports(String, FileImportsAnswer, usize),
    TypeHierarchy(String, String, u32, Box<TypeHierarchyData>, usize),
    CallGraph(String, String, u32, Box<CallGraphData>, usize),
    FlowReaches(String, Vec<String>, usize),
    FlowInto(String, Vec<String>, usize),
    FlowBetween(String, String, Vec<Symbol>, usize),
    ExternalLinks(Option<String>, Vec<ExternalLinkData>, usize),
    SymbolEdges(Option<String>, Vec<SymbolEdgeData>, usize),
    Unused(u32, u32, UnusedPageData, usize),
    Cycles(Vec<ClusterData>, usize),
    Duplicates(Vec<ClusterData>, usize),
    Projects(ProjectGraphData, usize),
    Domains(Vec<DomainInfoData>, usize),
    Codebases(Vec<CodebaseInfoData>, usize),
    Status(Box<RepoStatusData>, usize),
    ServerFiles(Option<String>, u32, u32, CatalogFilesPageData, usize),
    FileTree(Vec<TreeNodeData>, usize),
    ServerRead(Box<ServerReadSpec>, Option<Box<ServerFileData>>, usize),
    ServerGrep(Box<ServerGrepSpec>, Vec<ServerGrepHit>, usize),
    Plan(Box<SymbolChange>, PlanData, usize),
}

impl CodeBackend for LiveRestBackend<'_> {
    fn fetch_batch(&self, query: BatchQuery) -> BatchFuture<'_> {
        Box::pin(async move {
            let reads_index = |key: &LookupKey| !matches!(key, LookupKey::Status);
            if query.lookups.iter().any(reads_index)
                && let Some(ready) = self.ready.lock().await.take()
            {
                ready.await?;
            }
            let mut tasks = tokio::task::JoinSet::new();
            let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_REST_REQUESTS));
            let plan_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_PLANS));
            let mut by_names = Vec::new();
            let mut symbol_ids = Vec::new();
            let mut refs_to_ids = Vec::new();
            let mut other_keys = Vec::new();
            for key in query.lookups {
                match key {
                    LookupKey::ByName(name) => by_names.push(name),
                    LookupKey::Symbol(id) => symbol_ids.push(id),
                    LookupKey::RefsTo(id) => refs_to_ids.push(id),
                    other => other_keys.push(other),
                }
            }

            spawn_coalesced_batches(
                &mut tasks,
                &sem,
                &self.client,
                &self.codebase,
                by_names,
                symbol_ids,
                refs_to_ids,
                &mut other_keys,
            );

            for key in other_keys {
                let client = self.client.clone();
                let codebase = self.codebase.clone();
                let sem = Arc::clone(match key {
                    LookupKey::Plan(_) => &plan_sem,
                    _ => &sem,
                });
                tasks.spawn(async move {
                    let _permit = acquire_rest_permit(&sem).await?;
                    fetch_one(client, codebase, key).await
                });
            }
            let mut resp = BatchResponse::default();
            while let Some(joined) = tasks.join_next().await {
                let outcome = joined.map_err(|error| {
                    ToolError::new(
                        "code",
                        FailureKind::Unavailable,
                        format!("batch lookup task failed: {error}"),
                    )
                })??;
                apply_outcome(&mut resp, outcome);
            }
            if let Some(status) = &mut resp.status
                && let Some(coordinator) = &self.coordinator
            {
                status.sync = Some(coordinator.status().await.into());
            }
            Ok(resp)
        })
    }
}

async fn acquire_rest_permit(
    sem: &Arc<Semaphore>,
) -> Result<tokio::sync::OwnedSemaphorePermit, ToolError> {
    Arc::clone(sem).acquire_owned().await.map_err(|_| {
        ToolError::new(
            "code",
            FailureKind::Unavailable,
            "REST lookup semaphore closed unexpectedly",
        )
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Partitions coalesced batch lookups cleanly without an intermediate wrapper struct"
)]
fn spawn_coalesced_batches(
    tasks: &mut tokio::task::JoinSet<Result<LookupOutcome, ToolError>>,
    sem: &Arc<Semaphore>,
    client: &Client,
    codebase: &str,
    by_names: Vec<String>,
    symbol_ids: Vec<String>,
    refs_to_ids: Vec<String>,
    other_keys: &mut Vec<LookupKey>,
) {
    if by_names.len() >= 2 {
        let client = client.clone();
        let codebase = codebase.to_owned();
        let sem = Arc::clone(sem);
        tasks.spawn(async move {
            let _permit = acquire_rest_permit(&sem).await?;
            let entries = graph::fetch_by_names_batch(&client, &codebase, &by_names).await?;
            let bytes: usize = entries
                .iter()
                .map(|(_, l)| estimate_symbols_bytes(&l.syms) + estimate_symbols_bytes(&l.similar))
                .sum();
            Ok(LookupOutcome::ByNameBatch(entries, bytes))
        });
    } else {
        for name in by_names {
            other_keys.push(LookupKey::ByName(name));
        }
    }

    if symbol_ids.len() >= 2 {
        let client = client.clone();
        let codebase = codebase.to_owned();
        let sem = Arc::clone(sem);
        tasks.spawn(async move {
            let _permit = acquire_rest_permit(&sem).await?;
            let entries = graph::fetch_symbols_batch(&client, &codebase, &symbol_ids).await?;
            let bytes: usize = entries
                .iter()
                .map(|(_, s)| s.as_ref().map_or(8, |sym| 60 + sym.sig.len()))
                .sum();
            Ok(LookupOutcome::SymbolBatch(entries, bytes))
        });
    } else {
        for id in symbol_ids {
            other_keys.push(LookupKey::Symbol(id));
        }
    }

    if refs_to_ids.len() >= 2 {
        let client = client.clone();
        let codebase = codebase.to_owned();
        let sem = Arc::clone(sem);
        tasks.spawn(async move {
            let _permit = acquire_rest_permit(&sem).await?;
            let entries = graph::fetch_refs_to_batch(&client, &codebase, &refs_to_ids).await?;
            let bytes: usize = entries.iter().map(|(_, inc)| 8 + inc.refs.len() * 28).sum();
            Ok(LookupOutcome::RefsToBatch(entries, bytes))
        });
    } else {
        for id in refs_to_ids {
            other_keys.push(LookupKey::RefsTo(id));
        }
    }
}

async fn fetch_one(
    client: Client,
    codebase: String,
    key: LookupKey,
) -> Result<LookupOutcome, ToolError> {
    match key {
        LookupKey::ByName(name) => {
            let lookup = graph::fetch_by_name(&client, &codebase, &name).await?;
            let bytes =
                estimate_symbols_bytes(&lookup.syms) + estimate_symbols_bytes(&lookup.similar);
            Ok(LookupOutcome::ByName(name, lookup, bytes))
        }
        LookupKey::ByFile(path) => {
            let syms = graph::fetch_by_file(&client, &codebase, &path).await?;
            let bytes = estimate_symbols_bytes(&syms);
            Ok(LookupOutcome::ByFile(path, syms, bytes))
        }
        LookupKey::Symbol(id) => {
            let sym = graph::fetch_symbol_direct(&client, &codebase, &id).await?;
            let bytes = sym.as_ref().map_or(8, |s| 60 + s.sig.len());
            Ok(LookupOutcome::Symbol(id, sym.map(Box::new), bytes))
        }
        LookupKey::RefsTo(id) => {
            let incoming = graph::fetch_refs_to(&client, &codebase, &id, None).await?;
            let bytes = 8 + incoming.refs.len() * 28;
            Ok(LookupOutcome::RefsTo(id, incoming, bytes))
        }
        LookupKey::RefsToNamespace { id, namespace } => {
            let incoming = graph::fetch_refs_to(&client, &codebase, &id, Some(&namespace)).await?;
            let bytes = 8 + incoming.refs.len() * 28;
            Ok(LookupOutcome::RefsToNamespace(
                id, namespace, incoming, bytes,
            ))
        }
        LookupKey::Callers(id) => {
            let answer = graph::fetch_callers(&client, &codebase, &id).await?;
            let bytes = 16 + answer.callers.len() * 96;
            Ok(LookupOutcome::Callers(id, answer, bytes))
        }
        LookupKey::RefsFrom(id) => {
            let (refs, side_symbols) = graph::fetch_refs_from(&client, &codebase, &id).await?;
            let bytes = 8 + refs.len() * 28 + estimate_symbols_bytes(&side_symbols);
            Ok(LookupOutcome::RefsFrom(id, refs, side_symbols, bytes))
        }
        LookupKey::Implementors(id) => {
            let syms = graph::fetch_implementors(&client, &codebase, &id).await?;
            let bytes = estimate_symbols_bytes(&syms);
            Ok(LookupOutcome::Implementors(id, syms, bytes))
        }
        LookupKey::TypeMembers(id) => {
            let syms = graph::fetch_type_members(&client, &codebase, &id).await?;
            let bytes = estimate_symbols_bytes(&syms);
            Ok(LookupOutcome::TypeMembers(id, syms, bytes))
        }
        other => fetch_extended(&client, &codebase, other).await,
    }
}

async fn fetch_extended(
    client: &Client,
    codebase: &str,
    key: LookupKey,
) -> Result<LookupOutcome, ToolError> {
    match key {
        LookupKey::ByMeaning(phrase) => {
            let hits = repo::fetch_by_meaning(client, codebase, &phrase).await?;
            let bytes = 16 + hits.len() * 48;
            Ok(LookupOutcome::ByMeaning(phrase, hits, bytes))
        }
        LookupKey::Search(spec) => {
            let hits = repo::fetch_search(client, codebase, &spec).await?;
            let bytes: usize = hits.iter().map(|h| 80 + h.snippet.len()).sum();
            Ok(LookupOutcome::Search(Box::new(spec), hits, bytes))
        }
        LookupKey::SymbolSearch(spec) => {
            let syms = graph::fetch_symbol_search(client, codebase, &spec).await?;
            let bytes = estimate_symbols_bytes(&syms);
            Ok(LookupOutcome::SymbolSearch(Box::new(spec), syms, bytes))
        }
        LookupKey::SymbolAt { path, line, column } => {
            let sym = graph::fetch_symbol_at(client, codebase, &path, line, column).await?;
            let bytes = sym.as_ref().map_or(8, |s| 60 + s.sig.len());
            Ok(LookupOutcome::SymbolAt(
                path,
                line,
                column,
                sym.map(Box::new),
                bytes,
            ))
        }
        LookupKey::CallPath { from, to } => {
            let chain = graph::fetch_call_path(client, codebase, &from, &to).await?;
            let bytes = chain.as_deref().map_or(8, estimate_symbols_bytes);
            Ok(LookupOutcome::CallPath(from, to, chain, bytes))
        }
        LookupKey::FileImports(path) => {
            let answer = graph::fetch_file_imports(client, codebase, &path).await?;
            let bytes = 16 + answer.edges.len() * 64;
            Ok(LookupOutcome::FileImports(path, answer, bytes))
        }
        LookupKey::TypeHierarchy {
            symbol,
            direction,
            depth,
        } => {
            let data =
                graph::fetch_type_hierarchy(client, codebase, &symbol, &direction, depth).await?;
            let bytes = 32 + data.nodes.len() * 96 + data.edges.len() * 48;
            Ok(LookupOutcome::TypeHierarchy(
                symbol,
                direction,
                depth,
                Box::new(data),
                bytes,
            ))
        }
        LookupKey::CallGraph {
            symbol,
            direction,
            depth,
        } => {
            let data =
                graph::fetch_call_graph(client, codebase, &symbol, &direction, depth).await?;
            let bytes = estimate_symbols_bytes(&data.nodes) + data.edges.len() * 48;
            Ok(LookupOutcome::CallGraph(
                symbol,
                direction,
                depth,
                Box::new(data),
                bytes,
            ))
        }
        LookupKey::FlowReaches(from) => {
            let out =
                graph::fetch_flow_boundaries(client, codebase, "reaches", "from", &from).await?;
            let bytes = 16 + out.len() * 32;
            Ok(LookupOutcome::FlowReaches(from, out, bytes))
        }
        LookupKey::FlowInto(to) => {
            let out = graph::fetch_flow_boundaries(client, codebase, "into", "to", &to).await?;
            let bytes = 16 + out.len() * 32;
            Ok(LookupOutcome::FlowInto(to, out, bytes))
        }
        LookupKey::FlowBetween { from, to } => {
            let syms = graph::fetch_flow_between(client, codebase, &from, &to).await?;
            let bytes = estimate_symbols_bytes(&syms);
            Ok(LookupOutcome::FlowBetween(from, to, syms, bytes))
        }
        other => fetch_repo_lookup(client, codebase, other).await,
    }
}

async fn fetch_repo_lookup(
    client: &Client,
    codebase: &str,
    key: LookupKey,
) -> Result<LookupOutcome, ToolError> {
    match key {
        LookupKey::ExternalLinks(path) => {
            let links = graph::fetch_external_links(client, codebase, path.as_deref()).await?;
            let bytes = 16 + links.len() * 128;
            Ok(LookupOutcome::ExternalLinks(path, links, bytes))
        }
        LookupKey::SymbolEdges(path) => {
            let edges = graph::fetch_symbol_edges(client, codebase, path.as_deref()).await?;
            let bytes = 16 + edges.len() * 96;
            Ok(LookupOutcome::SymbolEdges(path, edges, bytes))
        }
        LookupKey::Unused { page, page_size } => {
            let data = repo::fetch_unused(client, codebase, page, page_size).await?;
            let bytes = 32 + data.items.len() * 128;
            Ok(LookupOutcome::Unused(page, page_size, data, bytes))
        }
        LookupKey::Cycles => {
            let clusters = repo::fetch_clusters(client, codebase, "cycles").await?;
            let bytes = 32 + clusters.len() * 128;
            Ok(LookupOutcome::Cycles(clusters, bytes))
        }
        LookupKey::Duplicates => {
            let clusters = repo::fetch_clusters(client, codebase, "duplicates").await?;
            let bytes = 32 + clusters.len() * 128;
            Ok(LookupOutcome::Duplicates(clusters, bytes))
        }
        LookupKey::Projects => {
            let data = repo::fetch_projects(client, codebase).await?;
            let bytes = 32 + (data.projects.len() + data.groups.len()) * 96;
            Ok(LookupOutcome::Projects(data, bytes))
        }
        LookupKey::Domains => {
            let domains = repo::fetch_domains(client).await?;
            let bytes = 32 + domains.len() * 96;
            Ok(LookupOutcome::Domains(domains, bytes))
        }
        LookupKey::Codebases => {
            let codebases = repo::fetch_codebases(client).await?;
            let bytes = 32 + codebases.len() * 128;
            Ok(LookupOutcome::Codebases(codebases, bytes))
        }
        LookupKey::Status => {
            let status = repo::fetch_status(client, codebase).await?;
            let bytes = 128 + status.copies.len() * 96;
            Ok(LookupOutcome::Status(Box::new(status), bytes))
        }
        LookupKey::ServerFiles {
            filter,
            page,
            page_size,
        } => {
            let data =
                repo::fetch_server_files(client, codebase, filter.as_deref(), page, page_size)
                    .await?;
            let bytes = 32 + data.files.len() * 80;
            Ok(LookupOutcome::ServerFiles(
                filter, page, page_size, data, bytes,
            ))
        }
        LookupKey::FileTree => {
            let tree = repo::fetch_file_tree(client, codebase).await?;
            let bytes = 64 + tree.len() * 64;
            Ok(LookupOutcome::FileTree(tree, bytes))
        }
        LookupKey::ServerRead(spec) => {
            let file = repo::fetch_server_read(client, codebase, &spec).await?;
            let bytes = file.as_ref().map_or(16, |f| 64 + f.content.len());
            Ok(LookupOutcome::ServerRead(
                Box::new(spec),
                file.map(Box::new),
                bytes,
            ))
        }
        LookupKey::ServerGrep(spec) => {
            let hits = repo::fetch_server_grep(client, codebase, &spec).await?;
            let bytes: usize = hits.iter().map(|h| 40 + h.path.len() + h.text.len()).sum();
            Ok(LookupOutcome::ServerGrep(Box::new(spec), hits, bytes))
        }
        LookupKey::Plan(change) => {
            // A refused plan is an answer. Only a failed request is an error.
            let plan = plan_change(client, &change)
                .await
                .map_err(|error| live_error(&error.context("plan")))?;
            let bytes = 64 + plan.rendered_diff.len();
            Ok(LookupOutcome::Plan(Box::new(change), plan.into(), bytes))
        }
        other => Err(ToolError::new(
            "code",
            FailureKind::Unavailable,
            format!("unhandled lookup variant: {other:?}"),
        )),
    }
}

fn apply_outcome(resp: &mut BatchResponse, outcome: LookupOutcome) {
    match outcome {
        LookupOutcome::ByName(name, lookup, bytes) => {
            resp.wire_bytes += bytes;
            resp.by_name.insert(name, lookup);
        }
        LookupOutcome::ByNameBatch(entries, bytes) => {
            resp.wire_bytes += bytes;
            for (name, lookup) in entries {
                resp.by_name.insert(name, lookup);
            }
        }
        LookupOutcome::ByFile(path, syms, bytes) => {
            resp.wire_bytes += bytes;
            resp.by_file.insert(path, syms);
        }
        LookupOutcome::Symbol(id, sym, bytes) => {
            resp.wire_bytes += bytes;
            if let Some(sym) = sym {
                resp.symbols.insert(id, *sym);
            }
        }
        LookupOutcome::SymbolBatch(entries, bytes) => {
            resp.wire_bytes += bytes;
            for (id, sym) in entries {
                if let Some(sym) = sym {
                    resp.symbols.insert(id, sym);
                }
            }
        }
        LookupOutcome::RefsTo(id, incoming, bytes) => {
            resp.wire_bytes += bytes;
            resp.refs_to.insert(id, incoming);
        }
        LookupOutcome::RefsToBatch(entries, bytes) => {
            resp.wire_bytes += bytes;
            for (id, incoming) in entries {
                resp.refs_to.insert(id, incoming);
            }
        }
        LookupOutcome::RefsToNamespace(id, ns, incoming, bytes) => {
            resp.wire_bytes += bytes;
            resp.refs_to_ns.insert((id, ns), incoming);
        }
        LookupOutcome::Callers(id, answer, bytes) => {
            resp.wire_bytes += bytes;
            resp.callers.insert(id, answer);
        }
        LookupOutcome::RefsFrom(id, refs, side_symbols, bytes) => {
            resp.wire_bytes += bytes;
            for sym in side_symbols {
                resp.symbols.insert(sym.id.clone(), sym);
            }
            resp.refs_from.insert(id, refs);
        }
        LookupOutcome::Implementors(id, syms, bytes) => {
            resp.wire_bytes += bytes;
            resp.implementors.insert(id, syms);
        }
        LookupOutcome::TypeMembers(id, syms, bytes) => {
            resp.wire_bytes += bytes;
            resp.type_members.insert(id, syms);
        }
        LookupOutcome::Plan(change, plan, bytes) => {
            resp.wire_bytes += bytes;
            resp.plans.insert(*change, plan);
        }
        other => apply_extended_outcome(resp, other),
    }
}

fn apply_extended_outcome(resp: &mut BatchResponse, outcome: LookupOutcome) {
    match outcome {
        LookupOutcome::ByMeaning(phrase, hits, bytes) => {
            resp.wire_bytes += bytes;
            resp.by_meaning.insert(phrase, hits);
        }
        LookupOutcome::Search(spec, hits, bytes) => {
            resp.wire_bytes += bytes;
            resp.searches.insert(*spec, hits);
        }
        LookupOutcome::SymbolSearch(spec, syms, bytes) => {
            resp.wire_bytes += bytes;
            resp.symbol_searches.insert(*spec, syms);
        }
        LookupOutcome::SymbolAt(path, line, col, sym, bytes) => {
            resp.wire_bytes += bytes;
            resp.symbol_at.insert((path, line, col), sym.map(|s| *s));
        }
        LookupOutcome::CallPath(from, to, chain, bytes) => {
            resp.wire_bytes += bytes;
            resp.call_paths.insert((from, to), chain);
        }
        LookupOutcome::FileImports(path, answer, bytes) => {
            resp.wire_bytes += bytes;
            resp.file_imports.insert(path, answer);
        }
        LookupOutcome::TypeHierarchy(sym, dir, depth, data, bytes) => {
            resp.wire_bytes += bytes;
            resp.type_hierarchies.insert((sym, dir, depth), *data);
        }
        LookupOutcome::CallGraph(sym, dir, depth, data, bytes) => {
            resp.wire_bytes += bytes;
            resp.call_graphs.insert((sym, dir, depth), *data);
        }
        LookupOutcome::FlowReaches(from, bounds, bytes) => {
            resp.wire_bytes += bytes;
            resp.flow_reaches.insert(from, bounds);
        }
        LookupOutcome::FlowInto(to, bounds, bytes) => {
            resp.wire_bytes += bytes;
            resp.flow_into.insert(to, bounds);
        }
        LookupOutcome::FlowBetween(from, to, syms, bytes) => {
            resp.wire_bytes += bytes;
            resp.flow_between.insert((from, to), syms);
        }
        LookupOutcome::ExternalLinks(path, links, bytes) => {
            resp.wire_bytes += bytes;
            resp.external_links.insert(path, links);
        }
        LookupOutcome::SymbolEdges(path, edges, bytes) => {
            resp.wire_bytes += bytes;
            resp.symbol_edges.insert(path, edges);
        }
        LookupOutcome::Unused(page, size, data, bytes) => {
            resp.wire_bytes += bytes;
            resp.unused.insert((page, size), data);
        }
        LookupOutcome::Cycles(clusters, bytes) => {
            resp.wire_bytes += bytes;
            resp.cycles = Some(clusters);
        }
        LookupOutcome::Duplicates(clusters, bytes) => {
            resp.wire_bytes += bytes;
            resp.duplicates = Some(clusters);
        }
        LookupOutcome::Projects(data, bytes) => {
            resp.wire_bytes += bytes;
            resp.projects = Some(data);
        }
        LookupOutcome::Domains(domains, bytes) => {
            resp.wire_bytes += bytes;
            resp.domains = Some(domains);
        }
        LookupOutcome::Codebases(codebases, bytes) => {
            resp.wire_bytes += bytes;
            resp.codebases = Some(codebases);
        }
        LookupOutcome::Status(status, bytes) => {
            resp.wire_bytes += bytes;
            resp.status = Some(*status);
        }
        LookupOutcome::ServerFiles(filter, page, size, data, bytes) => {
            resp.wire_bytes += bytes;
            resp.server_files.insert((filter, page, size), data);
        }
        LookupOutcome::FileTree(tree, bytes) => {
            resp.wire_bytes += bytes;
            resp.file_tree = Some(tree);
        }
        LookupOutcome::ServerRead(spec, file, bytes) => {
            resp.wire_bytes += bytes;
            resp.server_reads.insert(*spec, file.map(|f| *f));
        }
        LookupOutcome::ServerGrep(spec, hits, bytes) => {
            resp.wire_bytes += bytes;
            resp.server_greps.insert(*spec, hits);
        }
        _ => {}
    }
}

fn live_error(error: &anyhow::Error) -> ToolError {
    ToolError::from_client("code", error)
}

fn symbol_from_hit(hit: &api::SearchHit) -> Option<Symbol> {
    let path = hit.path.clone()?;
    let name = hit
        .symbol
        .clone()
        .or_else(|| hit.qualified_symbol.clone())?;
    let qual = hit.qualified_symbol.clone().unwrap_or_else(|| name.clone());
    let owner = owner_from_qual(&qual);
    let (line, end) = hit.range.map_or_else(
        || {
            let start = hit.snippet_line_start.unwrap_or(1) as usize;
            let stop = hit.snippet_line_end.map_or(start, |l| l as usize);
            (start, stop)
        },
        |range| (range.start.line as usize, range.last_line() as usize),
    );
    let (sig, kind) = extract_sig_and_kind(&hit.snippet, &hit.kind);
    let parent_id = hit
        .enclosing_symbol
        .clone()
        .filter(|enc| enc != &name && enc != &qual);
    let is_test = is_test_symbol(&path, &qual);
    Some(Symbol {
        id: qual.clone(),
        name,
        owner,
        qual,
        kind,
        path,
        line,
        end,
        sig,
        is_test,
        parent_id,
        impl_ids: Vec::new(),
        children_ids: Vec::new(),
    })
}

/// Extract a declaration signature line from `snippet` (skipping leading
/// comments and attributes) and refine generic chunk kinds (`block`,
/// `container`) into concrete declaration kinds when the signature names one.
fn extract_sig_and_kind(snippet: &str, raw_kind: &str) -> (String, String) {
    let sig = snippet
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !is_doc_or_attr_line(line))
        .or_else(|| snippet.lines().map(str::trim).find(|line| !line.is_empty()))
        .unwrap_or_default()
        .to_owned();
    let normalized = normalize_kind(raw_kind);
    let kind = if matches!(normalized.as_str(), "" | "block" | "container") {
        infer_kind_from_sig(&sig).unwrap_or(normalized)
    } else {
        normalized
    };
    (sig, kind)
}

fn infer_kind_from_sig(sig: &str) -> Option<String> {
    if sig.starts_with("macro_rules!") {
        return Some("macro".to_owned());
    }
    let mut words = sig.split_whitespace().peekable();
    let mut saw_static = false;
    while let Some(&word) = words.peek() {
        let is_modifier = word == "pub"
            || word.starts_with("pub(")
            || matches!(
                word,
                "async"
                    | "unsafe"
                    | "extern"
                    | "export"
                    | "default"
                    | "declare"
                    | "public"
                    | "private"
                    | "protected"
                    | "internal"
                    | "abstract"
                    | "sealed"
                    | "partial"
                    | "override"
                    | "virtual"
                    | "readonly"
                    | "new"
                    | "final"
                    | "synchronized"
            );
        if is_modifier {
            words.next();
            continue;
        }
        if word == "static" {
            words.next();
            if words.peek().is_some_and(|next| {
                matches!(
                    *next,
                    "class"
                        | "struct"
                        | "record"
                        | "enum"
                        | "interface"
                        | "fn"
                        | "def"
                        | "function"
                        | "func"
                        | "async"
                        | "unsafe"
                        | "extern"
                        | "readonly"
                        | "partial"
                        | "abstract"
                        | "sealed"
                        | "void"
                ) || sig.contains('(')
            }) {
                saw_static = true;
                continue;
            }
            return Some("static".to_owned());
        }
        break;
    }
    let first = words.next()?;
    match first {
        "fn" | "def" | "function" | "func" => Some("fn".to_owned()),
        "struct" => Some("struct".to_owned()),
        "enum" => Some("enum".to_owned()),
        "trait" => Some("trait".to_owned()),
        "interface" => Some("interface".to_owned()),
        "class" | "record" => Some("class".to_owned()),
        "type" => Some("type".to_owned()),
        "const" => Some("const".to_owned()),
        "mod" | "module" | "namespace" => Some("mod".to_owned()),
        _ if sig.contains('(')
            && !matches!(
                first,
                "if" | "for"
                    | "foreach"
                    | "while"
                    | "switch"
                    | "return"
                    | "catch"
                    | "using"
                    | "lock"
                    | "throw"
                    | "yield"
                    | "case"
            ) =>
        {
            Some("fn".to_owned())
        }
        _ if saw_static => Some("static".to_owned()),
        _ => None,
    }
}

fn symbol_from_search_hit(hit: &api::SymbolSearchHit) -> Symbol {
    let owner = owner_from_qual(&hit.qualified_name);
    let is_test = is_test_symbol(&hit.path, &hit.qualified_name);
    Symbol {
        id: hit.qualified_name.clone(),
        name: hit.name.clone(),
        owner,
        qual: hit.qualified_name.clone(),
        kind: normalize_kind(&hit.kind),
        path: hit.path.clone(),
        line: hit.range.start.line as usize,
        end: hit.range.last_line() as usize,
        sig: String::new(),
        is_test,
        parent_id: None,
        impl_ids: Vec::new(),
        children_ids: Vec::new(),
    }
}

fn symbol_from_outline(rel_path: &str, entry: &api::FileOutlineEntry) -> Option<Symbol> {
    let name = entry
        .symbol
        .clone()
        .or_else(|| entry.qualified_symbol.clone())?;
    let qual = entry
        .qualified_symbol
        .clone()
        .unwrap_or_else(|| name.clone());
    let owner = owner_from_qual(&qual);
    let kind_raw = entry.symbol_kind.as_deref().unwrap_or(&entry.kind);
    let (sig, kind) = match entry.body.as_deref() {
        Some(body) if !body.trim().is_empty() => extract_sig_and_kind(body, kind_raw),
        _ => (String::new(), normalize_kind(kind_raw)),
    };
    let is_test = is_test_symbol(rel_path, &qual);
    Some(Symbol {
        id: qual.clone(),
        name,
        owner,
        qual,
        kind,
        path: rel_path.to_owned(),
        line: entry.range.start.line as usize,
        end: entry.range.last_line() as usize,
        sig,
        is_test,
        parent_id: None,
        impl_ids: Vec::new(),
        children_ids: Vec::new(),
    })
}

#[cfg(test)]
mod tests;
