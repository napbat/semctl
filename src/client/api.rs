//! Hand-typed bindings for the server's REST surface. Field shapes mirror the
//! C# records 1:1 (`Semctx.Server.Api.V1.*`).
//!
//! Several fields exist only to match the wire shape, so deserialization
//! keeps the data and the types stay a true mirror of the server, even when
//! no command prints them yet.
#![expect(
    dead_code,
    reason = "wire fields mirror the server records before a command reads them"
)]

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

mod position;
pub(crate) use position::located;
pub use position::{ChunkSpan, SourcePosition, SourceRange};

/// `GET /v1/domains` row. `#[serde(rename_all = "camelCase")]`
/// keeps Rust field names `snake_case` while the wire stays
/// camelCase to match the .NET server.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainDescriptor {
    pub id: String,
    pub display_name: String,
    pub tag_schema: Vec<TagSpec>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagSpec {
    pub name: String,
    pub description: String,
    pub data_type: String,
}

/// `POST /v1/search` body. `filters` is left as
/// `serde_json::Value` until the CLI exposes the typed
/// `TagCondition` taxonomy.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchRequestBody<'a> {
    pub query: &'a str,
    pub top_k: u32,
    /// Scope to a single codebase when the MCP server is launched for one.
    /// Omitted = search everything the caller can access.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codebase_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codebase_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domains: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filters: Option<Vec<serde_json::Value>>,
    /// Restrict to these chunk kinds (`function`/`container`/`block`). The
    /// server folds it into a tag filter the engine applies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kinds: Option<Vec<String>>,
    /// Ranking bias — `"Code"` or `"Docs"` (server-side reorder).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer: Option<String>,
    /// `"Symbol"` returns full enclosing-symbol bodies (server-side snap).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub granularity: Option<String>,
}

/// `POST /v1/search` response row. A symbol match (a definition, a reference,
/// a call-graph node) carries `range` and, for a declaration, `name_range`. A
/// chunk match carries `chunk`. The snippet fields locate `snippet`, which can
/// differ from both.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub domain_id: String,
    pub id: String,
    /// The fused score of the hybrid search. It orders the hits that the
    /// reranker did not order.
    pub score: f64,
    /// The score of the reranker, when the reranker ordered this hit. Larger
    /// is more relevant. Absent for a hit after the rerank candidates and for
    /// a search without a rerank.
    #[serde(default)]
    pub rerank_score: Option<f64>,
    pub path: Option<String>,
    /// The whole declaration of a definition, or the occurrence of a
    /// reference. For an expanded search hit, the declaration of
    /// `enclosing_symbol`.
    #[serde(default)]
    pub range: Option<SourceRange>,
    /// The identifier of the declaration of `range`. `None` for a reference.
    #[serde(default)]
    pub name_range: Option<SourceRange>,
    /// The lines and bytes of a matched chunk. `None` for a symbol match.
    #[serde(default)]
    pub chunk: Option<ChunkSpan>,
    #[serde(default)]
    pub snippet_line_start: Option<u32>,
    #[serde(default)]
    pub snippet_line_end: Option<u32>,
    #[serde(default)]
    pub snippet_byte_start: Option<u32>,
    #[serde(default)]
    pub snippet_byte_end: Option<u32>,
    pub language: Option<String>,
    pub symbol: Option<String>,
    #[serde(default)]
    pub qualified_symbol: Option<String>,
    /// The declaration CONTAINING the match: `run_until` for a `dispatch` call
    /// inside it. Absent when the match IS the declaration.
    pub enclosing_symbol: Option<String>,
    /// Reference sites only: `true` when the use WRITES the symbol.
    pub is_write: Option<bool>,
    #[serde(default)]
    pub reference_namespace: Option<String>,
    #[serde(default)]
    pub reference_kind: Option<String>,
    #[serde(default)]
    pub external_target: Option<String>,
    #[serde(default)]
    pub codebase_id: Option<String>,
    /// Chunk kind — "block", "container", or "function".
    #[serde(default)]
    pub kind: String,
    pub snippet: String,
    /// Symbol-granularity searches only: `true` when `snippet` is the body of
    /// the enclosing symbol, `false` when the hit keeps its chunk snippet.
    /// Absent on every other hit.
    #[serde(default)]
    pub expanded: Option<bool>,
    /// Why a Symbol-granularity hit keeps its chunk snippet. Set only when
    /// `expanded` is `false`.
    #[serde(default)]
    pub expansion_reason: Option<ExpansionReason>,
}

/// Why a hit of a Symbol-granularity search keeps its chunk snippet instead of
/// the body of its enclosing symbol. The server sends the variant name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum ExpansionReason {
    /// The hit is a function or type chunk. Its snippet is that declaration
    /// chunk.
    SymbolChunk,
    /// No named declaration contains the hit.
    NoEnclosingSymbol,
    /// The graph of the snapshot is not complete or not reachable.
    GraphLoading,
    /// The expansion deadline of the server passed.
    Deadline,
    /// The body does not fit in the content budget of the response.
    ContentBudget,
    /// The search spans more than one codebase. Only a search of one codebase
    /// expands hits.
    MultipleProjects,
}

/// `GET /v1/codebases/{id}/graph/outline` response — a file's table of
/// contents, one entry per indexed chunk in source order.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileOutline {
    pub path: String,
    pub entries: Vec<FileOutlineEntry>,
}

/// One row of a [`FileOutline`]: one declaration of the file.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileOutlineEntry {
    pub chunk_id: String,
    /// The identifier of the declaration.
    pub name_range: SourceRange,
    /// The whole declaration.
    pub range: SourceRange,
    pub kind: String,
    pub symbol: Option<String>,
    #[serde(default)]
    pub qualified_symbol: Option<String>,
    #[serde(default)]
    pub symbol_kind: Option<String>,
    #[serde(default)]
    pub depth: u32,
    #[serde(default)]
    pub body: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileContent {
    pub path: String,
    pub content_hash: String,
    pub content: String,
    pub encoding: String,
    pub is_binary: bool,
    pub size: i64,
    pub byte_start: i64,
    pub byte_end: i64,
    pub line_start: Option<u32>,
    pub line_end: Option<u32>,
    pub truncated: bool,
}

/// One `POST .../graph/batch` result — a requested symbol + its hits.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolHits {
    pub symbol: String,
    pub hits: Vec<SearchHit>,
}

/// One node of `GET .../files/tree` — a file or a directory. Directories
/// carry `children`; files carry `size`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileTreeNode {
    pub name: String,
    pub path: String,
    pub is_directory: bool,
    #[serde(default)]
    pub size: Option<i64>,
    #[serde(default)]
    pub children: Option<Vec<FileTreeNode>>,
}

/// One `GET /v1/codebases/{id}/grep` match — file, 1-based line, line text.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrepMatch {
    pub path: String,
    pub line_number: u32,
    pub line: String,
}

/// One page of a paged endpoint — the rows plus where they sit.
///
/// `items` reads both shapes the server may send. semctx is moving its list
/// endpoints onto the standard napbat envelope, where the rows are `data`; the
/// older shape called them `items`. Accepting both is what lets a semctl that
/// is already installed keep working across that change — this binary cannot be
/// upgraded in lockstep with the server, so it has to be the tolerant side.
///
/// Drop the alias once no server sends the old name.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page<T> {
    #[serde(rename = "data", alias = "items")]
    pub items: Vec<T>,
    pub total: u32,
    #[serde(rename = "page")]
    pub number: u32,
    #[serde(rename = "pageSize")]
    pub size: u32,
}

/// One `GET /v1/codebases/{id}/files` catalog row.
/// Deployed servers report named statuses; older servers may send numeric enums.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodebaseFile {
    pub path: String,
    pub size: i64,
    #[serde(default)]
    pub status: Option<CatalogFileStatus>,
    /// Blake3 hex of the file's indexed content — the same hash the sync
    /// manifest sends (see [`ManifestEntry::hash`]). Compared against a
    /// freshly-hashed local file to flag results that lag a local edit.
    #[serde(default)]
    pub content_hash: Option<String>,
    /// When the file's chunks were last embedded. Carried for completeness
    /// (the staleness check keys on `content_hash`).
    #[serde(default)]
    pub embedded_at: Option<String>,
}

/// Per-file catalog evidence. Unknown names and undocumented numeric values are
/// retained as unknown, never inferred from an aggregate sync job.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum CatalogFileStatus {
    Name(String),
    Number(i64),
}

impl CatalogFileStatus {
    pub(crate) fn indexing(&self) -> &'static str {
        // Verified against the deployed catalog API, not enum ordinals.
        match self {
            Self::Name(name) => match name.as_str() {
                "Pending" => "pending",
                "Embedded" => "ready",
                "Failed" => "failed",
                _ => "unknown",
            },
            Self::Number(_) => "unknown",
        }
    }
}

/// `GET /v1/codebases/{id}/graph/trace` — a symbol's definition plus its
/// direct callers and callees, pre-classified by the server.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceResult {
    pub definition: Vec<SearchHit>,
    pub callers: Vec<SearchHit>,
    pub callees: Vec<SearchHit>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallEdge {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallGraph {
    pub nodes: Vec<SearchHit>,
    pub edges: Vec<CallEdge>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphCluster {
    pub index: u32,
    pub size: u32,
    pub chunks: Vec<SearchHit>,
    pub hash: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnusedDefinition {
    pub definition: SearchHit,
    pub reason: String,
    pub completeness_caveat: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolSearchHit {
    pub codebase_id: String,
    pub path: String,
    /// The identifier of the declaration.
    pub name_range: SourceRange,
    /// The whole declaration.
    pub range: SourceRange,
    pub name: String,
    pub qualified_name: String,
    pub kind: String,
    pub project: Option<String>,
    pub language: String,
    pub score: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypeHierarchyNode {
    pub identity: String,
    pub name: String,
    pub qualified_name: String,
    pub path: Option<String>,
    /// The identifier of the declaration. `None` for an external type.
    #[serde(default)]
    pub name_range: Option<SourceRange>,
    /// The whole declaration. `None` for an external type.
    #[serde(default)]
    pub range: Option<SourceRange>,
    pub kind: String,
    pub external: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypeHierarchyEdge {
    pub subtype: String,
    pub supertype: String,
    pub relation: String,
    pub origin: String,
    pub depth: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypeHierarchy {
    pub roots: Vec<String>,
    pub nodes: Vec<TypeHierarchyNode>,
    pub edges: Vec<TypeHierarchyEdge>,
    pub complete: bool,
    pub caveat: Option<String>,
}

/// One file→file import edge — `GET .../graph/imports`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportEdge {
    pub from: String,
    pub to: String,
    pub import_path: String,
}

/// One reference→definition binding — `GET .../graph/symbol-edges`.
/// `name_range` and `range` locate the definition in `to_file`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolEdge {
    pub from_file: String,
    pub name: String,
    pub to_file: String,
    pub moniker: String,
    pub name_range: SourceRange,
    pub range: SourceRange,
}

/// One resolved cross-codebase link — `GET .../graph/external-links`.
/// Keyed by package coordinate (`ecosystem` + `target_package`) and
/// `descriptor`; `confidence` ranks candidates when several visible
/// codebases satisfy the same coordinate.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalLink {
    pub from_file: String,
    pub import_path: String,
    pub ecosystem: String,
    pub target_package: String,
    pub descriptor: String,
    pub target_codebase_id: String,
    pub target_file: String,
    pub target_name: String,
    pub confidence: i32,
    /// The exact declaration that the link lands on, when the server resolved
    /// one.
    #[serde(default)]
    pub native_target: Option<NativeLanding>,
}

/// The positions of the declaration that an [`ExternalLink`] lands on, in
/// `target_file`. Both are `None` for a module landing.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeLanding {
    #[serde(default)]
    pub name_range: Option<SourceRange>,
    #[serde(default)]
    pub range: Option<SourceRange>,
}

/// `GET /v1/codebases/{id}/projects` — the detected project graph.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectGraph {
    pub projects: Vec<ProjectDto>,
    pub groups: Vec<ProjectGroupDto>,
}

/// A leaf project (one buildable unit, rooted at a manifest).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDto {
    pub kind: String,
    pub name: String,
    pub root: String,
    pub config_file: Option<String>,
    pub file_count: u32,
}

/// A group (workspace / solution) containing leaf projects or sub-groups.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectGroupDto {
    pub kind: String,
    pub name: String,
    pub root: String,
    pub children: Vec<String>,
}

/// A `GET /v1/codebases` row. Registration matches on `slug`, and uses
/// `source_kind` to keep a checkout-specific slug from adopting a codebase the
/// server pulls. The server serializes that enum as the number `0` today;
/// [`is_local_source`](super::is_local_source) also tolerates a future string
/// representation.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodebaseSummary {
    pub id: String,
    pub slug: String,
    #[serde(default)]
    pub display_name: String,
    pub remote_url: Option<String>,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub visibility: serde_json::Value,
    #[serde(default)]
    pub source_kind: serde_json::Value,

    #[serde(default)]
    pub graph_generation: i64,
    #[serde(default)]
    pub graph_materialized_generation: i64,
    #[serde(default)]
    pub graph_artifact_manifest_hash: Option<String>,
    #[serde(default)]
    pub graph_fresh: bool,
    #[serde(default)]
    pub local_checkout_bound: bool,
}

/// The declaration that a symbolic edit targets: a qualified name, or a
/// position. The server takes the character column that every output prints
/// and converts it to bytes itself.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SymbolTargetRequest {
    /// Qualified identity of the declaration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qualified_name: Option<String>,
    /// Codebase-relative path of a position target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// 1-based line of a position target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// 1-based character column of a position target, as `path:line:column`
    /// in the outputs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent server protocol options"
)]
pub struct RenameSymbolRequest {
    pub target: SymbolTargetRequest,
    pub new_name: String,
    pub include_comments: bool,
    pub include_strings: bool,
    pub include_unresolved_text: bool,
    pub allow_uncertain: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SafeDeleteSymbolRequest {
    pub target: SymbolTargetRequest,
    pub allow_uncertain: bool,
    pub allow_public_without_known_consumers: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reflection_patterns: Option<Vec<String>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceSymbolBodyRequest {
    pub target: SymbolTargetRequest,
    pub replacement: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InsertSymbolRequest {
    pub target: SymbolTargetRequest,
    pub source: String,
}

/// One occurrence that a plan did not rewrite, and why.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct EditSite {
    /// Empty for an issue of the whole plan.
    pub path: String,
    /// The occurrence. `None` for an issue of the whole plan.
    #[serde(default)]
    pub range: Option<SourceRange>,
    pub category: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ByteEdit {
    pub start: u64,
    pub end: u64,
    pub replacement: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FileEditPlan {
    pub path: String,
    pub preimage_hash: String,
    pub edits: Vec<ByteEdit>,
    pub expected_postimage_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FormatterStep {
    pub program: String,
    pub arguments: Vec<String>,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceEditPlan {
    pub schema_version: u32,
    pub plan_id: String,
    pub operation: String,
    pub codebase_id: String,
    pub graph_generation: u64,
    pub source_identity: String,
    pub graph_complete: bool,
    pub provider_generations_current: bool,
    pub dependent_codebases: Vec<String>,
    pub applicable: bool,
    pub confidence: String,
    pub files: Vec<FileEditPlan>,
    pub warnings: Vec<String>,
    pub refusal_reasons: Vec<String>,
    pub unresolved_sites: Vec<EditSite>,
    pub uncertain_sites: Vec<EditSite>,
    pub formatter: Option<FormatterStep>,
    pub rendered_diff: String,
}

/// One row of `GET /v1/codebases/{id}/versions` — an indexed copy of a
/// codebase. A project holds the copy the server pulls plus one per checkout
/// syncing to it, and `is_canonical` marks the one a search reads by default.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodebaseVersionSummary {
    pub id: String,
    pub source_id: String,
    #[serde(default)]
    pub is_canonical: bool,
    #[serde(default)]
    pub source_kind: serde_json::Value,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub files: i64,
}

/// `GET /v1/whoami` — who the caller is, and what this server can do.
///
/// Only the capability list is read here; the identity half is what the auth
/// commands use. A server too old to report capabilities sends no such field,
/// and the empty default is the honest answer for it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Whoami {
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// A codebase holds copies, so clones of a repository belong in one codebase
/// rather than needing one each. Without it, resolving by project would put
/// two checkouts on one codebase of a server that keeps only one manifest —
/// and they would delete each other's files on every sync.
pub const CAPABILITY_CODEBASE_VERSIONS: &str = "codebase-versions";

/// The server decides what project a registration belongs to, from the remote
/// the request already carries, and answers with the codebase that owns it.
///
/// Against a server reporting this, the client MUST NOT pick a codebase by
/// slug. A slug is a label there — two codebases may share one — so a match is
/// no longer evidence of anything, and adopting on it is how a checkout ends up
/// pushing its manifest into an unrelated repository that happened to be
/// cloned into a directory of the same name.
pub const CAPABILITY_PROJECT_KEYS: &str = "project-keys";

/// The server takes binary file content in a sync upload: a file with the
/// kind `Binary` carries the Base64 of its bytes. An older server stores every
/// upload as text, so against it the client offers no binary file.
pub const CAPABILITY_BINARY_CONTENT: &str = "binary-content";

/// `POST /v1/codebases` body. `sourceKind` and `visibility` are omitted on
/// purpose — the server defaults them to `Local` / `Personal`, exactly what
/// a locally-indexed working copy should be. `vcs` is sent only for a git
/// checkout.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateCodebaseRequest<'a> {
    pub slug: &'a str,
    pub display_name: &'a str,
    /// Opaque identity of the checkout registering it. The server files the
    /// first copy under this, so the checkout owns it from the start rather
    /// than adopting a placeholder on its first sync.
    pub source_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vcs: Option<CodebaseVcsInfo>,
}

/// VCS metadata for a create request. `vcs` (the system discriminator) is
/// omitted so the server defaults it to Git.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodebaseVcsInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ref_name: Option<String>,
    pub dirty: bool,
}

/// One file in a `POST /v1/codebases/{id}/sync` manifest.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestEntry {
    pub path: String,
    pub hash: String,
    pub size: i64,
}

/// `POST /v1/codebases/{id}/sync` body — the full current file list.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncManifestRequest {
    pub files: Vec<ManifestEntry>,
    /// Opaque identity of the local checkout issuing this full manifest.
    pub source_id: String,
    /// Where this checkout is standing right now. Sent every sync, because a
    /// working copy is one directory that moves between branches — the copy
    /// the server keeps for it should say where it is, not where it started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vcs: Option<CheckoutVcsInfo>,
}

/// What a checkout reports about itself on a sync.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutVcsInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ref_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    pub dirty: bool,
    /// The remote this working copy tracks right now.
    ///
    /// Sent every sync rather than only at registration, because it moves: a
    /// repository is renamed or transferred, and a remote is re-pointed. The
    /// project a codebase belongs to is derived from this server-side, so a
    /// server told once and never again holds an identity that has drifted away
    /// from what the checkout actually tracks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
}

/// The diff the server computed — paths whose content must be uploaded, and
/// paths it will delete. (`status` is an enum-number on the wire; skipped.)
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncPlan {
    /// The codebase the plan is actually against.
    ///
    /// Usually the one that was posted to. When it is not, this checkout has
    /// been moved: its remote no longer names the project it was filed under,
    /// so the server put it where it belongs and said so. Following that is not
    /// optional — carrying on with the old id starts a second copy in a project
    /// this checkout has left.
    ///
    /// `None` from a server too old to move anything, where the id posted to is
    /// by definition the right one.
    pub codebase_id: Option<String>,
    pub job_id: String,
    pub need_content: Vec<String>,
    pub to_delete: Vec<String>,
}

/// One uploaded file in a `PUT /v1/codebases/{id}/sync/{jobId}` body.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncFileContent {
    pub path: String,
    /// The text of the file, or the Base64 of its bytes when `kind` is
    /// [`SyncContentKind::Binary`].
    pub content: String,
    /// The content's manifest hash. Lets a later sync plan see the path is
    /// already staged server-side and skip re-requesting its content.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// Absent for text, which keeps the request of a text upload as an older
    /// server reads it. Only a server with [`CAPABILITY_BINARY_CONTENT`] reads
    /// the field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<SyncContentKind>,
}

/// The kind of the content of one uploaded file, as the client declares it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum SyncContentKind {
    /// Bytes that are not text: not UTF-8, or with a NUL byte.
    Binary,
}

/// `PUT /v1/codebases/{id}/sync/{jobId}` body — content for the changed paths.
/// A multi-batch upload marks every batch but the last `final: false` (the
/// server stages them); the last — possibly empty — PUT completes the sync
/// and queues the job. Absent means final, so one-PUT uploads are unchanged.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncContentRequest {
    pub files: Vec<SyncFileContent>,
    /// Must match the source that created the sync plan.
    pub source_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#final: Option<bool>,
}

/// `GET /v1/jobs/{id}` — an index job's progress. `completed_at` is the
/// terminal signal (set once the worker finishes, success or fail);
/// `error` is set only on failure.
///
/// The server embeds nothing itself: docstore derives the chunks and the
/// embeddings of the staged snapshot. `files_embedded` counts the files that
/// docstore reports ready, so it grows while docstore derives, not while the
/// client uploads. The job completes after the code graph of the snapshot.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobStatus {
    /// The server may omit plan/deletion counters. Absence is unknown, not zero.
    #[serde(default)]
    pub files_to_embed: Option<i64>,
    #[serde(default)]
    pub files_to_delete: Option<i64>,
    pub files_embedded: i64,
    #[serde(default)]
    pub files_deleted: Option<i64>,
    pub files_failed: i64,
    /// The chunk count of the copy's published snapshot. Set when docstore
    /// completed the derivations of the job.
    #[serde(default)]
    pub chunk_count: Option<i64>,
    #[serde(default)]
    pub error: Option<String>,
    /// The worker stage: `Deriving` while docstore derives the staged files,
    /// `Graph` while the published snapshot waits for its code graph. Absent
    /// from a server older than these stages.
    #[serde(default)]
    pub current_stage: Option<String>,
    /// Files per second: the latest sample while docstore derives, then the
    /// average of the job.
    #[serde(default)]
    pub operations_per_second: Option<f64>,
    /// Set once the worker picks the job up (i.e. it's running).
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub completed_at: Option<String>,
}

/// Identity's `GET /v1/tenants` response. We hit identity directly for tenant
/// discovery — tenant membership is identity's source of truth, not the semctx
/// server's surface.
#[derive(Debug, Deserialize)]
pub struct TenantsEnvelope {
    pub success: bool,
    pub data: Option<TenantsPage>,
}

/// The tenants Identity returned, in whichever shape it sent them.
///
/// Identity is moving its list endpoints onto the standard napbat envelope,
/// where `data` is the rows; before that `data` was an object holding `items`.
///
/// semctl is installed on machines and cannot be upgraded in step with the
/// server, so it reads both. Without this, an older binary fails at login —
/// tenant selection is part of `semctl auth login` — and the only fix available
/// to the person holding it is to upgrade before they can authenticate.
///
/// Drop `Legacy` once no deployed Identity sends it.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum TenantsPage {
    Rows(Vec<TenantDto>),
    Legacy { items: Vec<TenantDto> },
}

impl TenantsPage {
    /// The rows, however they arrived.
    pub fn into_rows(self) -> Vec<TenantDto> {
        match self {
            Self::Rows(rows) => rows,
            Self::Legacy { items } => items,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TenantDto {
    pub id: String,
    pub name: String,
    pub slug: String,
    #[serde(default)]
    pub role_name: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A row shape shared by both cases below, so the assertions differ only in
    /// where the rows were found.
    #[derive(Debug, Deserialize, PartialEq)]
    struct Row {
        id: u32,
    }

    #[test]
    fn a_page_reads_the_standard_envelope() {
        let page: Page<Row> = serde_json::from_str(
            r#"{"success":true,"httpStatusCode":200,"errors":null,
                "data":[{"id":1}],"page":0,"pageSize":25,"count":1,"total":1,
                "totalPages":1,"remainingItems":0,"remainingPages":0,"hasMore":false}"#,
        )
        .expect("the standard envelope must parse");

        assert_eq!(page.items, vec![Row { id: 1 }]);
        assert_eq!(page.total, 1);
        assert_eq!(page.size, 25);
    }

    #[test]
    fn a_page_still_reads_the_older_shape() {
        // An installed semctl talks to whatever server it finds. Until every
        // deployment has moved, that is sometimes one that still says `items`.
        let page: Page<Row> = serde_json::from_str(
            r#"{"success":true,"items":[{"id":1}],"total":1,"page":0,"pageSize":25}"#,
        )
        .expect("the older shape must still parse");

        assert_eq!(page.items, vec![Row { id: 1 }]);
    }

    #[test]
    fn tenants_read_the_standard_envelope() {
        let envelope: TenantsEnvelope = serde_json::from_str(
            r#"{"success":true,"data":[{"id":"t1","name":"Napbat","slug":"napbat"}],
                "page":0,"pageSize":1000,"total":1}"#,
        )
        .expect("the standard envelope must parse");

        let rows = envelope.data.map_or_default(TenantsPage::into_rows);

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].slug, "napbat");
    }

    #[test]
    fn tenants_still_read_the_older_shape() {
        // Tenant selection happens during `semctl auth login`. If this stopped
        // parsing, the only fix available to the person holding the binary
        // would be to upgrade it before they could authenticate.
        let envelope: TenantsEnvelope = serde_json::from_str(
            r#"{"success":true,"data":{"items":[{"id":"t1","name":"Napbat","slug":"napbat"}],
                "total":1,"page":0,"pageSize":1000}}"#,
        )
        .expect("the older shape must still parse");

        let rows = envelope.data.map_or_default(TenantsPage::into_rows);

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].slug, "napbat");
    }

    #[test]
    fn catalog_status_uses_verified_names_and_keeps_legacy_or_future_values_unknown() {
        for (status, expected) in [
            (serde_json::json!("Pending"), "pending"),
            (serde_json::json!("Embedded"), "ready"),
            (serde_json::json!("Failed"), "failed"),
            (serde_json::json!("NewBackendState"), "unknown"),
            (serde_json::json!(0), "unknown"),
            (serde_json::json!(999), "unknown"),
        ] {
            let file: CodebaseFile = serde_json::from_value(serde_json::json!({
                "path":"a.rs", "size":1, "status":status
            }))
            .unwrap();
            assert_eq!(file.status.unwrap().indexing(), expected);
        }
        let file: CodebaseFile = serde_json::from_str(r#"{"path":"a.rs","size":1}"#).unwrap();
        assert!(file.status.is_none());
    }
}
