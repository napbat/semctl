//! Graph-endpoint fetchers for [`super::LiveRestBackend`].

use std::fmt::Write as _;

use crate::client::{ApiFailure, Client, api};
use crate::code::kinds::{TYPE_MEMBER_KINDS, expand_wire_kinds, is_local_var_kind, normalize_kind};
use crate::code::model::{
    CallGraphData, CallGraphEdgeData, CallerHit, CallersAnswer, ExternalLinkData,
    FileImportsAnswer, ImportEdgeData, IncomingRefs, NameLookup, Reference, Symbol, SymbolEdgeData,
    SymbolSearchSpec, TypeEdgeData, TypeHierarchyData, TypeNodeData,
};
use crate::query::listing::{read_edges, read_pages};
use crate::query::{ToolError, urlencode};

use super::super::{SIMILAR_FETCH_LIMIT, rank_similar_symbols};
use super::{live_error, symbol_from_hit, symbol_from_outline, symbol_from_search_hit};

/// Maximum symbols sent in one `POST /graph/batch` request. The server caps
/// one batch at 256 symbols (`BatchLookupQueryValidator.MaxSymbols`).
const GRAPH_BATCH_MAX_SYMBOLS: usize = 200;

/// Maximum symbol search hits fetched when resolving out-of-line type members.
const TYPE_MEMBERS_LIMIT: u32 = 200;

/// Maximum symbol search hits allowed by `/graph/symbols`.
const SYMBOL_SEARCH_MAX: u32 = 500;

/// Maximum type hierarchy depth accepted by `/graph/type-hierarchy`.
const TYPE_HIERARCHY_MAX_DEPTH: u32 = 16;

/// Maximum call graph depth accepted by `/graph/call-graph`.
const CALL_GRAPH_MAX_DEPTH: u32 = 10;

pub(super) async fn fetch_by_name(
    client: &Client,
    codebase: &str,
    name: &str,
) -> Result<NameLookup, ToolError> {
    let path = format!(
        "/v1/codebases/{codebase}/graph/definitions?symbol={}",
        urlencode(name)
    );
    let hits: Vec<api::SearchHit> = client
        .get(&path)
        .await
        .map_err(|error| live_error(&error))?;
    let syms: Vec<Symbol> = hits.iter().filter_map(symbol_from_hit).collect();
    let similar = if syms.is_empty() {
        fetch_similar_names(client, codebase, name)
            .await
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    Ok(NameLookup { syms, similar })
}

async fn post_graph_batch(
    client: &Client,
    codebase: &str,
    symbols: &[String],
    references: bool,
) -> Result<std::collections::HashMap<String, Vec<api::SearchHit>>, ToolError> {
    let url = format!("/v1/codebases/{codebase}/graph/batch");
    let mut by_symbol = std::collections::HashMap::with_capacity(symbols.len());
    for chunk in symbols.chunks(GRAPH_BATCH_MAX_SYMBOLS) {
        let body = serde_json::json!({ "symbols": chunk, "references": references });
        let results: Vec<api::SymbolHits> = client
            .post_read(&url, &body)
            .await
            .map_err(|error| live_error(&error))?;
        for entry in results {
            by_symbol.insert(entry.symbol, entry.hits);
        }
    }
    Ok(by_symbol)
}

/// Resolve multiple exact symbol names through chunked `POST /graph/batch`
/// requests, falling back to fuzzy suggestions only for names that missed.
pub(super) async fn fetch_by_names_batch(
    client: &Client,
    codebase: &str,
    names: &[String],
) -> Result<Vec<(String, NameLookup)>, ToolError> {
    let mut by_symbol = post_graph_batch(client, codebase, names, false).await?;

    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let syms: Vec<Symbol> = by_symbol
            .remove(name)
            .unwrap_or_default()
            .iter()
            .filter_map(symbol_from_hit)
            .collect();
        let similar = if syms.is_empty() {
            fetch_similar_names(client, codebase, name)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        out.push((name.clone(), NameLookup { syms, similar }));
    }
    Ok(out)
}

/// Resolve one symbol identifier directly without running near-name fallback
/// queries on misses (enclosing-symbol lookups do not display suggestions).
pub(super) async fn fetch_symbol_direct(
    client: &Client,
    codebase: &str,
    id: &str,
) -> Result<Option<Symbol>, ToolError> {
    let path = format!(
        "/v1/codebases/{codebase}/graph/definitions?symbol={}",
        urlencode(id)
    );
    let hits: Vec<api::SearchHit> = client
        .get(&path)
        .await
        .map_err(|error| live_error(&error))?;
    Ok(hits
        .iter()
        .filter_map(symbol_from_hit)
        .find(|sym| sym.id == id || sym.qual == id))
}

/// Resolve multiple symbol identifiers through chunked `POST /graph/batch`
/// requests (`references: false`), avoiding per-symbol HTTP fan-out and
/// near-name suggestion queries.
pub(super) async fn fetch_symbols_batch(
    client: &Client,
    codebase: &str,
    ids: &[String],
) -> Result<Vec<(String, Option<Symbol>)>, ToolError> {
    let mut by_symbol = post_graph_batch(client, codebase, ids, false).await?;
    Ok(ids
        .iter()
        .map(|id| {
            let sym = by_symbol.remove(id).and_then(|hits| {
                hits.iter()
                    .filter_map(symbol_from_hit)
                    .find(|s| s.id == *id || s.qual == *id)
            });
            (id.clone(), sym)
        })
        .collect())
}

/// Minimum byte length for a leading identifier-word prefix fallback query.
const MIN_PREFIX_FALLBACK_LEN: usize = 6;

async fn fetch_similar_names(
    client: &Client,
    codebase: &str,
    name: &str,
) -> Result<Vec<Symbol>, ToolError> {
    let path = format!(
        "/v1/codebases/{codebase}/graph/symbols?query={}&mode=Fuzzy&limit={SIMILAR_FETCH_LIMIT}",
        urlencode(name)
    );
    let hits: Vec<api::SymbolSearchHit> = client
        .get(&path)
        .await
        .map_err(|error| live_error(&error))?;
    if !hits.is_empty() {
        let syms = hits.iter().map(symbol_from_search_hit).collect();
        return Ok(rank_similar_symbols(syms, name));
    }
    // When a guessed compound identifier has an extra word (e.g.
    // `FooBarExtraHandler`), try one substring lookup on its leading words.
    let Some(prefix) = leading_identifier_prefix(name) else {
        return Ok(Vec::new());
    };
    let fallback_path = format!(
        "/v1/codebases/{codebase}/graph/symbols?query={}&mode=Substring&limit={SIMILAR_FETCH_LIMIT}",
        urlencode(&prefix)
    );
    let fallback_hits: Vec<api::SymbolSearchHit> = client
        .get(&fallback_path)
        .await
        .map_err(|error| live_error(&error))?;
    let syms = fallback_hits.iter().map(symbol_from_search_hit).collect();
    Ok(rank_similar_symbols(syms, name))
}

/// Extract a leading multi-word prefix from a compound `PascalCase` or
/// `snake_case` identifier (`>= 3` words) for near-name fallback lookup.
fn leading_identifier_prefix(name: &str) -> Option<String> {
    if name.contains('_') {
        let parts: Vec<&str> = name.split('_').filter(|part| !part.is_empty()).collect();
        if parts.len() >= 3 {
            let prefix = parts[..2].join("_");
            if prefix.len() >= MIN_PREFIX_FALLBACK_LEN {
                return Some(prefix);
            }
        }
        return None;
    }
    let mut starts = Vec::new();
    let chars: Vec<(usize, char)> = name.char_indices().collect();
    for (idx, &(byte_idx, ch)) in chars.iter().enumerate() {
        if idx == 0 {
            starts.push(byte_idx);
            continue;
        }
        let prev = chars[idx - 1].1;
        let next_is_lower = chars.get(idx + 1).is_some_and(|&(_, c)| c.is_lowercase());
        if ch.is_uppercase() && (prev.is_lowercase() || (prev.is_uppercase() && next_is_lower)) {
            starts.push(byte_idx);
        }
    }
    if starts.len() >= 3 {
        let prefix = &name[..starts[2]];
        if prefix.len() >= MIN_PREFIX_FALLBACK_LEN {
            return Some(prefix.to_owned());
        }
    }
    None
}

pub(super) async fn fetch_symbol_search(
    client: &Client,
    codebase: &str,
    spec: &SymbolSearchSpec,
) -> Result<Vec<Symbol>, ToolError> {
    let limit = spec.limit.clamp(1, SYMBOL_SEARCH_MAX);
    let mut path = format!(
        "/v1/codebases/{codebase}/graph/symbols?query={}&mode={}&limit={limit}",
        urlencode(&spec.query),
        urlencode(&spec.mode),
    );
    for kind in &spec.kinds {
        for wire in expand_wire_kinds(kind) {
            let _ = write!(path, "&kinds={}", urlencode(&wire));
        }
    }
    for (param, value) in [
        ("pathPrefix", spec.path_prefix.as_deref()),
        ("project", spec.project.as_deref()),
        ("language", spec.language.as_deref()),
    ] {
        if let Some(value) = value.filter(|v| !v.is_empty()) {
            let _ = write!(path, "&{param}={}", urlencode(value));
        }
    }
    let hits: Vec<api::SymbolSearchHit> = client
        .get(&path)
        .await
        .map_err(|error| live_error(&error))?;
    Ok(hits.iter().map(symbol_from_search_hit).collect())
}

/// Fetch a file outline and reconstruct `parent_id` / `children_ids` nesting
/// from the server's `depth` hierarchy so `.members()` and `.parent()` work on
/// declarations inside the file.
pub(super) async fn fetch_by_file(
    client: &Client,
    codebase: &str,
    rel_path: &str,
) -> Result<Vec<Symbol>, ToolError> {
    let path = format!(
        "/v1/codebases/{codebase}/graph/outline?path={}&includeBody=false",
        urlencode(rel_path)
    );
    let Some(outline): Option<api::FileOutline> = client
        .get_opt(&path)
        .await
        .map_err(|error| live_error(&error))?
    else {
        return Ok(Vec::new());
    };
    Ok(build_nested_outline(rel_path, &outline.entries))
}

pub(super) fn build_nested_outline(
    rel_path: &str,
    entries: &[api::FileOutlineEntry],
) -> Vec<Symbol> {
    let mut syms: Vec<Symbol> = Vec::with_capacity(entries.len());
    // Stack of `(depth, line_end, index_in_syms)` for reconstructing containment.
    let mut stack: Vec<(u32, usize, usize)> = Vec::new();
    for entry in entries {
        let Some(mut sym) = symbol_from_outline(rel_path, entry) else {
            continue;
        };
        while let Some(&(prev_depth, prev_end, _)) = stack.last() {
            let nested_by_depth = entry.depth > prev_depth;
            let nested_by_span = entry.depth == prev_depth && sym.end <= prev_end;
            if nested_by_depth || nested_by_span {
                break;
            }
            stack.pop();
        }
        if let Some(&(_, _, parent_idx)) = stack.last() {
            let parent_id = syms[parent_idx].id.clone();
            if parent_id != sym.id {
                sym.parent_id = Some(parent_id);
                syms[parent_idx].children_ids.push(sym.id.clone());
            }
        }
        let cur_idx = syms.len();
        let cur_end = sym.end;
        syms.push(sym);
        stack.push((entry.depth, cur_end, cur_idx));
    }
    syms
}

fn reference_from_hit(sym_id: &str, hit: &api::SearchHit) -> Option<Reference> {
    let path = hit.path.clone()?;
    let line = hit
        .range
        .map(|r| r.start.line as usize)
        .or_else(|| hit.snippet_line_start.map(|l| l as usize))
        .unwrap_or(1);
    Some(Reference {
        sym_id: sym_id.to_owned(),
        path,
        line,
        from_id: hit.enclosing_symbol.clone(),
        is_import: hit.reference_kind.as_deref() == Some("import"),
    })
}

pub(super) async fn fetch_refs_to(
    client: &Client,
    codebase: &str,
    sym_id: &str,
    namespace: Option<&str>,
) -> Result<IncomingRefs, ToolError> {
    let mut path = format!(
        "/v1/codebases/{codebase}/graph/references?symbol={}",
        urlencode(sym_id)
    );
    if let Some(ns) = namespace.filter(|ns| !ns.is_empty()) {
        let _ = write!(path, "&referenceNamespace={}", urlencode(ns));
    }
    let hits: Vec<api::SearchHit> = client
        .get(&path)
        .await
        .map_err(|error| live_error(&error))?;
    let refs = hits
        .iter()
        .filter_map(|hit| reference_from_hit(sym_id, hit))
        .collect();
    Ok(IncomingRefs {
        refs,
        unresolved: 0,
        tracks_unresolved: false,
    })
}

/// Resolve incoming references for multiple symbols through chunked
/// `POST /graph/batch` requests (`references: true`).
pub(super) async fn fetch_refs_to_batch(
    client: &Client,
    codebase: &str,
    ids: &[String],
) -> Result<Vec<(String, IncomingRefs)>, ToolError> {
    let mut by_symbol = post_graph_batch(client, codebase, ids, true).await?;
    Ok(ids
        .iter()
        .map(|id| {
            let refs = by_symbol
                .remove(id)
                .unwrap_or_default()
                .iter()
                .filter_map(|hit| reference_from_hit(id, hit))
                .collect();
            (
                id.clone(),
                IncomingRefs {
                    refs,
                    unresolved: 0,
                    tracks_unresolved: false,
                },
            )
        })
        .collect())
}

pub(super) async fn fetch_callers(
    client: &Client,
    codebase: &str,
    sym_id: &str,
) -> Result<CallersAnswer, ToolError> {
    let path = format!(
        "/v1/codebases/{codebase}/graph/who-calls?symbol={}",
        urlencode(sym_id)
    );
    let Some(hits): Option<Vec<api::SearchHit>> = client
        .get_opt(&path)
        .await
        .map_err(|error| live_error(&error))?
    else {
        return Ok(CallersAnswer {
            supported: true,
            callers: Vec::new(),
            unresolved: 0,
        });
    };
    let callers = hits
        .iter()
        .filter_map(|hit| {
            let mut caller = symbol_from_hit(hit)?;
            if matches!(caller.kind.as_str(), "" | "block" | "container") {
                "fn".clone_into(&mut caller.kind);
            }
            let site_path = caller.path.clone();
            let site_line = caller.line;
            Some(CallerHit {
                caller,
                path: site_path,
                line: site_line,
            })
        })
        .collect();
    Ok(CallersAnswer {
        supported: true,
        callers,
        unresolved: 0,
    })
}

pub(super) async fn fetch_refs_from(
    client: &Client,
    codebase: &str,
    sym_id: &str,
) -> Result<(Vec<Reference>, Vec<Symbol>), ToolError> {
    let path = format!(
        "/v1/codebases/{codebase}/graph/trace?symbol={}&depth=1",
        urlencode(sym_id)
    );
    let Some(trace): Option<api::TraceResult> = client
        .get_opt(&path)
        .await
        .map_err(|error| live_error(&error))?
    else {
        return Ok((Vec::new(), Vec::new()));
    };
    let mut refs = Vec::with_capacity(trace.callees.len());
    let mut side_symbols = Vec::with_capacity(trace.callees.len());
    for hit in &trace.callees {
        let Some(mut sym) = symbol_from_hit(hit) else {
            continue;
        };
        if matches!(sym.kind.as_str(), "" | "block" | "container") {
            "fn".clone_into(&mut sym.kind);
        }
        refs.push(Reference {
            sym_id: sym.id.clone(),
            path: sym.path.clone(),
            line: sym.line,
            from_id: Some(sym_id.to_owned()),
            is_import: false,
        });
        side_symbols.push(sym);
    }
    Ok((refs, side_symbols))
}

pub(super) async fn fetch_implementors(
    client: &Client,
    codebase: &str,
    sym_id: &str,
) -> Result<Vec<Symbol>, ToolError> {
    let path = format!(
        "/v1/codebases/{codebase}/graph/implementations?symbol={}",
        urlencode(sym_id)
    );
    let Some(hits): Option<Vec<api::SearchHit>> = client
        .get_opt(&path)
        .await
        .map_err(|error| live_error(&error))?
    else {
        return Ok(Vec::new());
    };
    Ok(hits.iter().filter_map(symbol_from_hit).collect())
}

/// Discover direct methods and fields belonging to `type_id` across files via
/// `/graph/symbols`, excluding method-local `param`/`var` entries.
pub(super) async fn fetch_type_members(
    client: &Client,
    codebase: &str,
    type_id: &str,
) -> Result<Vec<Symbol>, ToolError> {
    let short = type_id
        .rsplit("::")
        .next()
        .and_then(|part| part.rsplit('.').next())
        .unwrap_or(type_id);
    if short.is_empty() {
        return Ok(Vec::new());
    }
    let mut path = format!(
        "/v1/codebases/{codebase}/graph/symbols?query={}&mode=Substring&limit={TYPE_MEMBERS_LIMIT}",
        urlencode(short)
    );
    for kind in TYPE_MEMBER_KINDS {
        let _ = write!(path, "&kinds={kind}");
    }
    let Some(hits): Option<Vec<api::SymbolSearchHit>> = client
        .get_opt(&path)
        .await
        .map_err(|error| live_error(&error))?
    else {
        return Ok(Vec::new());
    };
    let colon_prefix = format!("{type_id}::");
    let dot_prefix = format!("{type_id}.");
    let members = hits
        .iter()
        .filter(|hit| {
            let rest = hit
                .qualified_name
                .strip_prefix(&colon_prefix)
                .or_else(|| hit.qualified_name.strip_prefix(&dot_prefix));
            let Some(rest) = rest else {
                return false;
            };
            !rest.is_empty()
                && !rest.contains("::")
                && !rest.contains('.')
                && !is_local_var_kind(&hit.kind)
        })
        .map(symbol_from_search_hit)
        .collect();
    Ok(members)
}

pub(super) async fn fetch_symbol_at(
    client: &Client,
    codebase: &str,
    rel_path: &str,
    line: u32,
    column: Option<u32>,
) -> Result<Option<Symbol>, ToolError> {
    let mut url = format!(
        "/v1/codebases/{codebase}/graph/symbol-at-position?path={}&line={line}",
        urlencode(rel_path)
    );
    if let Some(col) = column {
        let _ = write!(url, "&column={col}");
    }
    let hit: Option<api::SearchHit> = client
        .get_maybe(&url)
        .await
        .map_err(|error| live_error(&error))?;
    Ok(hit.as_ref().and_then(symbol_from_hit))
}

pub(super) async fn fetch_call_path(
    client: &Client,
    codebase: &str,
    from_id: &str,
    to_id: &str,
) -> Result<Option<Vec<Symbol>>, ToolError> {
    let path = format!(
        "/v1/codebases/{codebase}/graph/call-path?from={}&to={}",
        urlencode(from_id),
        urlencode(to_id),
    );
    match client.get::<Vec<api::SearchHit>>(&path).await {
        Ok(hits) => {
            let syms: Vec<Symbol> = hits.iter().filter_map(symbol_from_hit).collect();
            Ok((!syms.is_empty()).then_some(syms))
        }
        Err(error)
            if error.downcast_ref::<ApiFailure>().is_some_and(|failure| {
                failure.is_api_response()
                    && matches!(
                        failure.status(),
                        reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::BAD_REQUEST
                    )
            }) =>
        {
            Ok(None)
        }
        Err(error) => Err(live_error(&error)),
    }
}

pub(super) async fn fetch_file_imports(
    client: &Client,
    codebase: &str,
    filter_path: &str,
) -> Result<FileImportsAnswer, ToolError> {
    let base = if filter_path.is_empty() {
        format!("/v1/codebases/{codebase}/graph/imports")
    } else {
        format!(
            "/v1/codebases/{codebase}/graph/imports?path={}",
            urlencode(filter_path)
        )
    };
    let listing = read_edges::<api::ImportEdge>(client, &base)
        .await
        .map_err(|error| live_error(&error))?;
    let edges = listing
        .rows
        .into_iter()
        .map(|edge| ImportEdgeData {
            from: edge.from,
            to: edge.to,
            import_path: edge.import_path,
        })
        .collect();
    Ok(FileImportsAnswer {
        supported: true,
        edges,
    })
}

pub(super) async fn fetch_type_hierarchy(
    client: &Client,
    codebase: &str,
    symbol: &str,
    direction: &str,
    depth: u32,
) -> Result<TypeHierarchyData, ToolError> {
    let depth = depth.clamp(1, TYPE_HIERARCHY_MAX_DEPTH);
    let url = format!(
        "/v1/codebases/{codebase}/graph/type-hierarchy?symbol={}&direction={}&depth={depth}",
        urlencode(symbol),
        urlencode(direction),
    );
    let Some(raw): Option<api::TypeHierarchy> = client
        .get_opt(&url)
        .await
        .map_err(|error| live_error(&error))?
    else {
        return Ok(TypeHierarchyData::default());
    };
    let nodes = raw
        .nodes
        .into_iter()
        .map(|node| {
            let (line, end) = node
                .range
                .or(node.name_range)
                .map_or((1, 1), |r| (r.start.line as usize, r.last_line() as usize));
            TypeNodeData {
                identity: node.identity,
                name: node.name,
                qualified_name: node.qualified_name,
                path: node.path,
                line,
                end,
                kind: normalize_kind(&node.kind),
                external: node.external,
            }
        })
        .collect();
    let edges = raw
        .edges
        .into_iter()
        .map(|edge| TypeEdgeData {
            subtype: edge.subtype,
            supertype: edge.supertype,
            relation: edge.relation,
            origin: edge.origin,
            depth: edge.depth,
        })
        .collect();
    Ok(TypeHierarchyData {
        roots: raw.roots,
        nodes,
        edges,
        complete: raw.complete,
        caveat: raw.caveat,
    })
}

pub(super) async fn fetch_call_graph(
    client: &Client,
    codebase: &str,
    symbol: &str,
    direction: &str,
    depth: u32,
) -> Result<CallGraphData, ToolError> {
    let depth = depth.clamp(1, CALL_GRAPH_MAX_DEPTH);
    let url = format!(
        "/v1/codebases/{codebase}/graph/call-graph?symbol={}&depth={depth}&direction={}",
        urlencode(symbol),
        urlencode(direction),
    );
    let Some(raw): Option<api::CallGraph> = client
        .get_opt(&url)
        .await
        .map_err(|error| live_error(&error))?
    else {
        return Ok(CallGraphData::default());
    };
    Ok(CallGraphData {
        nodes: raw.nodes.iter().filter_map(symbol_from_hit).collect(),
        edges: raw
            .edges
            .into_iter()
            .map(|e| CallGraphEdgeData {
                from: e.from,
                to: e.to,
            })
            .collect(),
    })
}

pub(super) async fn fetch_flow_boundaries(
    client: &Client,
    codebase: &str,
    endpoint: &str,
    param: &str,
    boundary: &str,
) -> Result<Vec<String>, ToolError> {
    let url = format!(
        "/v1/codebases/{codebase}/graph/flow/{endpoint}?{param}={}",
        urlencode(boundary)
    );
    let boundaries: Option<Vec<String>> = client
        .get_opt(&url)
        .await
        .map_err(|error| live_error(&error))?;
    Ok(boundaries.unwrap_or_default())
}

pub(super) async fn fetch_flow_between(
    client: &Client,
    codebase: &str,
    from: &str,
    to: &str,
) -> Result<Vec<Symbol>, ToolError> {
    let url = format!(
        "/v1/codebases/{codebase}/graph/flow/between?from={}&to={}",
        urlencode(from),
        urlencode(to)
    );
    let Some(hits): Option<Vec<api::SearchHit>> = client
        .get_opt(&url)
        .await
        .map_err(|error| live_error(&error))?
    else {
        return Ok(Vec::new());
    };
    Ok(hits.iter().filter_map(symbol_from_hit).collect())
}

pub(super) async fn fetch_external_links(
    client: &Client,
    codebase: &str,
    filter_path: Option<&str>,
) -> Result<Vec<ExternalLinkData>, ToolError> {
    let base = match filter_path.filter(|p| !p.is_empty()) {
        Some(path) => format!(
            "/v1/codebases/{codebase}/graph/external-links?path={}",
            urlencode(path)
        ),
        None => format!("/v1/codebases/{codebase}/graph/external-links"),
    };
    let listing = read_pages::<api::ExternalLink>(client, &base)
        .await
        .map_err(|error| live_error(&error))?;
    Ok(listing
        .rows
        .into_iter()
        .map(|link| {
            let target_line = link
                .native_target
                .as_ref()
                .and_then(|landing| landing.range.or(landing.name_range))
                .map(|r| r.start.line as usize);
            ExternalLinkData {
                from_file: link.from_file,
                import_path: link.import_path,
                ecosystem: link.ecosystem,
                target_package: link.target_package,
                descriptor: link.descriptor,
                target_codebase_id: link.target_codebase_id,
                target_file: link.target_file,
                target_name: link.target_name,
                target_line,
                confidence: link.confidence,
            }
        })
        .collect())
}

pub(super) async fn fetch_symbol_edges(
    client: &Client,
    codebase: &str,
    filter_path: Option<&str>,
) -> Result<Vec<SymbolEdgeData>, ToolError> {
    let base = match filter_path.filter(|p| !p.is_empty()) {
        Some(path) => format!(
            "/v1/codebases/{codebase}/graph/symbol-edges?path={}",
            urlencode(path)
        ),
        None => format!("/v1/codebases/{codebase}/graph/symbol-edges"),
    };
    let listing = read_edges::<api::SymbolEdge>(client, &base)
        .await
        .map_err(|error| live_error(&error))?;
    Ok(listing
        .rows
        .into_iter()
        .map(|edge| SymbolEdgeData {
            from_file: edge.from_file,
            name: edge.name,
            to_file: edge.to_file,
            to_line: edge.range.start.line as usize,
            moniker: edge.moniker,
        })
        .collect())
}
