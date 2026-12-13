//! Catalog and structural-inspection query handlers.

use std::fmt::Write;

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

pub(super) const FILES_PAGE_MAX: u32 = 1000;

/// How many catalog pages a lookup of one file reads to find out whether it
/// is skipped. A larger catalog leaves a file past them without its note.
pub(crate) const SKIP_LOOKUP_PAGES: u32 = 4;

/// The persisted catalog: its file count, its bytes, and the index state of
/// its files.
#[derive(Debug)]
pub(super) struct CatalogTotals {
    pub(super) files: u32,
    pub(super) bytes: i64,
    pub(super) counts: api::CatalogCounts,
}

/// Safety bound on how many rows the graph-list tools (imports / symbol-edges /
/// external-links) will accumulate across pages before stopping — keeps a
/// pathological codebase from streaming an unbounded dump into the agent. The
/// tool notes when it truncates.
pub(super) const GRAPH_LIST_CAP: usize = 20_000;

/// Shown when the catalog has zero rows — distinct from "this page is empty"
/// (scrolled past the end). Legitimately empty only while indexing is in flight
/// or nothing has been synced.
const EMPTY_CATALOG: &str = "(no files in the catalog for this codebase — \
    indexing is probably still running (check `sync_status`) or nothing has been synced yet. \
    The catalog and the search index are filled by the same sync, so this should not stay \
    empty while `search_codebase` returns hits — if it does, that's an inconsistency to \
    investigate, not an expected state.)";

/// Fetch one catalog page. `page` is ZERO-based server-side
/// (`Skip = page * pageSize`), so the first page is 0 — `page=1` would skip the
/// first `pageSize` rows.
pub(super) async fn fetch_files_page(
    client: &Client,
    cb: &str,
    page: u32,
    page_size: u32,
) -> anyhow::Result<api::Page<api::CodebaseFile>> {
    let path = format!("/v1/codebases/{cb}/files?page={page}&pageSize={page_size}");
    client.get_page::<api::CodebaseFile>(&path).await
}

/// The catalog row of `path` in the bound codebase, or `None` when the first
/// `max_pages` catalog pages do not hold it.
pub(crate) async fn catalog_file(
    client: &Client,
    path: &str,
    max_pages: u32,
) -> anyhow::Result<Option<api::CodebaseFile>> {
    let codebase = client.codebase()?;
    for page in 0..max_pages {
        let rows = fetch_files_page(client, codebase, page, FILES_PAGE_MAX).await?;
        let last = rows.items.is_empty()
            || (page as usize + 1) * FILES_PAGE_MAX as usize >= rows.total as usize;
        if let Some(file) = rows.items.into_iter().find(|file| file.path == path) {
            return Ok(Some(file));
        }
        if last {
            break;
        }
    }
    Ok(None)
}

/// The catalogued paths of the bound codebase whose last component is
/// `file_name`, in path order. Reads at most `max_pages` catalog pages, so a
/// very large catalog gives a partial answer instead of a long wait.
pub(crate) async fn catalog_paths_named(
    client: &Client,
    file_name: &str,
    max_pages: u32,
) -> anyhow::Result<Vec<String>> {
    let codebase = client.codebase()?;
    let mut paths = Vec::new();
    for page in 0..max_pages {
        let rows = fetch_files_page(client, codebase, page, FILES_PAGE_MAX).await?;
        let read = (page as usize + 1) * FILES_PAGE_MAX as usize;
        let last = rows.items.is_empty() || read >= rows.total as usize;
        paths.extend(
            rows.items
                .into_iter()
                .filter(|file| file.path.rsplit('/').next() == Some(file_name))
                .map(|file| file.path),
        );
        if last {
            break;
        }
    }
    paths.sort_unstable();
    Ok(paths)
}

/// Walk every page of a flat paginated list endpoint into one `Vec`. The graph
/// list tools (imports / symbol-edges / external-links) want the whole result,
/// but the endpoints now page, so fetch `pageSize`-row windows until the total
/// is covered (or `cap` rows, a safety bound on pathological codebases). Returns
/// the rows plus the reported `total` so the caller can note truncation.
pub(super) async fn fetch_all_pages<T: serde::de::DeserializeOwned>(
    client: &Client,
    base_path: &str,
    cap: usize,
) -> anyhow::Result<(Vec<T>, u32)> {
    let sep = if base_path.contains('?') { '&' } else { '?' };
    let mut out: Vec<T> = Vec::new();
    let mut total = 0u32;
    for page in 0.. {
        let path = format!("{base_path}{sep}page={page}&pageSize={FILES_PAGE_MAX}");
        let p = client.get_page::<T>(&path).await?;
        total = p.total;
        let got = p.items.len();
        out.extend(p.items);
        if got == 0 || out.len() >= total as usize || out.len() >= cap {
            break;
        }
    }
    Ok((out, total))
}

/// Catalog listing. With `filter`, narrows to files whose codebase-relative
/// path contains it (case-insensitive), searched across the WHOLE catalog (not
/// just one page). Without a filter, returns one 0-based `page` of `page_size`
/// rows and tells the caller how to fetch the next — so a large catalog can be
/// scrolled rather than truncated.
pub async fn list_files(
    client: &Client,
    filter: Option<&str>,
    page: Option<u32>,
    page_size: Option<u32>,
) -> Result<String, ToolError> {
    let cb = bound_codebase(client, "list_files")?;

    // Filtered: the filter is the narrowing tool, so it spans the whole catalog
    // — walk every server page (max chunk) and keep the matches. `page` /
    // `page_size` don't apply here; the filter is what scopes the result.
    if let Some(raw) = filter {
        let needle = raw.to_lowercase();
        let mut matches: Vec<api::CodebaseFile> = Vec::new();
        // Set from the first fetch; the loop always runs once before any read.
        let mut total;
        let mut pg = 0u32;
        loop {
            let p = fetch_files_page(client, cb, pg, FILES_PAGE_MAX)
                .await
                .map_err(|e| ToolError::from_client("list_files", &e))?;
            total = p.total as usize;
            let got = p.items.len();
            matches.extend(
                p.items
                    .into_iter()
                    .filter(|f| f.path.to_lowercase().contains(&needle)),
            );
            // Stop once we've walked past the last row (or the server ran dry).
            if got == 0 || (pg as usize + 1) * FILES_PAGE_MAX as usize >= total {
                break;
            }
            pg += 1;
        }
        if total == 0 {
            return Ok(EMPTY_CATALOG.into());
        }
        if matches.is_empty() {
            return Ok(format!(
                "(no indexed files match {} — searched all {total} catalogued files)",
                markdown_code(raw)
            ));
        }
        matches.sort_by(|a, b| a.path.cmp(&b.path));
        let mut out = render_files(&matches);
        writeln!(
            out,
            "\n({} of {total} files match {})",
            matches.len(),
            markdown_code(raw)
        )
        .expect("writing to a String cannot fail");
        return Ok(out);
    }

    // Unfiltered: one 0-based page, with a footer that says where we are and how
    // to scroll. Default page_size is the server max, so a normal repo comes
    // back in a single call; lower it to page through a very large catalog.
    let page_size = page_size.unwrap_or(FILES_PAGE_MAX).clamp(1, FILES_PAGE_MAX);
    let pg = page.unwrap_or(0);
    let p = fetch_files_page(client, cb, pg, page_size)
        .await
        .map_err(|e| ToolError::from_client("list_files", &e))?;
    let total = p.total as usize;
    if total == 0 {
        return Ok(EMPTY_CATALOG.into());
    }
    let mut files = p.items;
    if files.is_empty() {
        // total > 0 but this page is empty → scrolled past the end.
        let last = (total - 1) / page_size as usize;
        return Ok(format!(
            "(page {pg} is past the end — {total} files span pages 0–{last} at pageSize {page_size})"
        ));
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let start = pg as usize * page_size as usize; // 0-based index of the first row
    let end = start + files.len(); // exclusive
    let mut out = render_files(&files);
    write!(out, "\n(rows {}–{end} of {total}", start + 1).expect("writing to a String cannot fail");
    if end < total {
        write!(out, "; pass page={} for the next {page_size}", pg + 1)
            .expect("writing to a String cannot fail");
    }
    out.push_str(")\n");
    Ok(out)
}

pub(super) fn human_bytes(bytes: i64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let bytes = u64::try_from(bytes).unwrap_or(0);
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
    let (edges, total) = fetch_all_pages::<api::ImportEdge>(client, &path, GRAPH_LIST_CAP)
        .await
        .map_err(|e| ToolError::from_client("imports", &e))?;
    if edges.is_empty() {
        return Ok(super::graph_output(
            client,
            "(no import edges)".into(),
            super::display::GraphInput::Imports {
                edges: &edges,
                total,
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
    truncation_note(&mut out, edges.len(), total);
    Ok(super::graph_output(
        client,
        out,
        super::display::GraphInput::Imports {
            edges: &edges,
            total,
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
    let (edges, total) = fetch_all_pages::<api::SymbolEdge>(client, &path, GRAPH_LIST_CAP)
        .await
        .map_err(|e| ToolError::from_client("symbol_edges", &e))?;
    if edges.is_empty() {
        return Ok(super::graph_output(
            client,
            "(no symbol bindings)".into(),
            super::display::GraphInput::SymbolEdges {
                edges: &edges,
                total,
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
    truncation_note(&mut out, edges.len(), total);
    Ok(super::graph_output(
        client,
        out,
        super::display::GraphInput::SymbolEdges {
            edges: &edges,
            total,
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
    let (links, total) = fetch_all_pages::<api::ExternalLink>(client, &path, GRAPH_LIST_CAP)
        .await
        .map_err(|e| ToolError::from_client("external_links", &e))?;
    if links.is_empty() {
        return Ok(super::graph_output(
            client,
            "(no cross-codebase links)".into(),
            super::display::GraphInput::ExternalLinks {
                links: &links,
                total,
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
    truncation_note(&mut out, links.len(), total);
    let mut rendered = String::new();
    render_fenced(&mut rendered, &out, None);
    Ok(super::graph_output(
        client,
        rendered,
        super::display::GraphInput::ExternalLinks {
            links: &links,
            total,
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

/// The codebase's files as an indented directory tree. The tree carries no
/// status, so the catalog walk beside it marks each skipped file.
pub async fn file_tree(client: &Client) -> Result<String, ToolError> {
    let cb = bound_codebase(client, "file_tree")?;
    let url = format!("/v1/codebases/{cb}/files/tree");
    let (nodes, skipped) = tokio::join!(
        client.get::<Vec<api::FileTreeNode>>(&url),
        skipped_notes(client, cb)
    );
    let nodes = nodes.map_err(|e| ToolError::from_client("file_tree", &e))?;
    if nodes.is_empty() {
        return Ok("(no files in the catalog for this codebase)".into());
    }
    let skipped = skipped.map_err(|e| ToolError::from_client("file_tree", &e))?;
    let mut out = String::new();
    render_tree(&nodes, &skipped, 0, &mut out);
    let mut rendered = String::new();
    render_fenced(&mut rendered, &out, None);
    Ok(rendered)
}

/// The note of each skipped file of the catalog, keyed by path.
async fn skipped_notes(
    client: &Client,
    cb: &str,
) -> anyhow::Result<std::collections::HashMap<String, String>> {
    let mut notes = std::collections::HashMap::new();
    let mut page = 0u32;
    loop {
        let rows = fetch_files_page(client, cb, page, FILES_PAGE_MAX).await?;
        let last = rows.items.is_empty()
            || (page as usize + 1) * FILES_PAGE_MAX as usize >= rows.total as usize;
        for file in rows.items {
            if let Some(note) = file.skip_note() {
                notes.insert(file.path, note);
            }
        }
        if last {
            return Ok(notes);
        }
        page += 1;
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
