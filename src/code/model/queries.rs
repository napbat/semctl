//! Extended query specifications and structured response models for full
//! `semctx` read-API parity inside the `code` REPL.

use serde::{Deserialize, Serialize};

use super::{Symbol, SyncStateData};

/// Normalized parameters for `search(query, opts)` (`POST /v1/search`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub(crate) struct SearchSpec {
    /// Query text.
    pub(crate) query: String,
    /// Maximum hits requested from the server (`1..=1000`).
    pub(crate) top_k: u32,
    /// Optional domain filter (`["code"]`, `["docs"]`, etc.).
    #[serde(default)]
    pub(crate) domains: Vec<String>,
    /// Optional server scope lens (`"Local"`, `"Personal"`, `"Organization"`, `"Global"`).
    #[serde(default)]
    pub(crate) scope: Option<String>,
    /// Optional explicit codebase identifiers.
    #[serde(default)]
    pub(crate) codebase_ids: Vec<String>,
    /// Optional chunk kind filter (`"function"`, `"container"`, `"block"`).
    #[serde(default)]
    pub(crate) kinds: Vec<String>,
    /// Optional ranking bias (`"Code"`, `"Docs"`).
    #[serde(default)]
    pub(crate) prefer: Option<String>,
    /// Optional serialized JSON tag filters passed through to `/v1/search`.
    #[serde(default)]
    pub(crate) filters_json: Option<String>,
}

/// One rich hit returned by `POST /v1/search` (supports both code and non-code domains).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct SearchResultHit {
    /// Domain identifier (such as `"code"` or `"docs"`).
    pub(crate) domain_id: String,
    /// Hit identifier.
    pub(crate) id: String,
    /// Fused ranking score.
    pub(crate) score: f64,
    /// Codebase identifier when multi-codebase or cross-scope.
    pub(crate) codebase_id: Option<String>,
    /// Path if the hit belongs to a file.
    pub(crate) path: Option<String>,
    /// 1-based start line.
    pub(crate) line: usize,
    /// Optional 1-based end line.
    pub(crate) end: Option<usize>,
    /// Short symbol name, if any.
    pub(crate) symbol: Option<String>,
    /// Qualified symbol name, if any.
    pub(crate) qualified_symbol: Option<String>,
    /// Normalized kind (`fn`, `struct`, `doc`, `block`, etc.).
    pub(crate) kind: String,
    /// Server-provided snippet text (also used for non-code or remote hits).
    pub(crate) snippet: String,
}

/// Normalized parameters for `symbols(query, opts)` (`GET /graph/symbols`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub(crate) struct SymbolSearchSpec {
    /// Query text.
    pub(crate) query: String,
    /// Match mode (`Exact`, `Prefix`, `Substring`, `Fuzzy`).
    pub(crate) mode: String,
    /// Optional symbol kind filter.
    #[serde(default)]
    pub(crate) kinds: Vec<String>,
    /// Optional path prefix filter.
    #[serde(default)]
    pub(crate) path_prefix: Option<String>,
    /// Optional project filter.
    #[serde(default)]
    pub(crate) project: Option<String>,
    /// Optional language filter.
    #[serde(default)]
    pub(crate) language: Option<String>,
    /// Maximum hits (`1..=500`).
    pub(crate) limit: u32,
}

/// One resolved caller returned by `/graph/who-calls`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CallerHit {
    /// Calling declaration.
    pub(crate) caller: Symbol,
    /// File containing the call site.
    pub(crate) path: String,
    /// 1-based line of the call site.
    pub(crate) line: usize,
}

/// Answer to [`super::LookupKey::Callers`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CallersAnswer {
    /// Whether the backend answered directly via `/graph/who-calls`.
    /// `false` tells the prelude to fall back to `refsTo` (offline fixtures).
    pub(crate) supported: bool,
    /// Direct calling declarations.
    pub(crate) callers: Vec<CallerHit>,
    /// Unresolved same-name reference count when known.
    pub(crate) unresolved: usize,
}

/// One file-to-file import edge from `/graph/imports`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ImportEdgeData {
    /// Importing file path.
    pub(crate) from: String,
    /// Imported target file path.
    pub(crate) to: String,
    /// Raw import specifier string.
    pub(crate) import_path: String,
}

/// Answer to [`super::LookupKey::FileImports`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileImportsAnswer {
    /// Whether the backend answered directly via `/graph/imports`.
    pub(crate) supported: bool,
    /// Import edges touching the queried path (or all paths when empty).
    pub(crate) edges: Vec<ImportEdgeData>,
}

/// One node in a `/graph/type-hierarchy` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TypeNodeData {
    /// Opaque type identity used by edges and roots.
    pub(crate) identity: String,
    /// Short type name.
    pub(crate) name: String,
    /// Qualified type name.
    pub(crate) qualified_name: String,
    /// Declaration path, or `None` for an external type.
    pub(crate) path: Option<String>,
    /// 1-based start line.
    pub(crate) line: usize,
    /// 1-based end line.
    pub(crate) end: usize,
    /// Normalized kind (`struct`, `trait`, `class`, `interface`, etc.).
    pub(crate) kind: String,
    /// Whether this type lives outside the indexed codebase.
    pub(crate) external: bool,
}

impl TypeNodeData {
    /// Synthesize a [`super::Symbol`] when this node declares a local path.
    pub(crate) fn to_symbol(&self) -> Option<super::Symbol> {
        let path = self.path.as_ref()?;
        let qual = if self.qualified_name.is_empty() {
            if self.name.is_empty() {
                self.identity.clone()
            } else {
                self.name.clone()
            }
        } else {
            self.qualified_name.clone()
        };
        let name = if self.name.is_empty() {
            qual.clone()
        } else {
            self.name.clone()
        };
        let kind = if self.kind.is_empty() {
            "type".to_owned()
        } else {
            crate::code::kinds::normalize_kind(&self.kind)
        };
        let owner = crate::code::kinds::owner_from_qual(&qual);
        let sig = format!("{kind} {qual}");
        Some(super::Symbol {
            id: qual.clone(),
            name,
            owner,
            qual,
            kind,
            path: path.clone(),
            line: self.line,
            end: self.end,
            sig,
            is_test: crate::code::local::is_test_path(path),
            parent_id: None,
            impl_ids: Vec::new(),
            children_ids: Vec::new(),
        })
    }
}

/// One edge in a `/graph/type-hierarchy` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TypeEdgeData {
    /// Subtype node identity.
    pub(crate) subtype: String,
    /// Supertype node identity.
    pub(crate) supertype: String,
    /// Relation kind (`implements`, `extends`, etc.).
    pub(crate) relation: String,
    /// Origin (`declared`, `structural`, etc.).
    pub(crate) origin: String,
    /// Hop distance from root.
    pub(crate) depth: u32,
}

/// Full `/graph/type-hierarchy` response cached per `(symbol, direction, depth)`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TypeHierarchyData {
    /// Root type identities.
    pub(crate) roots: Vec<String>,
    /// All types in the subgraph.
    pub(crate) nodes: Vec<TypeNodeData>,
    /// Subtype-to-supertype relations.
    pub(crate) edges: Vec<TypeEdgeData>,
    /// Whether the server considers the hierarchy complete.
    pub(crate) complete: bool,
    /// Optional completeness caveat.
    pub(crate) caveat: Option<String>,
}

/// One directed edge in a `/graph/call-graph` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CallGraphEdgeData {
    /// Caller symbol identifier.
    pub(crate) from: String,
    /// Callee symbol identifier.
    pub(crate) to: String,
}

/// Full `/graph/call-graph` response cached per `(symbol, direction, depth)`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CallGraphData {
    /// Symbols in the call graph.
    pub(crate) nodes: Vec<Symbol>,
    /// Directed caller-to-callee edges.
    pub(crate) edges: Vec<CallGraphEdgeData>,
}

/// One entry in `/graph/unused`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UnusedItemData {
    /// Unused symbol declaration.
    pub(crate) symbol: Symbol,
    /// Reason reported by the server.
    pub(crate) reason: String,
    /// Completeness caveat reported by the server.
    pub(crate) caveat: String,
}

/// One page of `/graph/unused`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UnusedPageData {
    /// 0-based page index.
    pub(crate) page: u32,
    /// Total unused definitions reported by the server.
    pub(crate) total: u32,
    /// Rows on this page.
    pub(crate) items: Vec<UnusedItemData>,
}

/// One cycle or duplicate cluster from `/graph/cycles` or `/graph/duplicates`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ClusterData {
    /// Cluster index.
    pub(crate) index: u32,
    /// Optional content/AST hash (for duplicates).
    pub(crate) hash: Option<String>,
    /// Member declarations in this cluster.
    pub(crate) symbols: Vec<Symbol>,
}

/// One cross-codebase resolved import from `/graph/external-links`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ExternalLinkData {
    /// Importing file path in this codebase.
    pub(crate) from_file: String,
    /// Raw import specifier.
    pub(crate) import_path: String,
    /// Package ecosystem (such as `cargo`, `npm`, `nuget`).
    pub(crate) ecosystem: String,
    /// Target package name.
    pub(crate) target_package: String,
    /// Descriptor inside the package.
    pub(crate) descriptor: String,
    /// Resolved target codebase identifier.
    pub(crate) target_codebase_id: String,
    /// Resolved target file path.
    pub(crate) target_file: String,
    /// Resolved target symbol or module name.
    pub(crate) target_name: String,
    /// Target 1-based line, when resolved to a declaration.
    pub(crate) target_line: Option<usize>,
    /// Confidence score.
    pub(crate) confidence: i32,
}

/// One reference-to-definition symbol binding from `/graph/symbol-edges`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SymbolEdgeData {
    /// File containing the reference.
    pub(crate) from_file: String,
    /// Referenced symbol name.
    pub(crate) name: String,
    /// File containing the definition.
    pub(crate) to_file: String,
    /// 1-based definition line.
    pub(crate) to_line: usize,
    /// Stable symbol moniker.
    pub(crate) moniker: String,
}

/// Detected workspace/project graph from `/projects`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProjectGraphData {
    /// Leaf buildable projects.
    pub(crate) projects: Vec<ProjectInfoData>,
    /// Workspace or solution groups.
    pub(crate) groups: Vec<ProjectGroupData>,
}

/// One leaf project entry from `/projects`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProjectInfoData {
    /// Project kind (`cargo`, `csproj`, `npm`, etc.).
    pub(crate) kind: String,
    /// Project name.
    pub(crate) name: String,
    /// Relative root directory.
    pub(crate) root: String,
    /// Manifest file path, if any.
    pub(crate) config_file: Option<String>,
    /// File count in the project.
    pub(crate) file_count: u32,
}

/// One workspace/solution group from `/projects`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProjectGroupData {
    /// Group kind.
    pub(crate) kind: String,
    /// Group name.
    pub(crate) name: String,
    /// Relative root directory.
    pub(crate) root: String,
    /// Child project names or paths.
    pub(crate) children: Vec<String>,
}

/// One registered domain descriptor from `/v1/domains`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DomainInfoData {
    /// Domain identifier.
    pub(crate) id: String,
    /// Display name.
    pub(crate) display_name: String,
    /// Supported tag filters.
    pub(crate) tags: Vec<DomainTagData>,
}

/// One filterable tag schema entry on a domain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DomainTagData {
    /// Tag name.
    pub(crate) name: String,
    /// Tag value type.
    pub(crate) data_type: String,
    /// Human description.
    pub(crate) description: String,
}

/// One visible codebase summary from `/v1/codebases`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CodebaseInfoData {
    /// Immutable codebase identifier.
    pub(crate) id: String,
    /// Slug.
    pub(crate) slug: String,
    /// Display name.
    pub(crate) display_name: String,
    /// Source kind (`Local` or `Vcs`).
    pub(crate) source_kind: String,
    /// Visibility (`Personal`, `Organization`, `Global`).
    pub(crate) visibility: String,
    /// Indexed revision, if known.
    pub(crate) revision: Option<String>,
    /// Current graph generation.
    pub(crate) graph_generation: i64,
    /// Materialized graph generation.
    pub(crate) graph_materialized_generation: i64,
    /// Whether the graph is fresh.
    pub(crate) graph_fresh: bool,
}

/// One indexed copy row from `/v1/codebases/{id}/versions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CopyInfoData {
    /// Copy identifier.
    pub(crate) id: String,
    /// Source identity.
    pub(crate) source_id: String,
    /// Whether this copy is the canonical copy.
    pub(crate) is_canonical: bool,
    /// Indexed revision, if known.
    pub(crate) revision: Option<String>,
    /// Number of indexed files in this copy.
    pub(crate) files: i64,
}

/// Combined codebase binding, stats, and copy status from `repo.status()`.
///
/// The fields before `copies` describe one copy: the copy of this checkout,
/// else the canonical copy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RepoStatusData {
    /// Codebase identifier.
    pub(crate) codebase: String,
    /// Server URL.
    pub(crate) server: String,
    /// Identifier of the copy that the fields describe.
    pub(crate) copy: Option<String>,
    /// Indexed revision.
    pub(crate) revision: Option<String>,
    /// Whether the graph describes the last indexed files.
    pub(crate) graph_fresh: bool,
    /// Graph generation. The server reports it for the canonical copy only.
    pub(crate) graph_generation: Option<i64>,
    /// Materialized graph generation, also for the canonical copy only.
    pub(crate) graph_materialized_generation: Option<i64>,
    /// Embedded file count.
    pub(crate) embedded_files: u64,
    /// Skipped file count (for example build output).
    pub(crate) skipped_files: u64,
    /// Failed file count.
    pub(crate) failed_files: u64,
    /// Pending file count.
    pub(crate) pending_files: u64,
    /// Sync state of this checkout. Absent when no coordinator serves it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sync: Option<SyncStateData>,
    /// Indexed copies of this codebase.
    pub(crate) copies: Vec<CopyInfoData>,
}

/// One catalog file row from `/v1/codebases/{cb}/files`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CatalogFileData {
    /// Codebase-relative path.
    pub(crate) path: String,
    /// Byte size.
    pub(crate) size: i64,
    /// Index status (`ready`, `pending`, `skipped`, `failed`, `unknown`).
    pub(crate) status: String,
    /// Skip note if skipped (such as `skipped: build output`).
    pub(crate) skip_note: Option<String>,
    /// BLAKE3 content hash if indexed.
    pub(crate) content_hash: Option<String>,
}

/// One page of catalog files from `repo.files(...)`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CatalogFilesPageData {
    /// 0-based page index.
    pub(crate) page: u32,
    /// Total files reported by the server.
    pub(crate) total: u32,
    /// Files matching the request.
    pub(crate) files: Vec<CatalogFileData>,
}

/// One node from `/v1/codebases/{cb}/files/tree`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TreeNodeData {
    /// Entry name.
    pub(crate) name: String,
    /// Codebase-relative path.
    pub(crate) path: String,
    /// Whether this node is a directory.
    pub(crate) is_directory: bool,
    /// Byte size for files.
    pub(crate) size: Option<i64>,
    /// Index status for files.
    pub(crate) status: Option<String>,
    /// Skip note for skipped files.
    pub(crate) skip_note: Option<String>,
    /// Child entries for directories.
    pub(crate) children: Vec<TreeNodeData>,
}

/// Parameters for `repo.read(path, opts)` (`GET /files/content`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub(crate) struct ServerReadSpec {
    /// Codebase-relative path.
    pub(crate) path: String,
    /// Optional historical revision or content hash.
    #[serde(default)]
    pub(crate) revision: Option<String>,
    /// Optional 1-based inclusive line range.
    #[serde(default)]
    pub(crate) line_start: Option<u32>,
    /// Optional 1-based inclusive end line.
    #[serde(default)]
    pub(crate) line_end: Option<u32>,
    /// Optional 0-based inclusive byte start.
    #[serde(default)]
    pub(crate) byte_start: Option<u64>,
    /// Optional 0-based exclusive byte end.
    #[serde(default)]
    pub(crate) byte_end: Option<u64>,
}

/// Server file content response from `GET /files/content`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ServerFileData {
    /// Codebase-relative path.
    pub(crate) path: String,
    /// Content hash.
    pub(crate) content_hash: String,
    /// File text (or empty if binary/missing).
    pub(crate) content: String,
    /// Encoding reported by the server.
    pub(crate) encoding: String,
    /// Whether the file is binary.
    pub(crate) is_binary: bool,
    /// Total file size in bytes.
    pub(crate) size: i64,
    /// Returned byte range start.
    pub(crate) byte_start: i64,
    /// Returned byte range end.
    pub(crate) byte_end: i64,
    /// Returned 1-based line start, if known.
    pub(crate) line_start: Option<u32>,
    /// Returned 1-based line end, if known.
    pub(crate) line_end: Option<u32>,
    /// Whether the server truncated the response.
    pub(crate) truncated: bool,
    /// Skip note if the server skipped deriving symbols/chunks.
    pub(crate) skip_note: Option<String>,
}

/// Parameters for `repo.grep(pattern, opts)` (`GET /grep`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub(crate) struct ServerGrepSpec {
    /// Pattern string.
    pub(crate) pattern: String,
    /// Whether to interpret `pattern` as a regex.
    pub(crate) regex: bool,
    /// Case-insensitive matching.
    pub(crate) ignore_case: bool,
    /// Optional file or directory path filter.
    #[serde(default)]
    pub(crate) path: Option<String>,
    /// Maximum matches (`1..=1000`).
    pub(crate) max: u32,
}

/// One match row from `GET /grep`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ServerGrepHit {
    /// Codebase-relative path.
    pub(crate) path: String,
    /// 1-based line number.
    pub(crate) line: usize,
    /// Matching line text.
    pub(crate) text: String,
}
