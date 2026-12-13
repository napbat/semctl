//! P0 inspection and P1 workspace-edit query surfaces.

use std::fmt::Write as _;

use anyhow::{Context as _, Result};

use crate::client::{Client, api};
use crate::sync::{REFUSAL_RESUMES, SyncRefusal};

use super::render::{markdown_cell, markdown_code, render_fenced, source_language_hint};
use super::source::{fetch_source, verified_local_window};
use super::{FailureKind, ToolError, bound_codebase, render_hits, urlencode};

mod type_hierarchy;

pub use type_hierarchy::type_hierarchy;

const CODEBASE_PAGE_SIZE: u32 = 500;
const MAX_CODEBASE_PAGES: u32 = 100;

/// The codebases holding a copy of `source_id`. Empty when the server cannot
/// answer — a diagnostic must not fail the command it is describing.
async fn codebases_for_source(client: &Client, source_id: &str) -> Vec<String> {
    client
        .get_page::<api::CodebaseSummary>(&format!(
            "/v1/codebases?sourceId={}&page=0&pageSize={CODEBASE_PAGE_SIZE}",
            urlencode(source_id)
        ))
        .await
        .map_or_default(|page| page.items.into_iter().map(|row| row.id).collect())
}

/// Show server copy identities without inferring per-copy graph state.
async fn describe_copies(client: &Client, codebase_id: &str, source_id: Option<&str>) -> String {
    let copies = match client
        .get::<Vec<api::CodebaseVersionSummary>>(&format!("/v1/codebases/{codebase_id}/versions"))
        .await
    {
        Ok(copies) => copies,
        Err(error) => {
            return format!(
                "## Indexed copies\n\nCopies unavailable: {}\n",
                super::render::markdown_code(&format!("{error:#}"))
            );
        }
    };
    let mut out = String::from("## Indexed copies\n\n");
    if copies.is_empty() {
        out.push_str("(no indexed copies)\n");
        return out;
    }
    out.push_str(
        "| Copy | Source identity | Canonical | Checkout | Revision | Files |\n\
         | --- | --- | --- | --- | --- | ---: |\n",
    );
    for copy in copies {
        let checkout = source_id.map_or("unknown", |source| {
            if copy.source_id == source {
                "current"
            } else {
                "other"
            }
        });
        writeln!(
            out,
            "| {} | {} | {} | {checkout} | {} | {} |",
            markdown_cell(&copy.id),
            markdown_cell(&copy.source_id),
            copy.is_canonical,
            markdown_cell(copy.revision.as_deref().unwrap_or("-")),
            copy.files
        )
        .expect("writing to a String cannot fail");
    }
    out
}

pub async fn list_codebases(client: &Client) -> Result<String, ToolError> {
    match fetch_codebases(client).await {
        Ok(codebases) if codebases.is_empty() => Ok("no visible codebases".into()),
        Ok(codebases) => {
            let local_source = client
                .local_root()
                .and_then(|root| crate::codebase::checkout_source_id(root).ok());
            // Which of them hold a copy of THIS checkout. Asked of the
            // server: a project can hold several copies, and only it knows
            // whose is whose.
            let mine = match &local_source {
                Some(source) => codebases_for_source(client, source).await,
                None => Vec::new(),
            };
            let mut out = String::new();
            for codebase in &codebases {
                let this_checkout = mine.iter().any(|id| id == &codebase.id);
                writeln!(
                    out,
                    "{}  {}  {}\n  source={} access={} revision={} graph={}/{} fresh={} this_checkout={}",
                    codebase.id,
                    codebase.slug,
                    if codebase.display_name.is_empty() {
                        "-"
                    } else {
                        &codebase.display_name
                    },
                    enum_label(&codebase.source_kind, &["Local", "Vcs"]),
                    enum_label(
                        &codebase.visibility,
                        &["Personal", "Organization", "Global"]
                    ),
                    codebase.revision.as_deref().unwrap_or("-"),
                    codebase.graph_generation,
                    codebase.graph_materialized_generation,
                    codebase.graph_fresh,
                    this_checkout,
                )
                .expect("writing to a String cannot fail");
            }
            let mut rendered = String::new();
            render_fenced(&mut rendered, &out, None);
            Ok(rendered)
        }
        Err(error) => Err(ToolError::from_client("list_codebases", &error)),
    }
}

/// The binding of this session as a table. `refusal` is the refusal that
/// stopped the automatic sync of the checkout, when one did.
pub async fn current_context(
    client: &Client,
    watcher_active: bool,
    last_job_id: Option<&str>,
    refusal: Option<&SyncRefusal>,
) -> String {
    // Status probes report what is available now, without waiting for a restore.
    let client = client.available_snapshot();
    let tenant = client.tenant().await.unwrap_or_else(|| "(unset)".into());
    let root = client
        .local_root()
        .map_or_else(|| "(none)".into(), |path| path.display().to_string());
    let source = client
        .local_root()
        .and_then(|path| crate::codebase::checkout_source_id(path).ok());
    let codebase = match client.codebase() {
        Ok(value) => value.to_string(),
        Err(_) => "(unbound)".into(),
    };
    let mut out = format!(
        "| Field | Value |\n| --- | --- |\n\
         | server | {} |\n| tenant | {} |\n| codebase | {} |\n\
         | checkout root | {} |\n| source identity | {} |\n| watcher | {} |\n",
        markdown_cell(client.server_url()),
        markdown_cell(&tenant),
        markdown_cell(&codebase),
        markdown_cell(&root),
        markdown_cell(source.as_deref().unwrap_or("(none)")),
        if watcher_active { "active" } else { "inactive" }
    );

    if codebase != "(unbound)" {
        match client
            .get::<api::CodebaseSummary>(&format!("/v1/codebases/{codebase}"))
            .await
        {
            Ok(summary) => {
                write!(
                    out,
                    "| indexed revision | {} |\n| graph generation | {}/{} |\n\
                     | graph fresh | {} |\n",
                    markdown_cell(summary.revision.as_deref().unwrap_or("-")),
                    summary.graph_generation,
                    summary.graph_materialized_generation,
                    summary.graph_fresh
                )
                .expect("writing to a String cannot fail");
                writeln!(
                    out,
                    "| files | {} |",
                    markdown_cell(&file_counts(&client, &codebase).await)
                )
                .expect("writing to a String cannot fail");
            }
            Err(error) => writeln!(
                out,
                "| graph/index state unavailable | {} |",
                markdown_cell(&error.to_string())
            )
            .expect("writing to a String cannot fail"),
        }
    }
    if let Some(job) = last_job_id {
        writeln!(out, "| last session sync job | {} |", markdown_cell(job))
            .expect("writing to a String cannot fail");
    }
    if let Some(refusal) = refusal {
        writeln!(
            out,
            "| sync | {} |\n| next | {} |",
            markdown_cell(&format!("stopped, no automatic retry: {}", refusal.reason)),
            markdown_cell(&format!("{} {REFUSAL_RESUMES}", refusal.next)),
        )
        .expect("writing to a String cannot fail");
    }
    if codebase != "(unbound)" {
        out.push('\n');
        out.push_str(&describe_copies(&client, &codebase, source.as_deref()).await);
    }
    out
}

/// The file counts of the copy. A skipped file (build output) is complete:
/// never pending or failed. A server older than skipped files reports none.
async fn file_counts(client: &Client, codebase: &str) -> String {
    match client
        .get::<api::CodebaseStats>(&format!("/v1/codebases/{codebase}/stats"))
        .await
    {
        Ok(stats) => stats.counts().to_string(),
        Err(error) => format!("unavailable: {error}"),
    }
}

pub async fn read_source(
    client: &Client,
    path: &str,
    revision: Option<&str>,
    byte_range: Option<(u64, u64)>,
    line_range: Option<(u32, u32)>,
    presentation: super::QueryPresentation,
) -> Result<super::QueryOutput, ToolError> {
    let cb = bound_codebase(client, "read_source")?;
    let content = fetch_source(client, path, revision, byte_range, line_range).await?;

    let (content, local) = if let Some(root) = client.local_root() {
        let root = root.to_path_buf();
        let path = path.to_string();
        tokio::task::spawn_blocking(move || {
            let local = verified_local_window(&root, &path, &content);
            (content, local)
        })
        .await
        .map_err(|error| {
            ToolError::new("read_source", FailureKind::Unavailable, error.to_string())
        })?
    } else {
        (content, None)
    };
    let (source, body) = local
        .as_deref()
        .map_or(("content-plane", content.content.as_str()), |body| {
            ("verified-local", body)
        });
    let mut out = format!(
        "{} · bytes {}-{} of {} · source {}",
        markdown_code(&content.path),
        content.byte_start,
        content.byte_end,
        content.size,
        markdown_code(source),
    );
    if let (Some(start), Some(end)) = (content.line_start, content.line_end) {
        write!(out, " · lines {start}-{end}").expect("writing to a String cannot fail");
    }
    if content.truncated {
        out.push_str(" · **truncated**");
    }
    out.push('\n');
    // A failed lookup only drops the note; the content above is the answer.
    if let Ok(Some(note)) =
        super::inspection::catalog_file(client, &content.path, super::inspection::SKIP_LOOKUP_PAGES)
            .await
            .map(|file| file.and_then(|file| file.skip_note()))
    {
        writeln!(
            out,
            "{note}: the server holds this file and derives nothing of it, so it has no symbols and no chunks."
        )
        .expect("writing to a String cannot fail");
    }
    let language = (!content.is_binary)
        .then(|| source_language_hint(&content.path))
        .flatten();
    render_fenced(&mut out, body, language);
    writeln!(
        out,
        "Revision: {} · Encoding: {} · Codebase: {}",
        markdown_code(&content.content_hash),
        markdown_code(&content.encoding),
        markdown_code(cb),
    )
    .expect("writing to a String cannot fail");
    let display = if presentation == super::QueryPresentation::Inspector {
        super::display::source(client, &content, body, language, source)
    } else {
        None
    };
    Ok(super::QueryOutput::new(out, display)
        .with_follow_up(Some(super::FollowUp::File(content.path.clone()))))
}

pub struct SymbolSearchOptions<'a> {
    pub query: &'a str,
    pub mode: &'a str,
    pub kinds: &'a [String],
    pub path_prefix: Option<&'a str>,
    pub project: Option<&'a str>,
    pub language: Option<&'a str>,
    pub limit: u32,
}

pub async fn search_symbols(
    client: &Client,
    options: &SymbolSearchOptions<'_>,
    presentation: super::QueryPresentation,
) -> Result<super::QueryOutput, ToolError> {
    let cb = bound_codebase(client, "search_symbols")?;
    let mut url = format!(
        "/v1/codebases/{cb}/graph/symbols?query={}&mode={}&limit={}",
        urlencode(options.query),
        urlencode(options.mode),
        options.limit.clamp(1, 500)
    );
    for kind in options.kinds {
        write!(url, "&kinds={}", urlencode(kind)).expect("writing to a String cannot fail");
    }
    for (name, value) in [
        ("pathPrefix", options.path_prefix),
        ("project", options.project),
        ("language", options.language),
    ] {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            write!(url, "&{name}={}", urlencode(value)).expect("writing to a String cannot fail");
        }
    }
    match client.get::<Vec<api::SymbolSearchHit>>(&url).await {
        Ok(hits) if hits.is_empty() => Ok(super::QueryOutput::new(
            format!("no symbols match `{}`", options.query),
            None,
        )),
        Ok(hits) => {
            let mut out = String::new();
            for hit in &hits {
                writeln!(
                    out,
                    "{}  {}  {}  [{} project={} score={}]",
                    api::located(&hit.path, Some(hit.anchor())),
                    hit.qualified_name,
                    hit.kind,
                    hit.language,
                    hit.project.as_deref().unwrap_or("-"),
                    hit.score
                )
                .expect("writing to a String cannot fail");
            }
            Ok(super::QueryOutput::new(
                out,
                if presentation == super::QueryPresentation::Inspector {
                    super::display::symbol_search(client, options.query, &hits)
                } else {
                    None
                },
            ))
        }
        Err(error) => Err(ToolError::from_client("search_symbols", &error)),
    }
}

pub async fn call_graph(
    client: &Client,
    symbol: &str,
    depth: u32,
    direction: &str,
    presentation: super::QueryPresentation,
) -> Result<super::QueryOutput, ToolError> {
    let cb = bound_codebase(client, "call_graph")?;
    let url = format!(
        "/v1/codebases/{cb}/graph/call-graph?symbol={}&depth={}&direction={}",
        urlencode(symbol),
        depth.clamp(1, 10),
        urlencode(direction)
    );
    match client.get::<api::CallGraph>(&url).await {
        Ok(graph) if graph.nodes.is_empty() => Ok(super::QueryOutput::new(
            format!("no call graph for `{symbol}`"),
            None,
        )),
        Ok(graph) => {
            let mut out = format!("## Nodes ({})\n\n", graph.nodes.len());
            out.push_str(&render_hits(&graph.nodes, "", client.codebase_raw(), false));
            writeln!(out, "## Edges ({})\n", graph.edges.len())
                .expect("writing to a String cannot fail");
            if !graph.edges.is_empty() {
                out.push_str("| From | To |\n| --- | --- |\n");
            }
            for edge in &graph.edges {
                writeln!(
                    out,
                    "| {} | {} |",
                    markdown_cell(&edge.from),
                    markdown_cell(&edge.to)
                )
                .expect("writing to a String cannot fail");
            }
            Ok(super::graph_output(
                client,
                out,
                super::display::GraphInput::CallGraph {
                    symbol,
                    graph: &graph,
                },
                presentation,
            ))
        }
        Err(error) => Err(ToolError::from_client("call_graph", &error)),
    }
}

pub async fn cycles(
    client: &Client,
    presentation: super::QueryPresentation,
) -> Result<super::QueryOutput, ToolError> {
    graph_clusters(client, "cycles", "cycles", presentation).await
}

pub async fn duplicates(
    client: &Client,
    presentation: super::QueryPresentation,
) -> Result<super::QueryOutput, ToolError> {
    graph_clusters(client, "duplicates", "duplicate groups", presentation).await
}

pub async fn unused(
    client: &Client,
    page: u32,
    page_size: u32,
    presentation: super::QueryPresentation,
) -> Result<super::QueryOutput, ToolError> {
    let cb = bound_codebase(client, "unused")?;
    let url = format!(
        "/v1/codebases/{cb}/graph/unused?page={page}&pageSize={}",
        page_size.clamp(1, 500)
    );
    match client.get_page::<api::UnusedDefinition>(&url).await {
        Ok(result) if result.items.is_empty() => Ok(super::graph_output(
            client,
            "no unused definitions".into(),
            super::display::GraphInput::Unused { page: &result },
            presentation,
        )),
        Ok(result) => {
            let mut out = String::new();
            for item in &result.items {
                writeln!(
                    out,
                    "{}\n  reason: {}\n  caveat: {}",
                    super::hit_location(&item.definition),
                    item.reason,
                    item.completeness_caveat
                )
                .expect("writing to a String cannot fail");
                if let Some(identity) = item.definition.qualified_symbol.as_deref() {
                    writeln!(out, "  symbol: {identity}").expect("writing to a String cannot fail");
                }
            }
            writeln!(
                out,
                "page {}: {} of {}",
                result.number,
                result.items.len(),
                result.total
            )
            .expect("writing to a String cannot fail");
            let mut rendered = String::new();
            render_fenced(&mut rendered, &out, None);
            Ok(super::graph_output(
                client,
                rendered,
                super::display::GraphInput::Unused { page: &result },
                presentation,
            ))
        }
        Err(error) => Err(ToolError::from_client("unused", &error)),
    }
}

pub async fn plan_rename(
    client: &Client,
    request: &api::RenameSymbolRequest,
) -> Result<api::WorkspaceEditPlan> {
    client.post(&edit_url(client, "rename")?, request).await
}

pub async fn plan_safe_delete(
    client: &Client,
    request: &api::SafeDeleteSymbolRequest,
) -> Result<api::WorkspaceEditPlan> {
    client
        .post(&edit_url(client, "safe-delete")?, request)
        .await
}

pub async fn plan_replace_body(
    client: &Client,
    request: &api::ReplaceSymbolBodyRequest,
) -> Result<api::WorkspaceEditPlan> {
    client
        .post(&edit_url(client, "replace-body")?, request)
        .await
}

pub async fn plan_insert(
    client: &Client,
    request: &api::InsertSymbolRequest,
    before: bool,
) -> Result<api::WorkspaceEditPlan> {
    client
        .post(
            &edit_url(
                client,
                if before {
                    "insert-before"
                } else {
                    "insert-after"
                },
            )?,
            request,
        )
        .await
}

pub fn render_edit_plan(plan: &api::WorkspaceEditPlan) -> Result<String> {
    serde_json::to_string_pretty(plan).context("render plan")
}

async fn fetch_codebases(client: &Client) -> Result<Vec<api::CodebaseSummary>> {
    let mut all = Vec::new();
    for page in 0..MAX_CODEBASE_PAGES {
        let result = client
            .get_page::<api::CodebaseSummary>(&format!(
                "/v1/codebases?page={page}&pageSize={CODEBASE_PAGE_SIZE}"
            ))
            .await?;
        let consumed = result.number.saturating_add(1).saturating_mul(result.size);
        all.extend(result.items);
        if result.size == 0 || consumed >= result.total {
            break;
        }
    }
    Ok(all)
}

fn enum_label(value: &serde_json::Value, numeric: &[&str]) -> String {
    value
        .as_str()
        .map(str::to_string)
        .or_else(|| {
            value
                .as_u64()
                .and_then(|index| usize::try_from(index).ok())
                .and_then(|index| numeric.get(index).copied())
                .map(str::to_string)
        })
        .unwrap_or_else(|| value.to_string())
}

async fn graph_clusters(
    client: &Client,
    endpoint: &'static str,
    label: &str,
    presentation: super::QueryPresentation,
) -> Result<super::QueryOutput, ToolError> {
    let cb = bound_codebase(client, endpoint)?;
    let url = format!("/v1/codebases/{cb}/graph/{endpoint}");
    match client.get::<Vec<api::GraphCluster>>(&url).await {
        Ok(groups) if groups.is_empty() => Ok(super::graph_output(
            client,
            format!("no {label}"),
            super::display::GraphInput::Clusters {
                label,
                clusters: &groups,
            },
            presentation,
        )),
        Ok(groups) => {
            let mut out = String::new();
            for group in &groups {
                writeln!(
                    out,
                    "group {} ({} locations){}",
                    group.index,
                    group.size,
                    group
                        .hash
                        .as_deref()
                        .map_or_default(|hash| format!(" hash={hash}"))
                )
                .expect("writing to a String cannot fail");
                for hit in &group.chunks {
                    writeln!(
                        out,
                        "  {}  {}",
                        super::hit_location(hit),
                        hit.qualified_symbol
                            .as_deref()
                            .or(hit.symbol.as_deref())
                            .unwrap_or("-")
                    )
                    .expect("writing to a String cannot fail");
                }
            }
            let mut rendered = String::new();
            render_fenced(&mut rendered, &out, None);
            Ok(super::graph_output(
                client,
                rendered,
                super::display::GraphInput::Clusters {
                    label,
                    clusters: &groups,
                },
                presentation,
            ))
        }
        Err(error) => Err(ToolError::from_client(endpoint, &error)),
    }
}

fn edit_url(client: &Client, operation: &str) -> Result<String> {
    Ok(format!(
        "/v1/codebases/{}/edits/{operation}",
        client.codebase()?
    ))
}

#[cfg(test)]
mod tests;
