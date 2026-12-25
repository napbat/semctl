//! Graph and semantic-search backends for the `code` engine.
//!
//! [`CodeBackend`] defines the single batched wire seam between `semctl` and
//! the server: one batch query carrying missing lookups, dirty file digests,
//! and an optional snapshot pin. Two implementations exist for this proof of
//! concept:
//!
//! - [`FixtureBackend`]: answers immediately from an exported JSON graph
//!   snapshot (with optional simulated network latency) for fast offline
//!   evaluation.
//! - [`LiveRestBackend`]: fans out a batch concurrently across the server's
//!   existing REST endpoints until the single server-side batch endpoint lands.

mod live;

pub(crate) use live::{LiveRestBackend, Readiness};

use std::collections::{HashMap, HashSet};
use std::fs;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Deserialize;

use super::model::{
    BatchQuery, BatchResponse, CallGraphData, CallersAnswer, CatalogFilesPageData,
    FileImportsAnswer, IncomingRefs, LookupKey, MeaningHit, NameLookup, PlanData, ProjectGraphData,
    Reference, RepoStatusData, SearchResultHit, Symbol, TypeHierarchyData, UnusedPageData,
};
use crate::editing::Refusal;
use crate::query::ToolError;

/// Maximum number of near-name suggestions returned on an exact-name miss.
pub(super) const MAX_SIMILAR_NAMES: usize = 6;

/// Number of fuzzy or substring symbol hits fetched before filtering local
/// variables, deprioritizing test symbols, and truncating to [`MAX_SIMILAR_NAMES`].
pub(super) const SIMILAR_FETCH_LIMIT: usize = 40;

/// Multiplier applied to the missed query length when classifying an overly
/// long candidate name (such as a sentence-style test helper) in
/// [`rank_similar_symbols`].
const SIMILAR_LONG_NAME_MULTIPLIER: usize = 2;

/// Extra byte slack added to `query.len() * SIMILAR_LONG_NAME_MULTIPLIER` when
/// distinguishing concise symbol names from sentence-style names.
const SIMILAR_LONG_NAME_SLACK: usize = 12;

/// Rank near-name suggestions so concise non-test declarations precede overly
/// long names and test symbols, dropping local variables and deduplicating by
/// qualified name.
pub(super) fn rank_similar_symbols(mut syms: Vec<Symbol>, query: &str) -> Vec<Symbol> {
    syms.retain(|sym| !super::kinds::is_local_var_kind(&sym.kind));
    let max_concise = query
        .len()
        .saturating_mul(SIMILAR_LONG_NAME_MULTIPLIER)
        .saturating_add(SIMILAR_LONG_NAME_SLACK);
    syms.sort_by_key(|sym| (sym.is_test, sym.name.len() > max_concise));
    let mut seen = HashSet::new();
    syms.into_iter()
        .filter(|sym| seen.insert(sym.qual.clone()))
        .take(MAX_SIMILAR_NAMES)
        .collect()
}

/// Boxed future returned by [`CodeBackend::fetch_batch`].
pub(crate) type BatchFuture<'a> =
    Pin<Box<dyn Future<Output = Result<BatchResponse, ToolError>> + Send + 'a>>;

/// Batched graph and semantic lookup seam.
pub(crate) trait CodeBackend: Send + Sync + std::fmt::Debug {
    /// Fetch all missing lookups in `query` against one pinned snapshot.
    fn fetch_batch(&self, query: BatchQuery) -> BatchFuture<'_>;
}

/// Compact exported graph snapshot used by [`FixtureBackend`].
#[derive(Debug, Deserialize)]
struct FixtureFile {
    paths: Vec<String>,
    symbols: Vec<FixtureSym>,
    refs: Vec<(usize, usize, usize, Option<usize>, bool)>,
    #[serde(default)]
    meaning: HashMap<String, Vec<MeaningHit>>,
}

#[derive(Debug, Deserialize)]
struct FixtureSym {
    name: String,
    owner: String,
    qual: String,
    kind: String,
    path: usize,
    line: usize,
    end: usize,
    sig: String,
    is_test: bool,
    parent: Option<usize>,
    #[serde(default)]
    impls: Vec<usize>,
    #[serde(default)]
    children: Vec<usize>,
    #[serde(default)]
    added: Vec<usize>,
}

/// Offline in-memory backend loaded from an exported JSON graph fixture.
#[derive(Debug)]
pub(crate) struct FixtureBackend {
    symbols: HashMap<String, Symbol>,
    by_name: HashMap<String, Vec<Symbol>>,
    by_file: HashMap<String, Vec<Symbol>>,
    refs_to: HashMap<String, Vec<Reference>>,
    refs_from: HashMap<String, Vec<Reference>>,
    implementors: HashMap<String, Vec<Symbol>>,
    type_members: HashMap<String, Vec<Symbol>>,
    meaning: HashMap<String, Vec<MeaningHit>>,
    simulated_rtt: Duration,
}

impl FixtureBackend {
    /// Load a compact fixture JSON file from disk.
    pub(crate) fn load(path: &Path, simulated_rtt: Duration) -> Result<Self> {
        let bytes =
            fs::read(path).with_context(|| format!("read code fixture {}", path.display()))?;
        let raw: FixtureFile = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse code fixture {}", path.display()))?;
        Ok(Self::from_raw(raw, simulated_rtt))
    }

    fn from_raw(raw: FixtureFile, simulated_rtt: Duration) -> Self {
        let sym_id = |index: usize| format!("s{index}");
        let mut symbols = HashMap::with_capacity(raw.symbols.len());
        let mut by_name: HashMap<String, Vec<Symbol>> = HashMap::new();
        let mut by_file: HashMap<String, Vec<Symbol>> = HashMap::new();
        let mut implementors: HashMap<String, Vec<Symbol>> = HashMap::new();
        let mut type_members: HashMap<String, Vec<Symbol>> = HashMap::new();

        let built: Vec<Symbol> = raw
            .symbols
            .iter()
            .enumerate()
            .map(|(idx, sym)| Symbol {
                id: sym_id(idx),
                name: sym.name.clone(),
                owner: sym.owner.clone(),
                qual: sym.qual.clone(),
                kind: sym.kind.clone(),
                path: raw.paths.get(sym.path).cloned().unwrap_or_default(),
                line: sym.line,
                end: sym.end,
                sig: sym.sig.clone(),
                is_test: sym.is_test,
                parent_id: sym.parent.map(sym_id),
                impl_ids: sym.impls.iter().copied().map(sym_id).collect(),
                children_ids: sym.children.iter().copied().map(sym_id).collect(),
            })
            .collect();

        for (idx, sym) in built.iter().enumerate() {
            symbols.insert(sym.id.clone(), sym.clone());
            by_name
                .entry(sym.name.clone())
                .or_default()
                .push(sym.clone());
            by_file
                .entry(sym.path.clone())
                .or_default()
                .push(sym.clone());
            for impl_id in &sym.impl_ids {
                implementors
                    .entry(impl_id.clone())
                    .or_default()
                    .push(sym.clone());
            }
            let added_list: Vec<Symbol> = raw.symbols[idx]
                .added
                .iter()
                .filter_map(|&member_idx| built.get(member_idx).cloned())
                .collect();
            if !added_list.is_empty() {
                type_members.insert(sym.id.clone(), added_list);
            }
        }

        let mut refs_to: HashMap<String, Vec<Reference>> = HashMap::new();
        let mut refs_from: HashMap<String, Vec<Reference>> = HashMap::new();
        for (target_idx, path_idx, line, from_idx, is_import) in raw.refs {
            let reference = Reference {
                sym_id: sym_id(target_idx),
                path: raw.paths.get(path_idx).cloned().unwrap_or_default(),
                line,
                from_id: from_idx.map(sym_id),
                is_import,
            };
            refs_to
                .entry(reference.sym_id.clone())
                .or_default()
                .push(reference.clone());
            if let Some(from_id) = &reference.from_id {
                refs_from
                    .entry(from_id.clone())
                    .or_default()
                    .push(reference);
            }
        }

        Self {
            symbols,
            by_name,
            by_file,
            refs_to,
            refs_from,
            implementors,
            type_members,
            meaning: raw.meaning,
            simulated_rtt,
        }
    }

    fn similar_names(&self, name: &str) -> Vec<Symbol> {
        let low = name.to_ascii_lowercase();
        let mut candidates: Vec<&String> = self
            .by_name
            .keys()
            .filter(|candidate| {
                let c_low = candidate.to_ascii_lowercase();
                candidate.len() > 2
                    && (c_low.contains(&low)
                        || (low.len() > 5
                            && low.contains(&c_low)
                            && candidate.len() * 5 > low.len() * 3))
            })
            .collect();
        candidates.sort_by_key(|candidate| candidate.len().abs_diff(name.len()));
        let syms: Vec<Symbol> = candidates
            .into_iter()
            .filter_map(|candidate| self.by_name.get(candidate))
            .flatten()
            .cloned()
            .collect();
        rank_similar_symbols(syms, name)
    }

    fn answer_sync(&self, query: &BatchQuery) -> BatchResponse {
        let mut resp = BatchResponse {
            snapshot_id: Some("fixture-snapshot".to_owned()),
            ..BatchResponse::default()
        };
        for key in &query.lookups {
            match key {
                LookupKey::ByName(name) => {
                    let syms = self.by_name.get(name).cloned().unwrap_or_default();
                    let similar = if syms.is_empty() {
                        self.similar_names(name)
                    } else {
                        Vec::new()
                    };
                    resp.wire_bytes += estimate_symbols_bytes(&syms);
                    resp.by_name
                        .insert(name.clone(), NameLookup { syms, similar });
                }
                LookupKey::ByFile(path) => {
                    let syms = self.by_file.get(path).cloned().unwrap_or_default();
                    resp.wire_bytes += estimate_symbols_bytes(&syms);
                    resp.by_file.insert(path.clone(), syms);
                }
                LookupKey::Symbol(id) => {
                    if let Some(sym) = self.symbols.get(id) {
                        resp.wire_bytes += 60 + sym.sig.len();
                        resp.symbols.insert(id.clone(), sym.clone());
                    }
                }
                LookupKey::RefsTo(id) => {
                    let refs = self.refs_to.get(id).cloned().unwrap_or_default();
                    for r in &refs {
                        if let Some(from_id) = &r.from_id
                            && let Some(from_sym) = self.symbols.get(from_id)
                        {
                            resp.symbols.insert(from_id.clone(), from_sym.clone());
                        }
                    }
                    resp.wire_bytes += 8 + refs.len() * 28;
                    resp.refs_to.insert(
                        id.clone(),
                        IncomingRefs {
                            refs,
                            unresolved: 0,
                            tracks_unresolved: true,
                        },
                    );
                }
                LookupKey::RefsFrom(id) => {
                    let refs = self.refs_from.get(id).cloned().unwrap_or_default();
                    for r in &refs {
                        if let Some(target) = self.symbols.get(&r.sym_id) {
                            resp.symbols.insert(r.sym_id.clone(), target.clone());
                        }
                    }
                    resp.wire_bytes += 8 + refs.len() * 28;
                    resp.refs_from.insert(id.clone(), refs);
                }
                LookupKey::Implementors(id) => {
                    let imps = self.implementors.get(id).cloned().unwrap_or_default();
                    resp.wire_bytes += estimate_symbols_bytes(&imps);
                    resp.implementors.insert(id.clone(), imps);
                }
                LookupKey::TypeMembers(id) => {
                    let members = self.type_members.get(id).cloned().unwrap_or_default();
                    resp.wire_bytes += estimate_symbols_bytes(&members);
                    resp.type_members.insert(id.clone(), members);
                }
                LookupKey::ByMeaning(phrase) => {
                    let hits = self.meaning.get(phrase).cloned().unwrap_or_default();
                    resp.wire_bytes += 16 + hits.len() * 48;
                    resp.by_meaning.insert(phrase.clone(), hits);
                }
                LookupKey::CallPath { from, to } => {
                    resp.call_paths.insert((from.clone(), to.clone()), None);
                }
                other => self.answer_extended(other, &mut resp),
            }
        }
        resp
    }

    fn answer_extended(&self, key: &LookupKey, resp: &mut BatchResponse) {
        match key {
            LookupKey::RefsToNamespace { id, namespace } => {
                let refs = self.refs_to.get(id).cloned().unwrap_or_default();
                resp.refs_to_ns.insert(
                    (id.clone(), namespace.clone()),
                    IncomingRefs {
                        refs,
                        unresolved: 0,
                        tracks_unresolved: true,
                    },
                );
            }
            LookupKey::Callers(id) => {
                let refs = self.refs_to.get(id).cloned().unwrap_or_default();
                for r in &refs {
                    if let Some(from_id) = &r.from_id
                        && let Some(from_sym) = self.symbols.get(from_id)
                    {
                        resp.symbols.insert(from_id.clone(), from_sym.clone());
                    }
                }
                resp.refs_to.insert(
                    id.clone(),
                    IncomingRefs {
                        refs,
                        unresolved: 0,
                        tracks_unresolved: true,
                    },
                );
                resp.callers.insert(id.clone(), CallersAnswer::default());
            }
            LookupKey::FileImports(path) => {
                if let Some(syms) = self.by_file.get(path) {
                    resp.by_file.insert(path.clone(), syms.clone());
                }
                resp.file_imports
                    .insert(path.clone(), FileImportsAnswer::default());
            }
            LookupKey::Search(spec) => {
                resp.searches
                    .insert(spec.clone(), self.fixture_search(spec));
            }
            LookupKey::SymbolSearch(spec) => {
                resp.symbol_searches
                    .insert(spec.clone(), self.fixture_symbol_search(spec));
            }
            LookupKey::SymbolAt { path, line, column } => {
                let found = self
                    .by_file
                    .get(path)
                    .and_then(|syms| super::model::enclosing_symbol(syms, *line as usize))
                    .cloned();
                resp.symbol_at.insert((path.clone(), *line, *column), found);
            }
            LookupKey::TypeHierarchy {
                symbol,
                direction,
                depth,
            } => {
                resp.type_hierarchies.insert(
                    (symbol.clone(), direction.clone(), *depth),
                    TypeHierarchyData::default(),
                );
            }
            LookupKey::CallGraph {
                symbol,
                direction,
                depth,
            } => {
                resp.call_graphs.insert(
                    (symbol.clone(), direction.clone(), *depth),
                    CallGraphData::default(),
                );
            }
            LookupKey::FlowReaches(from) => {
                resp.flow_reaches.insert(from.clone(), Vec::new());
            }
            LookupKey::FlowInto(to) => {
                resp.flow_into.insert(to.clone(), Vec::new());
            }
            LookupKey::FlowBetween { from, to } => {
                resp.flow_between
                    .insert((from.clone(), to.clone()), Vec::new());
            }
            other => self.answer_repo(other, resp),
        }
    }

    fn fixture_search(&self, spec: &super::model::SearchSpec) -> Vec<SearchResultHit> {
        self.meaning
            .get(&spec.query)
            .into_iter()
            .flatten()
            .take(spec.top_k as usize)
            .enumerate()
            .map(|(idx, hit)| SearchResultHit {
                domain_id: "code".to_owned(),
                id: format!("fixture-{idx}"),
                score: 1.0,
                codebase_id: None,
                path: Some(hit.path.clone()),
                line: hit.line,
                end: hit.end,
                symbol: None,
                qualified_symbol: None,
                kind: "block".to_owned(),
                snippet: String::new(),
            })
            .collect()
    }

    fn fixture_symbol_search(&self, spec: &super::model::SymbolSearchSpec) -> Vec<Symbol> {
        let q = spec.query.to_ascii_lowercase();
        let wanted_kinds: HashSet<String> = spec
            .kinds
            .iter()
            .flat_map(|k| super::kinds::expand_canonical_kinds(k))
            .collect();
        self.symbols
            .values()
            .filter(|s| {
                let name = s.name.to_ascii_lowercase();
                let qual = s.qual.to_ascii_lowercase();
                match spec.mode.to_ascii_lowercase().as_str() {
                    "exact" => name == q || qual == q,
                    "prefix" => name.starts_with(&q) || qual.starts_with(&q),
                    _ => name.contains(&q) || qual.contains(&q),
                }
            })
            .filter(|s| wanted_kinds.is_empty() || wanted_kinds.contains(&s.kind))
            .filter(|s| {
                spec.path_prefix
                    .as_deref()
                    .is_none_or(|pref| s.path.starts_with(pref))
            })
            .take(spec.limit as usize)
            .cloned()
            .collect()
    }

    fn answer_repo(&self, key: &LookupKey, resp: &mut BatchResponse) {
        let _ = self;
        match key {
            LookupKey::ExternalLinks(path) => {
                resp.external_links.insert(path.clone(), Vec::new());
            }
            LookupKey::SymbolEdges(path) => {
                resp.symbol_edges.insert(path.clone(), Vec::new());
            }
            LookupKey::Unused { page, page_size } => {
                resp.unused
                    .insert((*page, *page_size), UnusedPageData::default());
            }
            LookupKey::Cycles => resp.cycles = Some(Vec::new()),
            LookupKey::Duplicates => resp.duplicates = Some(Vec::new()),
            LookupKey::Projects => resp.projects = Some(ProjectGraphData::default()),
            LookupKey::Domains => resp.domains = Some(Vec::new()),
            LookupKey::Codebases => resp.codebases = Some(Vec::new()),
            LookupKey::Status => resp.status = Some(RepoStatusData::default()),
            LookupKey::ServerFiles {
                filter,
                page,
                page_size,
            } => {
                resp.server_files.insert(
                    (filter.clone(), *page, *page_size),
                    CatalogFilesPageData::default(),
                );
            }
            LookupKey::FileTree => resp.file_tree = Some(Vec::new()),
            LookupKey::ServerRead(spec) => {
                resp.server_reads.insert(spec.clone(), None);
            }
            LookupKey::ServerGrep(spec) => {
                resp.server_greps.insert(spec.clone(), Vec::new());
            }
            LookupKey::Plan(change) => {
                let refusal = Refusal::new("offline", "a fixture cannot plan a change");
                resp.plans
                    .insert(change.clone(), PlanData::refused(refusal));
            }
            _ => {}
        }
    }
}

impl CodeBackend for FixtureBackend {
    fn fetch_batch(&self, query: BatchQuery) -> BatchFuture<'_> {
        Box::pin(async move {
            if !self.simulated_rtt.is_zero() {
                tokio::time::sleep(self.simulated_rtt).await;
            }
            Ok(self.answer_sync(&query))
        })
    }
}

pub(super) fn estimate_symbols_bytes(syms: &[Symbol]) -> usize {
    syms.iter().map(|s| 60 + s.sig.len()).sum::<usize>() + 8
}
