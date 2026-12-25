//! Catalog and structural-inspection query handlers.

use std::fmt::Write;

use super::listing::{Listing, PAGE_MAX, read_edges, read_pages};
use super::render::{
    hit_location, markdown_cell, markdown_code, render_fenced, render_files, render_projects,
    render_tree, truncation_note,
};
use super::{Client, ToolError, api, bound_codebase, urlencode};

mod sync_status;

pub use sync_status::sync_status;
#[cfg(test)]
use sync_status::{
    JobPhase, current_sync_line, first_index_line, job_phase, render_job, sync_summary,
};

/// Shown when the catalog has zero rows — distinct from "this page is empty"
/// (scrolled past the end). Legitimately empty only while indexing is in flight
/// or nothing has been synced.
const EMPTY_CATALOG: &str = "(no files in the catalog for this codebase — \
    indexing is probably still running (check `sync_status`) or nothing has been synced yet. \
    The catalog and the search index are filled by the same sync, so this should not stay \
    empty while `search_codebase` returns hits — if it does, that's an inconsistency to \
    investigate, not an expected state.)";

/// The file counts and the bytes of the catalog of `codebase`.
pub(super) async fn catalog_stats(
    client: &Client,
    codebase: &str,
) -> anyhow::Result<api::CatalogStats> {
    client.get(&format!("/v1/codebases/{codebase}/stats")).await
}

/// The catalogued paths of the bound codebase whose last component is
/// `file_name`, in path order: at most [`PAGE_MAX`].
pub(crate) async fn catalog_paths_named(
    client: &Client,
    file_name: &str,
) -> anyhow::Result<Vec<String>> {
    let codebase = client.codebase()?;
    let page: api::CursorPage<api::CodebaseFile> = client
        .get_flat(&format!(
            "/v1/codebases/{codebase}/files?pageSize={PAGE_MAX}&name={}",
            urlencode(file_name)
        ))
        .await?;
    Ok(page.rows.into_iter().map(|file| file.path).collect())
}

/// One page of the catalog in path order, after the path `after`. With
/// `filter`, only files whose codebase-relative path contains it
/// (case-insensitive). The server applies the filter to the whole catalog. The
/// footer names the `after` of the next page.
pub async fn list_files(
    client: &Client,
    filter: Option<&str>,
    after: Option<&str>,
    page_size: Option<u32>,
) -> Result<String, ToolError> {
    let cb = bound_codebase(client, "list_files")?;
    let filter = filter.filter(|text| !text.is_empty());
    let after = after.filter(|path| !path.is_empty());
    let page_size = page_size.unwrap_or(PAGE_MAX).clamp(1, PAGE_MAX);
    let mut url = format!("/v1/codebases/{cb}/files?pageSize={page_size}");
    for (key, value) in [("path", filter), ("cursor", after)] {
        if let Some(value) = value {
            write!(url, "&{key}={}", urlencode(value)).expect("writing to a String cannot fail");
        }
    }
    let page: api::CursorPage<api::CodebaseFile> = client
        .get_flat(&url)
        .await
        .map_err(|e| ToolError::from_client("list_files", &e))?;
    if page.total == Some(0) {
        return Ok(EMPTY_CATALOG.into());
    }

    let clause = |word: &str, value: Option<&str>| {
        value.map_or_default(|value| format!(" {word} {}", markdown_code(value)))
    };
    let matching = clause("match", filter);
    let position = clause("after", after);
    if page.rows.is_empty() {
        return Ok(format!("(no indexed files{position}{matching})"));
    }
    let mut out = render_files(&page.rows);
    write!(out, "\n({}", page.rows.len()).expect("writing to a String cannot fail");
    if let Some(total) = page.total {
        write!(out, " of {total}").expect("writing to a String cannot fail");
    }
    write!(out, " files{position}{matching}").expect("writing to a String cannot fail");
    if let Some(next) = &page.next_cursor {
        write!(
            out,
            "; more follow: pass after={} for the next {page_size}",
            markdown_code(next)
        )
        .expect("writing to a String cannot fail");
    }
    out.push_str(")\n");
    Ok(out)
}

pub(super) fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut unit = 0;
    let mut divisor = 1u64;
    while bytes / divisor >= 1024 && unit + 1 < UNITS.len() {
        divisor *= 1024;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        let mut whole = bytes / divisor;
        let mut tenth = ((bytes % divisor) * 10 + divisor / 2) / divisor;
        if tenth == 10 {
            whole += 1;
            tenth = 0;
        }
        format!("{whole}.{tenth} {}", UNITS[unit])
    }
}

/// The detected project graph for the codebase.
pub async fn list_projects(
    client: &Client,
    presentation: super::QueryPresentation,
) -> Result<super::QueryOutput, ToolError> {
    let cb = bound_codebase(client, "list_projects")?;
    match client
        .get::<api::ProjectGraph>(&format!("/v1/codebases/{cb}/projects"))
        .await
    {
        Ok(graph) => Ok(super::graph_output(
            client,
            render_projects(&graph),
            super::display::GraphInput::Projects(&graph),
            presentation,
        )),
        Err(e) => Err(ToolError::from_client("list_projects", &e)),
    }
}

/// File→file import edges across the codebase.
pub async fn imports(
    client: &Client,
    presentation: super::QueryPresentation,
) -> Result<super::QueryOutput, ToolError> {
    let cb = bound_codebase(client, "imports")?;
    let path = format!("/v1/codebases/{cb}/graph/imports");
    let Listing {
        rows: edges,
        complete,
    } = read_edges::<api::ImportEdge>(client, &path)
        .await
        .map_err(|e| ToolError::from_client("imports", &e))?;
    if edges.is_empty() {
        return Ok(super::graph_output(
            client,
            "(no import edges)".into(),
            super::display::GraphInput::Imports {
                edges: &edges,
                complete,
            },
            presentation,
        ));
    }
    let mut out = String::from("| From | To | Import |\n| --- | --- | --- |\n");
    for e in &edges {
        writeln!(
            out,
            "| {} | {} | {} |",
            markdown_cell(&e.from),
            markdown_cell(&e.to),
            markdown_cell(&e.import_path)
        )
        .expect("writing to a String cannot fail");
    }
    truncation_note(&mut out, edges.len(), complete);
    Ok(super::graph_output(
        client,
        out,
        super::display::GraphInput::Imports {
            edges: &edges,
            complete,
        },
        presentation,
    ))
}

/// Reference→definition symbol bindings across the codebase.
pub async fn symbol_edges(
    client: &Client,
    presentation: super::QueryPresentation,
) -> Result<super::QueryOutput, ToolError> {
    let cb = bound_codebase(client, "symbol_edges")?;
    let path = format!("/v1/codebases/{cb}/graph/symbol-edges");
    let Listing {
        rows: edges,
        complete,
    } = read_edges::<api::SymbolEdge>(client, &path)
        .await
        .map_err(|e| ToolError::from_client("symbol_edges", &e))?;
    if edges.is_empty() {
        return Ok(super::graph_output(
            client,
            "(no symbol bindings)".into(),
            super::display::GraphInput::SymbolEdges {
                edges: &edges,
                complete,
            },
            presentation,
        ));
    }
    let mut out = String::from("| From | Name | To | Moniker |\n| --- | --- | --- | --- |\n");
    for e in &edges {
        writeln!(
            out,
            "| {} | {} | {} | {} |",
            markdown_cell(&e.from_file),
            markdown_cell(&e.name),
            markdown_cell(&api::located(&e.to_file, Some(e.anchor()))),
            markdown_cell(&e.moniker)
        )
        .expect("writing to a String cannot fail");
    }
    truncation_note(&mut out, edges.len(), complete);
    Ok(super::graph_output(
        client,
        out,
        super::display::GraphInput::SymbolEdges {
            edges: &edges,
            complete,
        },
        presentation,
    ))
}

/// Cross-codebase links — this codebase's imports resolved into other
/// codebases the caller can see.
pub async fn external_links(
    client: &Client,
    presentation: super::QueryPresentation,
) -> Result<super::QueryOutput, ToolError> {
    let cb = bound_codebase(client, "external_links")?;
    let path = format!("/v1/codebases/{cb}/graph/external-links");
    let Listing {
        rows: links,
        complete,
    } = read_pages::<api::ExternalLink>(client, &path)
        .await
        .map_err(|e| ToolError::from_client("external_links", &e))?;
    if links.is_empty() {
        return Ok(super::graph_output(
            client,
            "(no cross-codebase links)".into(),
            super::display::GraphInput::ExternalLinks {
                links: &links,
                complete,
            },
            presentation,
        ));
    }
    let mut out = String::new();
    for l in &links {
        writeln!(
            out,
            "{} `{}`  ->  {} `{}`  ({} {}/{}, cb={} conf={})",
            l.from_file,
            l.import_path,
            api::located(
                &l.target_file,
                l.native_target
                    .as_ref()
                    .and_then(api::NativeLanding::anchor)
            ),
            l.target_name,
            l.ecosystem,
            l.target_package,
            l.descriptor,
            l.target_codebase_id,
            l.confidence,
        )
        .expect("writing to a String cannot fail");
    }
    truncation_note(&mut out, links.len(), complete);
    let mut rendered = String::new();
    render_fenced(&mut rendered, &out, None);
    Ok(super::graph_output(
        client,
        rendered,
        super::display::GraphInput::ExternalLinks {
            links: &links,
            complete,
        },
        presentation,
    ))
}

/// The symbol at `path:line[:column]` (1-based). With a column, the identifier
/// under the cursor resolved to its definition; without, the enclosing definition.
pub async fn symbol_at_position(
    client: &Client,
    path: &str,
    line: u32,
    column: Option<u32>,
    presentation: super::QueryPresentation,
) -> Result<super::QueryOutput, ToolError> {
    let cb = bound_codebase(client, "symbol_at_position")?;
    let mut url = format!(
        "/v1/codebases/{cb}/graph/symbol-at-position?path={}&line={line}",
        urlencode(path)
    );
    if let Some(col) = column {
        write!(url, "&column={col}").expect("writing to a String cannot fail");
    }
    let at = match column {
        Some(col) => format!("{path}:{line}:{col}"),
        None => format!("{path}:{line}"),
    };
    match client.get_maybe::<api::SearchHit>(&url).await {
        Ok(Some(hit)) => Ok(super::lookup_output(
            client,
            &at,
            std::slice::from_ref(&hit),
            "",
            presentation,
        )),
        Ok(None) => Ok(super::QueryOutput::new(
            format!("(no symbol at {at})"),
            None,
        )),
        Err(e) => Err(ToolError::from_client("symbol_at_position", &e)),
    }
}

/// Resolve many symbols in one call — definitions (or references) for each.
pub async fn batch_lookup(
    client: &Client,
    symbols: &[String],
    references: bool,
    presentation: super::QueryPresentation,
) -> Result<super::QueryOutput, ToolError> {
    let cb = bound_codebase(client, "batch_lookup")?;
    if symbols.is_empty() {
        return Ok(super::QueryOutput::new(
            "(no symbols requested)".into(),
            if presentation == super::QueryPresentation::Inspector {
                super::display::batch(client, &[])
            } else {
                None
            },
        ));
    }
    let url = format!("/v1/codebases/{cb}/graph/batch");
    let body = serde_json::json!({ "symbols": symbols, "references": references });
    let results = client
        .post_read::<_, Vec<api::SymbolHits>>(&url, &body)
        .await
        .map_err(|e| ToolError::from_client("batch_lookup", &e))?;
    let (kind, column) = if references {
        ("references", "Reference location")
    } else {
        ("definitions", "Definition location")
    };
    let (matches, unmatched) = results.iter().fold((0, 0), |(matches, unmatched), result| {
        (
            matches + result.hits.len(),
            unmatched + usize::from(result.hits.is_empty()),
        )
    });
    let mut out = format!(
        "**{} symbols · {matches} {kind} · {unmatched} unmatched**\n\n\
         | Symbol | {column} |\n| --- | --- |\n",
        results.len(),
    );
    for r in &results {
        let symbol = markdown_cell(&r.symbol);
        if r.hits.is_empty() {
            writeln!(out, "| {symbol} | No {kind} |").expect("writing to a String cannot fail");
            continue;
        }
        for h in &r.hits {
            writeln!(out, "| {symbol} | {} |", markdown_cell(&hit_location(h)))
                .expect("writing to a String cannot fail");
        }
    }
    let display = if presentation == super::QueryPresentation::Inspector {
        super::display::batch(client, &results)
    } else {
        None
    };
    Ok(super::QueryOutput::new(out, display))
}

/// The codebase's files as an indented directory tree.
pub async fn file_tree(client: &Client) -> Result<String, ToolError> {
    let cb = bound_codebase(client, "file_tree")?;
    let url = format!("/v1/codebases/{cb}/files/tree");
    match client.get::<Vec<api::FileTreeNode>>(&url).await {
        Ok(nodes) if nodes.is_empty() => Ok("(no files in the catalog for this codebase)".into()),
        Ok(nodes) => {
            let mut out = String::new();
            render_tree(&nodes, 0, &mut out);
            let mut rendered = String::new();
            render_fenced(&mut rendered, &out, None);
            Ok(rendered)
        }
        Err(e) => Err(ToolError::from_client("file_tree", &e)),
    }
}

/// List the engine's registered domains + their tag schema.
pub async fn list_domains(client: &Client) -> Result<String, ToolError> {
    match client
        .get::<Vec<api::DomainDescriptor>>("/v1/domains")
        .await
    {
        Ok(domains) if domains.is_empty() => Ok("(no domains registered)".into()),
        Ok(domains) => {
            let mut out = String::new();
            for d in &domains {
                writeln!(out, "{}  ({})", d.id, d.display_name)
                    .expect("writing to a String cannot fail");
                for t in &d.tag_schema {
                    writeln!(out, "    {} [{}]: {}", t.name, t.data_type, t.description)
                        .expect("writing to a String cannot fail");
                }
            }
            let mut rendered = String::new();
            render_fenced(&mut rendered, &out, None);
            Ok(rendered)
        }
        Err(e) => Err(ToolError::from_client("list_domains", &e)),
    }
}

#[cfg(test)]
mod tests;
