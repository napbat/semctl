//! `file_context`: one card for each file or symbol target, in one call.
//!
//! A file card holds the outline, the callers of its top declarations, the
//! files it imports, the files that import it, and its cross-codebase links. A
//! symbol card holds the definitions and the callers of the symbol. Each list
//! is bounded and states its total. A target that cannot be answered goes to
//! `dropped_targets` with its reason; the other targets still answer.
//!
//! The cards use only existing server endpoints: the outline, the batch
//! lookup, `who-calls`, and the import and external-link lists. One call reads
//! each list once for all its file targets, filtered by their paths on the
//! server, so it never reads the whole list of the codebase.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::Path;

use tokio::task::JoinSet;

use super::inspection::{GRAPH_LIST_CAP, fetch_all_pages};
use super::render::{hit_location, markdown_code};
use super::{Evidence, QueryOutput, ToolError, bound_codebase, urlencode};
use crate::client::{Client, api};

/// The most targets that one call answers.
const MAX_TARGETS: usize = 10;
/// The most outline rows that one file card shows.
const MAX_OUTLINE_ROWS: usize = 30;
/// The most declarations of one file whose callers a card looks up.
const MAX_TOP_SYMBOLS: usize = 5;
/// The most caller lookups of one call, over all targets.
const MAX_CALLER_LOOKUPS: usize = 16;
/// The most caller locations that a card shows for one symbol.
const MAX_CALLERS_SHOWN: usize = 3;
/// The most definitions that a symbol card shows.
const MAX_DEFINITIONS: usize = 3;
/// The most rows of one import or link list.
const MAX_EDGE_ROWS: usize = 15;

/// One part of a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Outline,
    Callers,
    Imports,
    ExternalLinks,
}

impl Part {
    fn named(name: &str) -> Option<Self> {
        match name {
            "outline" => Some(Self::Outline),
            "callers" => Some(Self::Callers),
            "imports" => Some(Self::Imports),
            "external_links" => Some(Self::ExternalLinks),
            _ => None,
        }
    }
}

/// The parts that one call asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Parts(BTreeSet<Part>);

impl Parts {
    fn has(&self, part: Part) -> bool {
        self.0.contains(&part)
    }
}

/// What one `file_context` call asks for.
#[derive(Debug)]
pub(crate) struct FileContextRequest<'a> {
    targets: &'a [String],
    parts: Parts,
}

impl<'a> FileContextRequest<'a> {
    /// `include` holds names from [`super::choices::FILE_CONTEXT_PART`]. An
    /// empty list means outline, callers, and imports.
    pub(crate) fn new(targets: &'a [String], include: &[&str]) -> Self {
        let parts = if include.is_empty() {
            Parts(BTreeSet::from([
                Part::Outline,
                Part::Callers,
                Part::Imports,
            ]))
        } else {
            Parts(
                include
                    .iter()
                    .filter_map(|name| Part::named(name))
                    .collect(),
            )
        };
        Self { targets, parts }
    }
}

/// How a target string is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetKind {
    /// It has a path separator.
    Path,
    /// A bare name with an extension: a root file, or else a symbol.
    RootFileOrSymbol,
    Symbol,
}

fn target_kind(target: &str) -> TargetKind {
    if target.contains(['/', '\\']) {
        return TargetKind::Path;
    }
    match target.rsplit_once('.') {
        Some((stem, extension))
            if !stem.is_empty()
                && (1..=8).contains(&extension.len())
                && extension.chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            TargetKind::RootFileOrSymbol
        }
        _ => TargetKind::Symbol,
    }
}

/// A target path as the server spells it: relative to the checkout, with `/`.
fn codebase_path(root: Option<&Path>, target: &str) -> String {
    let path = Path::new(target);
    if let Some(relative) = root
        .filter(|_| path.is_absolute())
        .and_then(|root| crate::codebase::relative_path(root, path))
    {
        return relative;
    }
    let relative = target.replace('\\', "/");
    relative.trim_start_matches("./").to_string()
}

/// One answered target.
enum Card {
    File {
        path: String,
        outline: api::FileOutline,
    },
    /// A file the server holds and derives nothing of (build output): it is
    /// readable, and it has no symbol and no chunk.
    Skipped { path: String, note: String },
    Symbol {
        name: String,
        definitions: Vec<api::SearchHit>,
    },
}

/// The callers of one declaration.
struct Callers {
    hits: Vec<api::SearchHit>,
}

/// Answer `request` for the codebase of `client`.
pub(crate) async fn file_context(
    client: &Client,
    request: &FileContextRequest<'_>,
) -> Result<QueryOutput, ToolError> {
    bound_codebase(client, "file_context")?;
    let (accepted, mut dropped) = accept_targets(request.targets);
    if accepted.is_empty() && dropped.is_empty() {
        return Err(ToolError::new(
            "file_context",
            super::FailureKind::InvalidArgument,
            "targets must name at least one file path or symbol",
        ));
    }
    let cards = answer_targets(client, &accepted, &mut dropped).await;

    let callers = if request.parts.has(Part::Callers) {
        lookup_callers(client, &cards).await
    } else {
        BTreeMap::new()
    };
    let file_paths: Vec<&str> = cards
        .values()
        .filter_map(|card| match card {
            Card::File { path, .. } => Some(path.as_str()),
            Card::Skipped { .. } | Card::Symbol { .. } => None,
        })
        .collect();
    let mut truncated = false;
    let imports = if request.parts.has(Part::Imports) && !file_paths.is_empty() {
        let list = edge_list::<api::ImportEdge>(client, "imports", &file_paths).await;
        truncated |= list.as_ref().is_ok_and(|list| list.capped);
        Some(list)
    } else {
        None
    };
    let links = if request.parts.has(Part::ExternalLinks) && !file_paths.is_empty() {
        let list = edge_list::<api::ExternalLink>(client, "external-links", &file_paths).await;
        truncated |= list.as_ref().is_ok_and(|list| list.capped);
        Some(list)
    } else {
        None
    };

    let lists = Lists {
        callers: &callers,
        imports: imports.as_ref(),
        links: links.as_ref(),
    };
    let mut out = String::new();
    for (index, card) in &cards {
        render_card(&mut out, &request.parts, &lists, *index, card);
        out.push('\n');
    }
    if !dropped.is_empty() {
        out.push_str("dropped_targets:\n");
        for (target, reason) in &dropped {
            writeln!(out, "- {}: {reason}", markdown_code(target))
                .expect("writing to a String cannot fail");
        }
    }
    let evidence = Evidence {
        stale_paths: None,
        truncated,
    };
    Ok(QueryOutput::new(out.trim_end().to_string(), None).with_evidence(evidence))
}

/// A target and the reason it got no card.
type Dropped = Vec<(String, String)>;

/// The trimmed, distinct targets up to [`MAX_TARGETS`], and the rest dropped.
fn accept_targets(targets: &[String]) -> (Vec<&str>, Dropped) {
    let mut dropped = Vec::new();
    let mut seen = BTreeSet::new();
    let mut accepted = Vec::new();
    for target in targets.iter().map(|target| target.trim()) {
        if target.is_empty() || !seen.insert(target) {
            continue;
        }
        if accepted.len() == MAX_TARGETS {
            dropped.push((
                target.to_string(),
                format!("over the limit of {MAX_TARGETS} targets in one call"),
            ));
        } else {
            accepted.push(target);
        }
    }
    (accepted, dropped)
}

/// One card for each target that answers, keyed by target order. A target
/// that does not answer goes to `dropped` with its reason.
async fn answer_targets(
    client: &Client,
    accepted: &[&str],
    dropped: &mut Dropped,
) -> BTreeMap<usize, Card> {
    let root = client.local_root();
    // Files first: an outline answers a path, and a bare `name.ext` that is
    // not a root file becomes a symbol target.
    let mut outlines = JoinSet::new();
    let mut symbols = Vec::new();
    for (index, target) in accepted.iter().enumerate() {
        match target_kind(target) {
            TargetKind::Symbol => symbols.push((index, (*target).to_string())),
            kind => {
                let client = client.clone();
                let path = codebase_path(root, target);
                outlines.spawn(async move {
                    let outline = fetch_outline(&client, &path).await;
                    // A skipped file has no outline; only then read its row.
                    let skip = match &outline {
                        Ok(found) if found.as_ref().is_none_or(|o| o.entries.is_empty()) => {
                            super::inspection::catalog_file(
                                &client,
                                &path,
                                super::inspection::SKIP_LOOKUP_PAGES,
                            )
                            .await
                            .ok()
                            .flatten()
                            .and_then(|file| file.skip_note())
                        }
                        _ => None,
                    };
                    (index, kind, path, outline, skip)
                });
            }
        }
    }
    let mut cards: BTreeMap<usize, Card> = BTreeMap::new();
    while let Some(joined) = outlines.join_next().await {
        let Ok((index, kind, path, outline, skip)) = joined else {
            continue;
        };
        if let Some(note) = skip {
            cards.insert(index, Card::Skipped { path, note });
            continue;
        }
        match (outline, kind) {
            (Ok(Some(outline)), _) => {
                cards.insert(index, Card::File { path, outline });
            }
            (Ok(None), TargetKind::RootFileOrSymbol) => {
                symbols.push((index, accepted[index].to_string()));
            }
            (Ok(None), _) => dropped.push((
                accepted[index].to_string(),
                "not an indexed file of this codebase; check the path with grep or a file listing"
                    .into(),
            )),
            (Err(reason), _) => dropped.push((accepted[index].to_string(), reason)),
        }
    }
    if symbols.is_empty() {
        return cards;
    }
    symbols.sort_by_key(|(index, _)| *index);
    let names: Vec<String> = symbols.iter().map(|(_, name)| name.clone()).collect();
    match lookup_definitions(client, &names).await {
        Ok(mut found) => {
            for (index, name) in symbols {
                let definitions = found.remove(&name).unwrap_or_default();
                if definitions.is_empty() {
                    dropped.push((
                        name,
                        "no definition in this codebase; try search_symbols or grep".into(),
                    ));
                } else {
                    cards.insert(index, Card::Symbol { name, definitions });
                }
            }
        }
        Err(reason) => {
            for (_, name) in symbols {
                dropped.push((name, reason.clone()));
            }
        }
    }
    cards
}

/// The lists that every card reads its rows from.
struct Lists<'a> {
    callers: &'a BTreeMap<(usize, String), Callers>,
    imports: Option<&'a Result<EdgeList<api::ImportEdge>, String>>,
    links: Option<&'a Result<EdgeList<api::ExternalLink>, String>>,
}

fn render_card(out: &mut String, parts: &Parts, lists: &Lists<'_>, index: usize, card: &Card) {
    match card {
        Card::File { path, outline } => {
            writeln!(out, "## {}", markdown_code(path)).expect("writing to a String cannot fail");
            if parts.has(Part::Outline) {
                render_outline_rows(out, outline);
            }
            if parts.has(Part::Callers) {
                render_callers(out, path, lists.callers, index);
            }
            if let Some(imports) = lists.imports {
                render_imports(out, path, imports.as_ref());
            }
            if let Some(links) = lists.links {
                render_links(out, path, links.as_ref());
            }
        }
        Card::Skipped { path, note } => {
            writeln!(
                out,
                "## {}\n{note}. The file is readable with read_source; it has no symbols and no chunks.",
                markdown_code(path)
            )
            .expect("writing to a String cannot fail");
        }
        Card::Symbol { name, definitions } => {
            writeln!(out, "## symbol {}", markdown_code(name))
                .expect("writing to a String cannot fail");
            write_capped(
                out,
                "definitions",
                definitions.iter().map(hit_location),
                definitions.len(),
                MAX_DEFINITIONS,
            );
            if parts.has(Part::Callers) {
                let path = definitions
                    .first()
                    .and_then(|hit| hit.path.as_deref())
                    .unwrap_or_default();
                render_callers(out, path, lists.callers, index);
            }
        }
    }
}

/// The outline of `path`, `None` when the file is not indexed, or the reason
/// the server gave.
async fn fetch_outline(client: &Client, path: &str) -> Result<Option<api::FileOutline>, String> {
    let codebase = client.codebase().map_err(|error| format!("{error:#}"))?;
    let url = format!(
        "/v1/codebases/{codebase}/graph/outline?path={}&includeBody=false",
        urlencode(path)
    );
    client
        .get_opt::<api::FileOutline>(&url)
        .await
        .map_err(|error| ToolError::from_client("file_context", &error).summary())
}

/// The definitions of each name, keyed by name.
async fn lookup_definitions(
    client: &Client,
    names: &[String],
) -> Result<BTreeMap<String, Vec<api::SearchHit>>, String> {
    let codebase = client.codebase().map_err(|error| format!("{error:#}"))?;
    let body = serde_json::json!({ "symbols": names, "references": false });
    let results = client
        .post_read::<_, Vec<api::SymbolHits>>(
            &format!("/v1/codebases/{codebase}/graph/batch"),
            &body,
        )
        .await
        .map_err(|error| ToolError::from_client("file_context", &error).summary())?;
    Ok(results
        .into_iter()
        .map(|result| (result.symbol, result.hits))
        .collect())
}

/// The name that identifies a declaration best: its qualified identity when
/// the index has one, so a common leaf name does not match other declarations.
fn lookup_name(symbol: Option<&str>, qualified: Option<&str>) -> Option<String> {
    qualified.or(symbol).map(str::to_string)
}

/// The callers of the top declarations of each card, keyed by card index and
/// declaration name. A failed lookup is absent: the card then says nothing
/// about that declaration's callers.
async fn lookup_callers(
    client: &Client,
    cards: &BTreeMap<usize, Card>,
) -> BTreeMap<(usize, String), Callers> {
    let mut wanted: Vec<(usize, String, String)> = Vec::new();
    for (index, card) in cards {
        match card {
            Card::File { outline, .. } => {
                let top_depth = outline.entries.iter().map(|entry| entry.depth).min();
                let declarations = outline
                    .entries
                    .iter()
                    .filter(|entry| Some(entry.depth) == top_depth)
                    .filter_map(|entry| {
                        let label = entry.symbol.clone()?;
                        let name = lookup_name(
                            entry.symbol.as_deref(),
                            entry.qualified_symbol.as_deref(),
                        )?;
                        Some((label, name))
                    })
                    .take(MAX_TOP_SYMBOLS);
                for (label, name) in declarations {
                    wanted.push((*index, label, name));
                }
            }
            Card::Skipped { .. } => {}
            Card::Symbol { name, definitions } => {
                let first = definitions.first();
                let lookup = first
                    .and_then(|hit| {
                        lookup_name(hit.symbol.as_deref(), hit.qualified_symbol.as_deref())
                    })
                    .unwrap_or_else(|| name.clone());
                wanted.push((*index, name.clone(), lookup));
            }
        }
    }
    let mut lookups = JoinSet::new();
    for (index, label, name) in wanted.into_iter().take(MAX_CALLER_LOOKUPS) {
        let client = client.clone();
        lookups.spawn(async move {
            let Ok(codebase) = client.codebase() else {
                return None;
            };
            let url = format!(
                "/v1/codebases/{codebase}/graph/who-calls?symbol={}",
                urlencode(&name)
            );
            let hits = client.get::<Vec<api::SearchHit>>(&url).await.ok()?;
            Some(((index, label), Callers { hits }))
        });
    }
    let mut callers = BTreeMap::new();
    while let Some(joined) = lookups.join_next().await {
        if let Ok(Some((key, found))) = joined {
            callers.insert(key, found);
        }
    }
    callers
}

/// The rows of a paginated graph endpoint that touch the file targets, read
/// once for every target. The server keeps the import edges from or to one of
/// `paths`, and the external links from one of them.
struct EdgeList<T> {
    rows: Vec<T>,
    /// The list reached [`GRAPH_LIST_CAP`] before its total.
    capped: bool,
}

async fn edge_list<T: serde::de::DeserializeOwned>(
    client: &Client,
    endpoint: &str,
    paths: &[&str],
) -> Result<EdgeList<T>, String> {
    let codebase = client.codebase().map_err(|error| format!("{error:#}"))?;
    let filter: Vec<String> = paths
        .iter()
        .map(|path| format!("path={}", urlencode(path)))
        .collect();
    let (rows, total) = fetch_all_pages::<T>(
        client,
        &format!(
            "/v1/codebases/{codebase}/graph/{endpoint}?{}",
            filter.join("&")
        ),
        GRAPH_LIST_CAP,
    )
    .await
    .map_err(|error| ToolError::from_client("file_context", &error).summary())?;
    let capped = rows.len() < total as usize;
    Ok(EdgeList { rows, capped })
}

/// Write `label (shown of total): a, b, c`, or nothing for an empty list.
fn write_capped(
    out: &mut String,
    label: &str,
    items: impl Iterator<Item = String>,
    total: usize,
    limit: usize,
) {
    if total == 0 {
        return;
    }
    let shown: Vec<String> = items.take(limit).collect();
    let count = if shown.len() < total {
        format!("{} of {total}", shown.len())
    } else {
        total.to_string()
    };
    writeln!(out, "{label} ({count}): {}", shown.join(", "))
        .expect("writing to a String cannot fail");
}

fn render_outline_rows(out: &mut String, outline: &api::FileOutline) {
    let total = outline.entries.len();
    if total == 0 {
        out.push_str("outline: indexed, no declarations\n");
        return;
    }
    let shown = total.min(MAX_OUTLINE_ROWS);
    if shown < total {
        writeln!(out, "outline ({shown} of {total} rows):")
            .expect("writing to a String cannot fail");
    } else {
        writeln!(out, "outline ({total} rows):").expect("writing to a String cannot fail");
    }
    for entry in outline.entries.iter().take(MAX_OUTLINE_ROWS) {
        let indent = "  ".repeat(entry.depth as usize);
        let kind = entry.symbol_kind.as_deref().unwrap_or(&entry.kind);
        let name = entry
            .symbol
            .as_deref()
            .map_or_else(String::new, |symbol| format!(" {}", markdown_code(symbol)));
        writeln!(out, "{indent}- {} {kind}{name}", entry.anchor())
            .expect("writing to a String cannot fail");
    }
}

fn render_callers(
    out: &mut String,
    own_path: &str,
    callers: &BTreeMap<(usize, String), Callers>,
    index: usize,
) {
    let mut wrote_heading = false;
    for ((card, label), found) in callers.range((index, String::new())..) {
        if *card != index {
            break;
        }
        if !wrote_heading {
            out.push_str("callers:\n");
            wrote_heading = true;
        }
        let total = found.hits.len();
        if total == 0 {
            writeln!(
                out,
                "- {}: no callers recorded (not proven absent; dynamic calls and other \
                 languages leave no edge)",
                markdown_code(label)
            )
            .expect("writing to a String cannot fail");
            continue;
        }
        let other_files: BTreeSet<&str> = found
            .hits
            .iter()
            .filter_map(|hit| hit.path.as_deref())
            .filter(|path| *path != own_path)
            .collect();
        let shown: Vec<String> = found
            .hits
            .iter()
            .take(MAX_CALLERS_SHOWN)
            .map(hit_location)
            .collect();
        let more = total - shown.len();
        writeln!(
            out,
            "- {}: {total} caller{} in {} other file{}: {}{}",
            markdown_code(label),
            if total == 1 { "" } else { "s" },
            other_files.len(),
            if other_files.len() == 1 { "" } else { "s" },
            shown.join(", "),
            if more > 0 {
                format!(" (+{more})")
            } else {
                String::new()
            }
        )
        .expect("writing to a String cannot fail");
    }
}

fn render_imports(
    out: &mut String,
    path: &str,
    imports: Result<&EdgeList<api::ImportEdge>, &String>,
) {
    let imports = match imports {
        Ok(imports) => imports,
        Err(reason) => {
            writeln!(out, "imports: unavailable ({reason})")
                .expect("writing to a String cannot fail");
            return;
        }
    };
    let outgoing: Vec<&api::ImportEdge> = imports.rows.iter().filter(|e| e.from == path).collect();
    let incoming: Vec<&api::ImportEdge> = imports.rows.iter().filter(|e| e.to == path).collect();
    write_capped(
        out,
        "imports",
        outgoing.iter().map(|edge| edge.to.clone()),
        outgoing.len(),
        MAX_EDGE_ROWS,
    );
    write_capped(
        out,
        "imported by",
        incoming.iter().map(|edge| edge.from.clone()),
        incoming.len(),
        MAX_EDGE_ROWS,
    );
    if outgoing.is_empty() && incoming.is_empty() {
        out.push_str("imports: none recorded\n");
    }
    if imports.capped {
        writeln!(
            out,
            "note: the import list stopped at {GRAPH_LIST_CAP} rows; more edges can exist"
        )
        .expect("writing to a String cannot fail");
    }
}

fn render_links(
    out: &mut String,
    path: &str,
    links: Result<&EdgeList<api::ExternalLink>, &String>,
) {
    let links = match links {
        Ok(links) => links,
        Err(reason) => {
            writeln!(out, "external links: unavailable ({reason})")
                .expect("writing to a String cannot fail");
            return;
        }
    };
    let own: Vec<&api::ExternalLink> = links.rows.iter().filter(|l| l.from_file == path).collect();
    write_capped(
        out,
        "external links",
        own.iter().map(|link| {
            format!(
                "{} -> [{}] {} {}",
                markdown_code(&link.import_path),
                link.target_codebase_id,
                link.target_file,
                markdown_code(&link.target_name)
            )
        }),
        own.len(),
        MAX_EDGE_ROWS,
    );
    if links.capped {
        writeln!(
            out,
            "note: the link list stopped at {GRAPH_LIST_CAP} rows; more links can exist"
        )
        .expect("writing to a String cannot fail");
    }
}

#[cfg(test)]
mod tests;
