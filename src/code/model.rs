//! Domain types for the single `code` tool, its replay cache, and its batch
//! backend contract.

mod plan;
mod queries;
mod sync_state;

pub(crate) use plan::PlanData;
pub(crate) use queries::{
    CallGraphData, CallGraphEdgeData, CallerHit, CallersAnswer, CatalogFileData,
    CatalogFilesPageData, ClusterData, CodebaseInfoData, CopyInfoData, DomainInfoData,
    DomainTagData, ExternalLinkData, FileImportsAnswer, ImportEdgeData, ProjectGraphData,
    ProjectGroupData, ProjectInfoData, RepoStatusData, SearchResultHit, SearchSpec, ServerFileData,
    ServerGrepHit, ServerGrepSpec, ServerReadSpec, SymbolEdgeData, SymbolSearchSpec, TreeNodeData,
    TypeEdgeData, TypeHierarchyData, TypeNodeData, UnusedItemData, UnusedPageData,
};
pub(crate) use sync_state::SyncStateData;

use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::query::SymbolChange;

/// Per-call memory budget enforced across `QuickJS`'s C heap, `ScanView`
/// buffers, and `LocalTree` read/regex caches (64 MiB).
pub(crate) const CODE_MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;

/// Cumulative synchronous JavaScript and local-scan CPU budget across all
/// replay rounds of one `code` call (5 seconds). Network round trips to the
/// backend are bounded separately by the outer call deadline.
pub(crate) const CODE_EXEC_TIMEOUT: Duration = Duration::from_secs(5);

/// Default token budget when a caller omits `budget`.
///
/// Four characters approximate one token, so 3,000 tokens is about 12,000
/// characters of rendered code output.
pub(crate) const DEFAULT_BUDGET_TOKENS: u32 = 3_000;

/// Smallest allowed token budget so every result can print at least one match.
pub(crate) const MIN_BUDGET_TOKENS: u32 = 400;

/// Largest allowed token budget to bound one tool response.
pub(crate) const MAX_BUDGET_TOKENS: u32 = 32_000;

/// One symbol declaration in the code graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Symbol {
    /// Stable symbol identifier within a snapshot.
    pub(crate) id: String,
    /// Unqualified symbol name.
    pub(crate) name: String,
    /// Enclosing type or container name, or empty.
    pub(crate) owner: String,
    /// Display-qualified name such as `Client::send`.
    pub(crate) qual: String,
    /// Normalized kind: `fn`, `struct`, `enum`, `trait`, `type`, `const`, `static`, `mod`, `field`, `variant`, `macro`, `class`, `interface`, `term`.
    pub(crate) kind: String,
    /// Checkout-relative path with `/` separators.
    pub(crate) path: String,
    /// First 1-based source line of the declaration.
    pub(crate) line: usize,
    /// Last 1-based source line of the declaration (inclusive).
    pub(crate) end: usize,
    /// Signature text when known.
    pub(crate) sig: String,
    /// Whether this symbol lives in test code.
    pub(crate) is_test: bool,
    /// Parent declaration identifier, when nested inside another symbol.
    pub(crate) parent_id: Option<String>,
    /// Trait or interface symbol identifiers implemented by this symbol.
    #[serde(default)]
    pub(crate) impl_ids: Vec<String>,
    /// Direct child declaration identifiers.
    #[serde(default)]
    pub(crate) children_ids: Vec<String>,
}

/// One resolved reference edge in the code graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Reference {
    /// Target symbol identifier.
    pub(crate) sym_id: String,
    /// Checkout-relative path containing the reference.
    pub(crate) path: String,
    /// 1-based line number of the reference.
    pub(crate) line: usize,
    /// Enclosing symbol identifier at the reference site, if any.
    pub(crate) from_id: Option<String>,
    /// Whether the reference sits in an import statement.
    pub(crate) is_import: bool,
}

/// One source position associated with a place (such as a call site).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Site {
    /// Checkout-relative path.
    pub(crate) path: String,
    /// 1-based line number.
    pub(crate) line: usize,
}

/// One ranked hit from semantic search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MeaningHit {
    /// Checkout-relative path.
    pub(crate) path: String,
    /// First 1-based line of the hit.
    pub(crate) line: usize,
    /// Optional end 1-based line of the hit.
    pub(crate) end: Option<usize>,
    /// Symbol metadata already returned by the search endpoint, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sym: Option<Symbol>,
}

/// Incoming references to one symbol, together with unresolved same-name count.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct IncomingRefs {
    /// Resolved incoming reference edges.
    pub(crate) refs: Vec<Reference>,
    /// Count of unresolved references with the same identifier name.
    pub(crate) unresolved: usize,
    /// Whether the backend tracks `unresolved` counts. When false, zero
    /// resolved callers does not prove zero callers.
    #[serde(default)]
    pub(crate) tracks_unresolved: bool,
}

/// Exact name lookup result plus near-name suggestions on a miss.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NameLookup {
    /// Symbols whose unqualified name matches the query.
    pub(crate) syms: Vec<Symbol>,
    /// Near-name fallback symbols when `syms` is empty.
    pub(crate) similar: Vec<Symbol>,
}

/// One graph or semantic lookup that a speculative program pass needed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "key", rename_all = "snake_case")]
pub(crate) enum LookupKey {
    /// Look up declarations by simple name.
    ByName(String),
    /// Look up all declarations inside a checkout-relative file path.
    ByFile(String),
    /// Look up one declaration by its identifier.
    Symbol(String),
    /// Look up incoming references to a symbol identifier.
    RefsTo(String),
    /// Look up incoming references filtered to one reference namespace.
    RefsToNamespace {
        /// Target symbol identifier.
        id: String,
        /// Namespace selector (such as `value` or `type`).
        namespace: String,
    },
    /// Look up direct callers via `/graph/who-calls`.
    Callers(String),
    /// Look up outgoing references from a symbol identifier.
    RefsFrom(String),
    /// Look up implementors of a trait or interface symbol identifier.
    Implementors(String),
    /// Look up methods attached to a type symbol identifier across files.
    TypeMembers(String),
    /// Search by meaning for a natural-language phrase (default `find(phrase)`).
    ByMeaning(String),
    /// Full structured hybrid/semantic search (`POST /v1/search`).
    Search(SearchSpec),
    /// Compiler symbol index search (`GET /graph/symbols`).
    SymbolSearch(SymbolSearchSpec),
    /// Resolve the symbol at `path:line[:column]`.
    SymbolAt {
        /// Codebase-relative path.
        path: String,
        /// 1-based line number.
        line: u32,
        /// Optional 1-based character column.
        column: Option<u32>,
    },
    /// Shortest call path between two symbol identifiers.
    CallPath {
        /// Source symbol identifier.
        from: String,
        /// Destination symbol identifier.
        to: String,
    },
    /// File-to-file import edges touching `path`, or whole codebase when empty.
    FileImports(String),
    /// Subtype/supertype hierarchy rooted at `symbol`.
    TypeHierarchy {
        /// Target symbol identifier or name.
        symbol: String,
        /// Direction (`supertypes`, `subtypes`, or `both`).
        direction: String,
        /// Maximum traversal depth (`1..=16`).
        depth: u32,
    },
    /// Directed call graph around `symbol`.
    CallGraph {
        /// Target symbol identifier or name.
        symbol: String,
        /// Direction (`callers`, `callees`, or `both`).
        direction: String,
        /// Maximum traversal depth (`1..=10`).
        depth: u32,
    },
    /// External boundaries reached by outgoing value flow from `from`.
    FlowReaches(String),
    /// External boundaries flowing into `to`.
    FlowInto(String),
    /// Witness chain of functions carrying value flow from `from` to `to`.
    FlowBetween {
        /// Source boundary name.
        from: String,
        /// Target boundary name.
        to: String,
    },
    /// Cross-codebase external links (optionally filtered to one file path).
    ExternalLinks(Option<String>),
    /// Reference-to-definition symbol bindings (optionally filtered to one file path).
    SymbolEdges(Option<String>),
    /// Whole-codebase unused definitions page.
    Unused {
        /// 0-based page index.
        page: u32,
        /// Page size (`1..=500`).
        page_size: u32,
    },
    /// Whole-codebase call cycles.
    Cycles,
    /// Whole-codebase duplicate code clusters.
    Duplicates,
    /// Detected project and workspace graph.
    Projects,
    /// Registered search domains and tag schemas.
    Domains,
    /// Visible codebases in the active tenant.
    Codebases,
    /// Active codebase status, stats, and indexed copies.
    Status,
    /// Paginated server file catalog (optionally filtered by substring).
    ServerFiles {
        /// Optional case-insensitive path substring filter.
        filter: Option<String>,
        /// 0-based page index.
        page: u32,
        /// Page size (`1..=1000`).
        page_size: u32,
    },
    /// Server directory tree with indexing metadata.
    FileTree,
    /// Server-side file content read (for canonical copies or historical revisions).
    ServerRead(ServerReadSpec),
    /// Server-side indexed content grep (for canonical copies).
    ServerGrep(ServerGrepSpec),
    /// Preview of a symbolic change.
    Plan(SymbolChange),
}

/// Local digest of a file edited since the last synced snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileDigest {
    /// Checkout-relative path.
    pub(crate) path: String,
    /// Hex-encoded BLAKE3 digest of current file bytes.
    pub(crate) blake3: String,
}

/// One batched request from the `code` engine to a graph backend.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct BatchQuery {
    /// Deduplicated set of missing lookups collected during one replay pass.
    pub(crate) lookups: BTreeSet<LookupKey>,
    /// Locally changed files the server snapshot must include before answering.
    pub(crate) dirty_files: Vec<FileDigest>,
    /// Pinned snapshot identifier returned by the first round of this call.
    pub(crate) snapshot_pin: Option<String>,
}

/// Cached shortest call paths keyed by `(from_id, to_id)`.
pub(crate) type CallPathMap = HashMap<(String, String), Option<Vec<Symbol>>>;

/// Cached type hierarchy results keyed by `(symbol, direction, depth)`.
pub(crate) type TypeHierarchyMap = HashMap<(String, String, u32), TypeHierarchyData>;

/// Cached call graph results keyed by `(symbol, direction, depth)`.
pub(crate) type CallGraphMap = HashMap<(String, String, u32), CallGraphData>;

/// One batched response returned by a graph backend.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct BatchResponse {
    /// Snapshot identifier that answered this batch.
    pub(crate) snapshot_id: Option<String>,
    /// Declarations returned for `ByName` lookups.
    pub(crate) by_name: HashMap<String, NameLookup>,
    /// Declarations returned for `ByFile` lookups.
    pub(crate) by_file: HashMap<String, Vec<Symbol>>,
    /// Individual symbols returned for `Symbol` lookups (and side-loaded symbols).
    pub(crate) symbols: HashMap<String, Symbol>,
    /// Incoming references returned for `RefsTo` lookups.
    pub(crate) refs_to: HashMap<String, IncomingRefs>,
    /// Namespace-filtered incoming references keyed by `(id, namespace)`.
    pub(crate) refs_to_ns: HashMap<(String, String), IncomingRefs>,
    /// Direct callers returned by `/graph/who-calls`.
    pub(crate) callers: HashMap<String, CallersAnswer>,
    /// Outgoing references returned for `RefsFrom` lookups.
    pub(crate) refs_from: HashMap<String, Vec<Reference>>,
    /// Implementors returned for `Implementors` lookups.
    pub(crate) implementors: HashMap<String, Vec<Symbol>>,
    /// Attached type members returned for `TypeMembers` lookups.
    pub(crate) type_members: HashMap<String, Vec<Symbol>>,
    /// Semantic search hits returned for `ByMeaning` lookups.
    pub(crate) by_meaning: HashMap<String, Vec<MeaningHit>>,
    /// Structured search hits returned for `Search` lookups.
    pub(crate) searches: HashMap<SearchSpec, Vec<SearchResultHit>>,
    /// Compiler symbol search hits returned for `SymbolSearch` lookups.
    pub(crate) symbol_searches: HashMap<SymbolSearchSpec, Vec<Symbol>>,
    /// Position-resolved symbols keyed by `(path, line, column)`.
    pub(crate) symbol_at: HashMap<(String, u32, Option<u32>), Option<Symbol>>,
    /// Call-path chains keyed by `(from, to)`.
    pub(crate) call_paths: CallPathMap,
    /// File import graphs keyed by path (empty string for whole repo).
    pub(crate) file_imports: HashMap<String, FileImportsAnswer>,
    /// Type hierarchies keyed by `(symbol, direction, depth)`.
    pub(crate) type_hierarchies: TypeHierarchyMap,
    /// Call graphs keyed by `(symbol, direction, depth)`.
    pub(crate) call_graphs: CallGraphMap,
    /// Outgoing data-flow boundaries keyed by source boundary.
    pub(crate) flow_reaches: HashMap<String, Vec<String>>,
    /// Incoming data-flow boundaries keyed by target boundary.
    pub(crate) flow_into: HashMap<String, Vec<String>>,
    /// Data-flow witness chains keyed by `(from, to)`.
    pub(crate) flow_between: HashMap<(String, String), Vec<Symbol>>,
    /// External links keyed by optional file filter.
    pub(crate) external_links: HashMap<Option<String>, Vec<ExternalLinkData>>,
    /// Symbol edges keyed by optional file filter.
    pub(crate) symbol_edges: HashMap<Option<String>, Vec<SymbolEdgeData>>,
    /// Unused definition pages keyed by `(page, page_size)`.
    pub(crate) unused: HashMap<(u32, u32), UnusedPageData>,
    /// Whole-codebase call cycles, when requested.
    pub(crate) cycles: Option<Vec<ClusterData>>,
    /// Whole-codebase duplicate code clusters, when requested.
    pub(crate) duplicates: Option<Vec<ClusterData>>,
    /// Detected project graph, when requested.
    pub(crate) projects: Option<ProjectGraphData>,
    /// Registered search domains, when requested.
    pub(crate) domains: Option<Vec<DomainInfoData>>,
    /// Visible codebases, when requested.
    pub(crate) codebases: Option<Vec<CodebaseInfoData>>,
    /// Active codebase status, when requested.
    pub(crate) status: Option<RepoStatusData>,
    /// Server file catalog pages keyed by `(filter, page, page_size)`.
    pub(crate) server_files: HashMap<(Option<String>, u32, u32), CatalogFilesPageData>,
    /// Server directory tree, when requested.
    pub(crate) file_tree: Option<Vec<TreeNodeData>>,
    /// Server-side file content reads keyed by request spec.
    pub(crate) server_reads: HashMap<ServerReadSpec, Option<ServerFileData>>,
    /// Server-side grep results keyed by request spec.
    pub(crate) server_greps: HashMap<ServerGrepSpec, Vec<ServerGrepHit>>,
    /// Previews keyed by change.
    pub(crate) plans: HashMap<SymbolChange, PlanData>,
    /// Approximate wire payload size in bytes, for diagnostics.
    pub(crate) wire_bytes: usize,
}

/// Per-call in-memory cache populated across replay rounds.
#[derive(Debug, Default)]
pub(crate) struct GraphCache {
    /// Pinned snapshot identifier once the first batch returns.
    pub(crate) snapshot_pin: Option<String>,
    /// Cached `ByName` answers.
    pub(crate) by_name: HashMap<String, NameLookup>,
    /// Cached `ByFile` answers.
    pub(crate) by_file: HashMap<String, Vec<Symbol>>,
    /// Cached symbols by identifier (populated from all symbol-returning lookups).
    pub(crate) symbols: HashMap<String, Symbol>,
    /// Cached `RefsTo` answers.
    pub(crate) refs_to: HashMap<String, IncomingRefs>,
    /// Cached namespace-filtered `RefsToNamespace` answers.
    pub(crate) refs_to_ns: HashMap<(String, String), IncomingRefs>,
    /// Cached `/graph/who-calls` answers.
    pub(crate) callers: HashMap<String, CallersAnswer>,
    /// Cached `RefsFrom` answers.
    pub(crate) refs_from: HashMap<String, Vec<Reference>>,
    /// Cached `Implementors` answers.
    pub(crate) implementors: HashMap<String, Vec<Symbol>>,
    /// Cached `TypeMembers` answers.
    pub(crate) type_members: HashMap<String, Vec<Symbol>>,
    /// Cached `ByMeaning` answers.
    pub(crate) by_meaning: HashMap<String, Vec<MeaningHit>>,
    /// Cached structured `Search` answers.
    pub(crate) searches: HashMap<SearchSpec, Vec<SearchResultHit>>,
    /// Cached `SymbolSearch` answers.
    pub(crate) symbol_searches: HashMap<SymbolSearchSpec, Vec<Symbol>>,
    /// Cached `SymbolAt` answers.
    pub(crate) symbol_at: HashMap<(String, u32, Option<u32>), Option<Symbol>>,
    /// Cached `CallPath` answers.
    pub(crate) call_paths: CallPathMap,
    /// Cached `FileImports` answers.
    pub(crate) file_imports: HashMap<String, FileImportsAnswer>,
    /// Cached `TypeHierarchy` answers.
    pub(crate) type_hierarchies: TypeHierarchyMap,
    /// Cached `CallGraph` answers.
    pub(crate) call_graphs: CallGraphMap,
    /// Cached `FlowReaches` answers.
    pub(crate) flow_reaches: HashMap<String, Vec<String>>,
    /// Cached `FlowInto` answers.
    pub(crate) flow_into: HashMap<String, Vec<String>>,
    /// Cached `FlowBetween` answers.
    pub(crate) flow_between: HashMap<(String, String), Vec<Symbol>>,
    /// Cached `ExternalLinks` answers.
    pub(crate) external_links: HashMap<Option<String>, Vec<ExternalLinkData>>,
    /// Cached `SymbolEdges` answers.
    pub(crate) symbol_edges: HashMap<Option<String>, Vec<SymbolEdgeData>>,
    /// Cached `Unused` pages.
    pub(crate) unused: HashMap<(u32, u32), UnusedPageData>,
    /// Cached `Cycles` answer.
    pub(crate) cycles: Option<Vec<ClusterData>>,
    /// Cached `Duplicates` answer.
    pub(crate) duplicates: Option<Vec<ClusterData>>,
    /// Cached `Projects` answer.
    pub(crate) projects: Option<ProjectGraphData>,
    /// Cached `Domains` answer.
    pub(crate) domains: Option<Vec<DomainInfoData>>,
    /// Cached `Codebases` answer.
    pub(crate) codebases: Option<Vec<CodebaseInfoData>>,
    /// Cached `Status` answer.
    pub(crate) status: Option<RepoStatusData>,
    /// Cached `ServerFiles` answers.
    pub(crate) server_files: HashMap<(Option<String>, u32, u32), CatalogFilesPageData>,
    /// Cached `FileTree` answer.
    pub(crate) file_tree: Option<Vec<TreeNodeData>>,
    /// Cached `ServerRead` answers.
    pub(crate) server_reads: HashMap<ServerReadSpec, Option<ServerFileData>>,
    /// Cached `ServerGrep` answers.
    pub(crate) server_greps: HashMap<ServerGrepSpec, Vec<ServerGrepHit>>,
    /// Cached `Plan` answers.
    pub(crate) plans: HashMap<SymbolChange, PlanData>,
}

impl GraphCache {
    /// Merge one backend batch response into the cache.
    pub(crate) fn merge(&mut self, mut response: BatchResponse) {
        if self.snapshot_pin.is_none() {
            self.snapshot_pin = response.snapshot_id.take();
        }
        self.merge_symbol_tables(
            std::mem::take(&mut response.symbols),
            std::mem::take(&mut response.by_name),
            std::mem::take(&mut response.by_file),
        );
        self.merge_graph_edges(
            std::mem::take(&mut response.refs_to),
            std::mem::take(&mut response.refs_to_ns),
            std::mem::take(&mut response.callers),
            std::mem::take(&mut response.refs_from),
            std::mem::take(&mut response.implementors),
            std::mem::take(&mut response.type_members),
            std::mem::take(&mut response.call_paths),
        );
        self.merge_extended_queries(response);
    }

    fn merge_symbol_tables(
        &mut self,
        symbols: HashMap<String, Symbol>,
        by_name: HashMap<String, NameLookup>,
        by_file: HashMap<String, Vec<Symbol>>,
    ) {
        for (id, sym) in symbols {
            self.symbols.insert(id, sym);
        }
        for (name, lookup) in by_name {
            for sym in lookup.syms.iter().chain(lookup.similar.iter()) {
                self.symbols.insert(sym.id.clone(), sym.clone());
            }
            self.by_name.insert(name, lookup);
        }
        for (path, syms) in by_file {
            let syms = dedup_same_line_ancestor_mods(syms);
            for sym in &syms {
                self.symbols.insert(sym.id.clone(), sym.clone());
            }
            self.by_file.insert(path, syms);
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Splits BatchResponse field merging to keep merge readable under too_many_lines"
    )]
    fn merge_graph_edges(
        &mut self,
        refs_to: HashMap<String, IncomingRefs>,
        refs_to_ns: HashMap<(String, String), IncomingRefs>,
        callers: HashMap<String, CallersAnswer>,
        refs_from: HashMap<String, Vec<Reference>>,
        implementors: HashMap<String, Vec<Symbol>>,
        type_members: HashMap<String, Vec<Symbol>>,
        call_paths: CallPathMap,
    ) {
        self.refs_to.extend(refs_to);
        self.refs_to_ns.extend(refs_to_ns);
        for (id, answer) in callers {
            for hit in &answer.callers {
                self.symbols
                    .insert(hit.caller.id.clone(), hit.caller.clone());
            }
            self.callers.insert(id, answer);
        }
        self.refs_from.extend(refs_from);
        for (id, syms) in implementors {
            for sym in &syms {
                self.symbols.insert(sym.id.clone(), sym.clone());
            }
            self.implementors.insert(id, syms);
        }
        for (id, syms) in type_members {
            for sym in &syms {
                self.symbols.insert(sym.id.clone(), sym.clone());
            }
            self.type_members.insert(id, syms);
        }
        for (key, chain) in call_paths {
            if let Some(syms) = &chain {
                for sym in syms {
                    self.symbols.insert(sym.id.clone(), sym.clone());
                }
            }
            self.call_paths.insert(key, chain);
        }
    }

    fn merge_extended_queries(&mut self, response: BatchResponse) {
        for hits in response.by_meaning.values() {
            for hit in hits {
                if let Some(sym) = &hit.sym {
                    self.symbols.insert(sym.id.clone(), sym.clone());
                }
            }
        }
        self.by_meaning.extend(response.by_meaning);
        self.searches.extend(response.searches);
        for (spec, syms) in response.symbol_searches {
            for sym in &syms {
                self.symbols.insert(sym.id.clone(), sym.clone());
            }
            self.symbol_searches.insert(spec, syms);
        }
        for (key, sym) in response.symbol_at {
            if let Some(s) = &sym {
                self.symbols.insert(s.id.clone(), s.clone());
            }
            self.symbol_at.insert(key, sym);
        }
        self.file_imports.extend(response.file_imports);
        for (key, hierarchy) in response.type_hierarchies {
            for node in &hierarchy.nodes {
                self.side_load_type_node(node);
            }
            self.type_hierarchies.insert(key, hierarchy);
        }
        for (key, graph) in response.call_graphs {
            for sym in &graph.nodes {
                self.symbols.insert(sym.id.clone(), sym.clone());
            }
            self.call_graphs.insert(key, graph);
        }
        self.flow_reaches.extend(response.flow_reaches);
        self.flow_into.extend(response.flow_into);
        for (key, syms) in response.flow_between {
            for sym in &syms {
                self.symbols.insert(sym.id.clone(), sym.clone());
            }
            self.flow_between.insert(key, syms);
        }
        self.external_links.extend(response.external_links);
        self.symbol_edges.extend(response.symbol_edges);
        for (key, page) in response.unused {
            for item in &page.items {
                self.symbols
                    .insert(item.symbol.id.clone(), item.symbol.clone());
            }
            self.unused.insert(key, page);
        }
        if let Some(cycles) = response.cycles {
            for cluster in &cycles {
                for sym in &cluster.symbols {
                    self.symbols.insert(sym.id.clone(), sym.clone());
                }
            }
            self.cycles = Some(cycles);
        }
        if let Some(duplicates) = response.duplicates {
            for cluster in &duplicates {
                for sym in &cluster.symbols {
                    self.symbols.insert(sym.id.clone(), sym.clone());
                }
            }
            self.duplicates = Some(duplicates);
        }
        if response.projects.is_some() {
            self.projects = response.projects;
        }
        if response.domains.is_some() {
            self.domains = response.domains;
        }
        if response.codebases.is_some() {
            self.codebases = response.codebases;
        }
        if response.status.is_some() {
            self.status = response.status;
        }
        self.server_files.extend(response.server_files);
        if response.file_tree.is_some() {
            self.file_tree = response.file_tree;
        }
        self.server_reads.extend(response.server_reads);
        self.server_greps.extend(response.server_greps);
        self.plans.extend(response.plans);
    }

    fn side_load_type_node(&mut self, node: &TypeNodeData) {
        let Some(sym) = node.to_symbol() else {
            return;
        };
        self.symbols.entry(sym.id.clone()).or_insert(sym);
    }
}

/// Drop redundant single-line ancestor `mod` / namespace declarations that
/// share a line with a deeper `mod` declaration in the same file outline.
fn dedup_same_line_ancestor_mods(syms: Vec<Symbol>) -> Vec<Symbol> {
    let mut deepest_mod_by_line: HashMap<usize, usize> = HashMap::new();
    for sym in &syms {
        if sym.kind == "mod" && sym.line == sym.end {
            let entry = deepest_mod_by_line.entry(sym.line).or_insert(0);
            *entry = (*entry).max(sym.qual.len());
        }
    }
    let mut seen_deepest_line = std::collections::HashSet::new();
    syms.into_iter()
        .filter(|sym| {
            if sym.kind != "mod" || sym.line != sym.end {
                return true;
            }
            let Some(&max_len) = deepest_mod_by_line.get(&sym.line) else {
                return true;
            };
            sym.qual.len() == max_len && seen_deepest_line.insert(sym.line)
        })
        .collect()
}

/// Find the narrowest declaration in `syms` whose line span covers `line`.
pub(crate) fn enclosing_symbol(syms: &[Symbol], line: usize) -> Option<&Symbol> {
    syms.iter()
        .filter(|sym| sym.line <= line && sym.end >= line)
        .min_by_key(|sym| sym.end.saturating_sub(sym.line))
}

/// Requested output detail level for a printed `PlaceSet`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RenderLevel {
    /// Renderer picks line, signature, or body detail to fit the token budget.
    #[default]
    Auto,
    /// One summary line per place.
    Line,
    /// Signatures and call sites.
    Sig,
    /// Full source code bodies.
    Body,
    /// Context lines around each site.
    Around,
}

/// One code place emitted by the JS runtime for rendering.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct PrintedPlace {
    /// Short display name.
    pub(crate) name: String,
    /// Enclosing symbol or qualified owner.
    #[serde(default)]
    pub(crate) owner: String,
    /// Kind (`fn`, `struct`, `file`, `line`, `lines`, etc.).
    pub(crate) kind: String,
    /// Checkout-relative path.
    pub(crate) path: String,
    /// First 1-based line number.
    pub(crate) line: usize,
    /// End 1-based line number (inclusive).
    pub(crate) end: usize,
    /// Signature or single-line preview.
    #[serde(default)]
    pub(crate) sig: String,
    /// Whether this place is in test code.
    #[serde(default)]
    pub(crate) is_test: bool,
    /// Optional symbol identifier when backed by a graph symbol.
    #[serde(default)]
    pub(crate) sym_id: Option<String>,
    /// Optional reference or call sites within this place.
    #[serde(default)]
    pub(crate) sites: Vec<Site>,
    /// Optional traversal note (e.g. `level 2, via Foo` or `through the trait: Bar`).
    #[serde(default)]
    pub(crate) note: Option<String>,
    /// Optional server-supplied inline body text (for non-code domains or
    /// remote codebases without local working-tree bytes).
    #[serde(default)]
    pub(crate) inline_text: Option<String>,
}

/// One `Places` set emitted by the JS runtime for rendering.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct PrintedSet {
    /// Places in display order.
    #[serde(default)]
    pub(crate) items: Vec<PrintedPlace>,
    /// Description of how the set was constructed.
    #[serde(default)]
    pub(crate) how: String,
    /// Requested detail level.
    #[serde(default)]
    pub(crate) level: RenderLevel,
    /// Context line count for [`RenderLevel::Around`].
    #[serde(default = "default_pad")]
    pub(crate) pad: usize,
    /// Whether the set comes from exact compiler/text lookup rather than semantic ranking.
    #[serde(default = "default_true")]
    pub(crate) exact: bool,
    /// Whether the set was explicitly truncated (e.g. `.first(N)`).
    #[serde(default)]
    pub(crate) part: bool,
    /// Lookup miss notes (e.g. "no declaration is named `foo`. Similar: ...").
    #[serde(default)]
    pub(crate) misses: Vec<String>,
    /// Count of unresolved references of the same name not proven to target this symbol.
    #[serde(default)]
    pub(crate) unresolved: usize,
    /// Total item count before print-bridge capping, when the set exceeded the
    /// renderable ceiling.
    #[serde(default)]
    pub(crate) total_count: Option<usize>,
    /// Total test-item count before print-bridge capping.
    #[serde(default)]
    pub(crate) test_count: Option<usize>,
}

const fn default_pad() -> usize {
    3
}

const fn default_true() -> bool {
    true
}

/// One value printed by an expression statement or `print()`/`console.log()`.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum PrintedValue {
    /// A `Places` collection.
    Places(PrintedSet),
    /// A plain formatted value (string, number, array, JSON object).
    Plain {
        /// Pre-formatted plain text value.
        text: String,
    },
}

/// One printed item collected during a JS run.
#[derive(Debug, Clone)]
pub(crate) struct PrintedItem {
    /// Source expression label, or empty for `print()` / `console.log()`.
    pub(crate) label: String,
    /// Captured value to render.
    pub(crate) value: PrintedValue,
}

/// Request parameters for executing one `code` program.
#[derive(Debug, Clone)]
pub(crate) struct CodeRequest {
    /// JavaScript program source.
    pub(crate) js: String,
    /// Token budget cap.
    pub(crate) budget: u32,
}

impl CodeRequest {
    /// Clamp the caller's optional token budget to the documented bounds.
    pub(crate) fn new(js: String, budget: Option<u32>) -> Self {
        let budget = budget
            .unwrap_or(DEFAULT_BUDGET_TOKENS)
            .clamp(MIN_BUDGET_TOKENS, MAX_BUDGET_TOKENS);
        Self { js, budget }
    }

    /// Character budget derived from the clamped token budget.
    pub(crate) fn budget_chars(budget_tokens: u32) -> usize {
        (budget_tokens.max(MIN_BUDGET_TOKENS) as usize)
            .saturating_mul(super::render::CHARS_PER_TOKEN)
    }
}

/// Execution telemetry for one `code` run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct CodeMetrics {
    /// Number of backend batch round trips executed.
    pub(crate) rounds: usize,
    /// Number of distinct backend lookups fetched.
    pub(crate) lookups: usize,
    /// Approximate backend response bytes received.
    pub(crate) wire_bytes: usize,
    /// Wall-clock milliseconds spent inside JS evaluation across all passes.
    pub(crate) js_ms: u64,
    /// Total wall-clock milliseconds for the complete `code` call.
    pub(crate) total_ms: u64,
}

/// Final result of executing one `code` program.
#[derive(Debug, Clone)]
pub(crate) struct CodeOutput {
    /// Rendered text returned to the agent or CLI user.
    pub(crate) text: String,
    /// Execution metrics.
    pub(crate) metrics: CodeMetrics,
}
