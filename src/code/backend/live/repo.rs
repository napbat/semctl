//! Search, analysis, orientation, and canonical-content fetchers for
//! [`super::LiveRestBackend`].

use std::fmt::Write as _;

use crate::client::{Client, api};
use crate::code::model::{
    CatalogFileData, CatalogFilesPageData, ClusterData, CodebaseInfoData, CopyInfoData,
    DomainInfoData, DomainTagData, MeaningHit, ProjectGraphData, ProjectGroupData, ProjectInfoData,
    RepoStatusData, SearchResultHit, SearchSpec, ServerFileData, ServerGrepHit, ServerGrepSpec,
    ServerReadSpec, TreeNodeData, UnusedItemData, UnusedPageData,
};
use crate::query::choices::{CHUNK_KIND, PREFER, SCOPE};
use crate::query::{FailureKind, ToolError, fetch_codebases as query_fetch_codebases, urlencode};

use super::{extract_sig_and_kind, live_error, symbol_from_hit};

/// Default semantic search hit cap per `find(phrase)` lookup.
const LIVE_SEARCH_TOP_K: u32 = 20;

/// Maximum `top_k` or grep `max` accepted by the server.
const SERVER_RESULT_MAX: u32 = 1_000;

/// Maximum page size accepted by `/graph/unused`.
const UNUSED_PAGE_MAX: u32 = 500;

/// Maximum page size accepted by `/files`.
const FILES_PAGE_MAX: u32 = 1_000;

pub(super) async fn fetch_by_meaning(
    client: &Client,
    codebase: &str,
    phrase: &str,
) -> Result<Vec<MeaningHit>, ToolError> {
    let body = api::SearchRequestBody {
        query: phrase,
        top_k: LIVE_SEARCH_TOP_K,
        codebase_id: Some(codebase),
        codebase_ids: None,
        scope: None,
        domains: None,
        filters: None,
        kinds: None,
        prefer: None,
        granularity: None,
    };
    let hits: Vec<api::SearchHit> = client
        .post_read("/v1/search", &body)
        .await
        .map_err(|error| live_error(&error))?;
    Ok(hits
        .into_iter()
        .filter_map(|hit| {
            let (line, end) = hit_line_span(&hit);
            let sym = symbol_from_hit(&hit);
            let path = hit.path?;
            Some(MeaningHit {
                path,
                line,
                end,
                sym,
            })
        })
        .collect())
}

pub(super) async fn fetch_search(
    client: &Client,
    codebase: &str,
    spec: &SearchSpec,
) -> Result<Vec<SearchResultHit>, ToolError> {
    let mut ignored = Vec::new();
    let scope = SCOPE
        .tolerant(spec.scope.as_deref(), &mut ignored)
        .map(str::to_owned);
    if scope.is_some() && !spec.codebase_ids.is_empty() {
        return Err(ToolError::new(
            "code",
            FailureKind::InvalidArgument,
            "search(query, opts) cannot combine `scope` and `codebases`",
        ));
    }
    let prefer = PREFER
        .tolerant(spec.prefer.as_deref(), &mut ignored)
        .map(str::to_owned);
    let kinds: Vec<String> = CHUNK_KIND
        .tolerant_list(&spec.kinds, &mut ignored)
        .into_iter()
        .map(str::to_owned)
        .collect();
    let filters = spec
        .filters_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Vec<serde_json::Value>>(raw).ok());
    let unscoped = scope.is_some() || !spec.codebase_ids.is_empty();
    let body = api::SearchRequestBody {
        query: &spec.query,
        top_k: spec.top_k.clamp(1, SERVER_RESULT_MAX),
        codebase_id: (!unscoped).then_some(codebase),
        codebase_ids: (!spec.codebase_ids.is_empty()).then(|| spec.codebase_ids.clone()),
        scope,
        domains: (!spec.domains.is_empty()).then(|| spec.domains.clone()),
        filters,
        kinds: (!kinds.is_empty()).then_some(kinds),
        prefer,
        granularity: None,
    };
    let hits: Vec<api::SearchHit> = client
        .post_read("/v1/search", &body)
        .await
        .map_err(|error| live_error(&error))?;
    Ok(hits
        .into_iter()
        .map(|hit| {
            let (line, end) = hit_line_span(&hit);
            let (_, kind) = extract_sig_and_kind(&hit.snippet, &hit.kind);
            let kind = if hit.domain_id != "code" && kind.is_empty() {
                hit.domain_id.clone()
            } else {
                kind
            };
            SearchResultHit {
                domain_id: hit.domain_id,
                id: hit.id,
                score: hit.score,
                codebase_id: hit.codebase_id,
                path: hit.path,
                line,
                end,
                symbol: hit.symbol,
                qualified_symbol: hit.qualified_symbol,
                kind,
                snippet: hit.snippet,
            }
        })
        .collect())
}

fn hit_line_span(hit: &api::SearchHit) -> (usize, Option<usize>) {
    if let Some(range) = hit.range {
        (range.start.line as usize, Some(range.last_line() as usize))
    } else if let Some(chunk) = hit.chunk {
        (chunk.line_start as usize, Some(chunk.line_end as usize))
    } else {
        (
            hit.snippet_line_start.unwrap_or(1) as usize,
            hit.snippet_line_end.map(|l| l as usize),
        )
    }
}

pub(super) async fn fetch_unused(
    client: &Client,
    codebase: &str,
    page: u32,
    page_size: u32,
) -> Result<UnusedPageData, ToolError> {
    let size = page_size.clamp(1, UNUSED_PAGE_MAX);
    let url = format!("/v1/codebases/{codebase}/graph/unused?page={page}&pageSize={size}");
    let raw = client
        .get_page::<api::UnusedDefinition>(&url)
        .await
        .map_err(|error| live_error(&error))?;
    let items = raw
        .items
        .into_iter()
        .filter_map(|item| {
            let symbol = symbol_from_hit(&item.definition)?;
            Some(UnusedItemData {
                symbol,
                reason: item.reason,
                caveat: item.completeness_caveat,
            })
        })
        .collect();
    Ok(UnusedPageData {
        page: raw.number,
        total: raw.total,
        items,
    })
}

pub(super) async fn fetch_clusters(
    client: &Client,
    codebase: &str,
    endpoint: &str,
) -> Result<Vec<ClusterData>, ToolError> {
    let url = format!("/v1/codebases/{codebase}/graph/{endpoint}");
    let Some(groups): Option<Vec<api::GraphCluster>> = client
        .get_opt(&url)
        .await
        .map_err(|error| live_error(&error))?
    else {
        return Ok(Vec::new());
    };
    Ok(groups
        .into_iter()
        .map(|group| ClusterData {
            index: group.index,
            hash: group.hash,
            symbols: group.chunks.iter().filter_map(symbol_from_hit).collect(),
        })
        .collect())
}

pub(super) async fn fetch_projects(
    client: &Client,
    codebase: &str,
) -> Result<ProjectGraphData, ToolError> {
    let url = format!("/v1/codebases/{codebase}/projects");
    let graph: api::ProjectGraph = client.get(&url).await.map_err(|error| live_error(&error))?;
    Ok(ProjectGraphData {
        projects: graph
            .projects
            .into_iter()
            .map(|p| ProjectInfoData {
                kind: p.kind,
                name: p.name,
                root: p.root,
                config_file: p.config_file,
                file_count: p.file_count,
            })
            .collect(),
        groups: graph
            .groups
            .into_iter()
            .map(|g| ProjectGroupData {
                kind: g.kind,
                name: g.name,
                root: g.root,
                children: g.children,
            })
            .collect(),
    })
}

pub(super) async fn fetch_domains(client: &Client) -> Result<Vec<DomainInfoData>, ToolError> {
    let domains: Vec<api::DomainDescriptor> = client
        .get("/v1/domains")
        .await
        .map_err(|error| live_error(&error))?;
    Ok(domains
        .into_iter()
        .map(|d| DomainInfoData {
            id: d.id,
            display_name: d.display_name,
            tags: d
                .tag_schema
                .into_iter()
                .map(|t| DomainTagData {
                    name: t.name,
                    data_type: t.data_type,
                    description: t.description,
                })
                .collect(),
        })
        .collect())
}

pub(super) async fn fetch_codebases(client: &Client) -> Result<Vec<CodebaseInfoData>, ToolError> {
    let raw = query_fetch_codebases(client)
        .await
        .map_err(|error| live_error(&error))?;
    Ok(raw
        .into_iter()
        .map(|cb| CodebaseInfoData {
            id: cb.id,
            slug: cb.slug,
            display_name: cb.display_name,
            source_kind: cb.source_kind,
            visibility: cb.visibility,
            revision: cb.revision,
            graph_generation: cb.graph_generation,
            graph_materialized_generation: cb.graph_materialized_generation,
            graph_fresh: cb.graph_fresh,
        })
        .collect())
}

pub(super) async fn fetch_status(
    client: &Client,
    codebase: &str,
) -> Result<RepoStatusData, ToolError> {
    let snapshot = client.available_snapshot();
    let summary_path = format!("/v1/codebases/{codebase}");
    let versions_path = format!("{summary_path}/versions");
    let (summary, versions) = tokio::join!(
        snapshot.get::<api::CodebaseSummary>(&summary_path),
        snapshot.get::<Vec<api::CodebaseVersionSummary>>(&versions_path),
    );
    let summary = summary.map_err(|error| live_error(&error))?;
    let versions = versions.map_err(|error| live_error(&error))?;
    let copy = client
        .checkout_source_id()
        .and_then(|source| versions.iter().find(|copy| copy.source_id == source))
        .or_else(|| versions.iter().find(|copy| copy.is_canonical));

    // Name the copy: without a name, the server counts the canonical copy, or
    // refuses, until the copy of the checkout has published its first index.
    let mut stats_path = format!("{summary_path}/stats");
    if let Some(copy) = copy {
        let _ = write!(stats_path, "?versionId={}", urlencode(&copy.id));
    }
    let stats: api::CatalogStats = snapshot
        .get(&stats_path)
        .await
        .map_err(|error| live_error(&error))?;

    // The summary describes the canonical copy only. Another copy is fresh when
    // it is published and no index job of it is open.
    let own = copy.filter(|copy| !copy.is_canonical);
    let graph_fresh = own.map_or(summary.graph_fresh, |copy| {
        copy.published != Some(false) && stats.active_job.is_none()
    });
    let revision = copy.map_or(summary.revision, |copy| copy.revision.clone());
    let canonical = own.is_none();
    let copy = copy.map(|copy| copy.id.clone());
    let copies = versions
        .into_iter()
        .map(|copy| CopyInfoData {
            id: copy.id,
            source_id: copy.source_id,
            is_canonical: copy.is_canonical,
            revision: copy.revision,
            files: copy.files,
        })
        .collect();
    Ok(RepoStatusData {
        codebase: codebase.to_owned(),
        server: client.server_url().to_owned(),
        copy,
        revision,
        graph_fresh,
        graph_generation: canonical.then_some(summary.graph_generation),
        graph_materialized_generation: canonical.then_some(summary.graph_materialized_generation),
        embedded_files: stats.embedded,
        skipped_files: stats.skipped,
        failed_files: stats.failed,
        pending_files: stats.pending,
        sync: None,
        copies,
    })
}

pub(super) async fn fetch_server_files(
    client: &Client,
    codebase: &str,
    filter: Option<&str>,
    page: u32,
    page_size: u32,
) -> Result<CatalogFilesPageData, ToolError> {
    let size = page_size.clamp(1, FILES_PAGE_MAX);
    let filter = filter.filter(|f| !f.is_empty());
    let mut cursor: Option<String> = None;
    let mut total: Option<u32> = None;
    for step in 0..=page {
        let mut url = format!("/v1/codebases/{codebase}/files?pageSize={size}");
        if let Some(needle) = filter {
            let _ = write!(url, "&path={}", urlencode(needle));
        }
        if let Some(after) = &cursor {
            let _ = write!(url, "&cursor={}", urlencode(after));
        }
        let res: api::CursorPage<api::CodebaseFile> = client
            .get_flat(&url)
            .await
            .map_err(|error| live_error(&error))?;
        if res.total.is_some() {
            total = res.total;
        }
        if step == page {
            let files: Vec<CatalogFileData> = res.rows.into_iter().map(catalog_file_data).collect();
            let reported = total.unwrap_or_else(|| u32::try_from(files.len()).unwrap_or(u32::MAX));
            return Ok(CatalogFilesPageData {
                page,
                total: reported,
                files,
            });
        }
        let Some(next) = res.next_cursor else {
            return Ok(CatalogFilesPageData {
                page,
                total: total.unwrap_or(0),
                files: Vec::new(),
            });
        };
        cursor = Some(next);
    }
    Ok(CatalogFilesPageData {
        page,
        total: 0,
        files: Vec::new(),
    })
}

fn catalog_file_data(file: api::CodebaseFile) -> CatalogFileData {
    let skip_note = file.skip_note();
    let status = file.status.indexing().to_owned();
    CatalogFileData {
        path: file.path,
        size: file.size,
        status,
        skip_note,
        content_hash: None,
    }
}

pub(super) async fn fetch_file_tree(
    client: &Client,
    codebase: &str,
) -> Result<Vec<TreeNodeData>, ToolError> {
    let url = format!("/v1/codebases/{codebase}/files/tree");
    let nodes: Vec<api::FileTreeNode> =
        client.get(&url).await.map_err(|error| live_error(&error))?;
    Ok(nodes.into_iter().map(tree_node_data).collect())
}

fn tree_node_data(node: api::FileTreeNode) -> TreeNodeData {
    let skip_note = node.skip_note();
    let status = node.status.as_ref().map(|s| s.indexing().to_owned());
    TreeNodeData {
        name: node.name,
        path: node.path,
        is_directory: node.is_directory,
        size: node.size,
        status,
        skip_note,
        children: node
            .children
            .unwrap_or_default()
            .into_iter()
            .map(tree_node_data)
            .collect(),
    }
}

pub(super) async fn fetch_server_read(
    client: &Client,
    codebase: &str,
    spec: &ServerReadSpec,
) -> Result<Option<ServerFileData>, ToolError> {
    let mut url = format!(
        "/v1/codebases/{codebase}/files/content?path={}",
        urlencode(&spec.path)
    );
    if let Some(rev) = spec.revision.as_deref().filter(|r| !r.is_empty()) {
        let _ = write!(url, "&revision={}", urlencode(rev));
    }
    if let Some(start) = spec.line_start {
        let _ = write!(url, "&lineStart={start}");
    }
    if let Some(end) = spec.line_end {
        let _ = write!(url, "&lineEnd={end}");
    }
    if let Some(start) = spec.byte_start {
        let _ = write!(url, "&byteStart={start}");
    }
    if let Some(end) = spec.byte_end {
        let _ = write!(url, "&byteEnd={end}");
    }
    let Some(content): Option<api::FileContent> = client
        .get_opt(&url)
        .await
        .map_err(|error| live_error(&error))?
    else {
        return Ok(None);
    };
    let skip_note = content.skip_note();
    Ok(Some(ServerFileData {
        path: content.path,
        content_hash: content.content_hash,
        content: content.content,
        encoding: content.encoding,
        is_binary: content.is_binary,
        size: content.size,
        byte_start: content.byte_start,
        byte_end: content.byte_end,
        line_start: content.line_start,
        line_end: content.line_end,
        truncated: content.truncated,
        skip_note,
    }))
}

pub(super) async fn fetch_server_grep(
    client: &Client,
    codebase: &str,
    spec: &ServerGrepSpec,
) -> Result<Vec<ServerGrepHit>, ToolError> {
    let max = spec.max.clamp(1, SERVER_RESULT_MAX);
    let mut url = format!(
        "/v1/codebases/{codebase}/grep?pattern={}&regex={}&ignoreCase={}&max={max}",
        urlencode(&spec.pattern),
        spec.regex,
        spec.ignore_case,
    );
    if let Some(path) = spec.path.as_deref().filter(|p| !p.is_empty()) {
        let _ = write!(url, "&path={}", urlencode(path));
    }
    let matches: Vec<api::GrepMatch> =
        client.get(&url).await.map_err(|error| live_error(&error))?;
    Ok(matches
        .into_iter()
        .map(|m| ServerGrepHit {
            path: m.path,
            line: m.line_number as usize,
            text: m.line.trim().to_owned(),
        })
        .collect())
}
