//! `search`: cross-domain semantic search, and its rendering.

use std::fmt::Write;

use super::completeness::{BudgetedResult, budget_note, rerank_note};
use super::render::{HitContext, markdown_code, render_hits_inner};
use super::{
    Evidence, FailureKind, FollowUp, QueryOutput, QueryPresentation, ToolError, display,
    result_limit, source,
};
use crate::client::{Client, api};

/// Options that shape a `search` beyond the query — passed straight to the
/// server, which owns the shaping (ranking bias, kind filter, symbol
/// granularity) so every client behaves identically. All-default reproduces a
/// plain search. Enumerated values arrive already resolved through
/// [`super::choices`], in the spelling of the server.
#[derive(Debug, Default, Clone)]
pub struct SearchOpts {
    /// Ranking bias, from [`super::choices::PREFER`]. `None` is unbiased.
    pub prefer: Option<&'static str>,
    /// Restrict to these chunk kinds, from [`super::choices::CHUNK_KIND`].
    pub kinds: Vec<&'static str>,
    /// Ask the server for full enclosing-symbol bodies, and render them in full.
    pub expand: bool,
    /// Server scope lens, from [`super::choices::SCOPE`].
    pub scope: Option<&'static str>,
    /// Explicit authorized codebase ids. Suppresses the current-codebase lens.
    pub codebase_ids: Vec<String>,
}

impl SearchOpts {
    /// Refuse a scope together with explicit codebase ids: the two select
    /// codebases in different ways, and the server accepts one.
    pub(crate) fn check_lens(&self) -> Result<(), ToolError> {
        if self.scope.is_some() && !self.codebase_ids.is_empty() {
            return Err(ToolError::new(
                "search_codebase",
                FailureKind::InvalidArgument,
                "scope and codebase_ids are mutually exclusive",
            ));
        }
        Ok(())
    }
}

/// Cross-domain search, scoped to the launched codebase when one is set. The
/// server applies the kind filter, ranking bias, and symbol granularity; the
/// client sends the options, checks source binding, and renders.
pub async fn search(
    client: &Client,
    query: &str,
    top_k: u32,
    domains: &[String],
    opts: &SearchOpts,
    presentation: QueryPresentation,
) -> Result<QueryOutput, ToolError> {
    let top_k = result_limit("search_codebase", "top_k", top_k)?;
    opts.check_lens()?;
    let body = api::SearchRequestBody {
        query,
        top_k,
        codebase_id: (opts.scope.is_none() && opts.codebase_ids.is_empty())
            .then(|| client.codebase().ok())
            .flatten(),
        codebase_ids: (!opts.codebase_ids.is_empty()).then(|| opts.codebase_ids.clone()),
        scope: opts.scope.map(str::to_string),
        domains: if domains.is_empty() {
            None
        } else {
            Some(domains.to_vec())
        },
        filters: None,
        kinds: (!opts.kinds.is_empty())
            .then(|| opts.kinds.iter().map(ToString::to_string).collect()),
        prefer: opts.prefer.map(str::to_string),
        granularity: opts.expand.then(|| "Symbol".to_string()),
    };
    let (hits, headers) = client
        .post_read_budgeted::<_, Vec<api::SearchHit>>("/v1/search", &body)
        .await
        .map_err(|e| ToolError::from_client("search_codebase", &e))?;
    let hits = std::sync::Arc::new(hits);

    // Only exact source bytes and coordinates can bind an indexed hit locally.
    let context = HitContext::search(
        client.local_root(),
        client.codebase_raw(),
        opts.scope.is_none() && opts.codebase_ids.is_empty() && client.codebase_raw().is_some(),
    );
    let sources = if hits.is_empty() {
        Vec::new()
    } else {
        source::hit_sources_in_context(client, &hits, context).await
    };
    let mut text = headers
        .truncation
        .as_ref()
        .map_or_default(|reason| budget_note(BudgetedResult::Search, reason));
    let display = if presentation == QueryPresentation::Inspector {
        let note = text.strip_suffix('\n');
        display::search(client, query, &hits, &sources, context, note)
    } else {
        None
    };
    if let Some(note) = headers.rerank.as_ref().and_then(rerank_note) {
        text.push_str(&note);
    }
    write!(text, "**Search** {}\n\n", markdown_code(query))
        .expect("writing to a String cannot fail");
    text.push_str(&render_hits_inner(
        &hits,
        "no results",
        context,
        true,
        &sources,
        opts.expand,
    ));
    let stale_paths = sources
        .iter()
        .zip(hits.iter())
        .filter(|(source, _)| source.warning().is_some())
        .filter_map(|(_, hit)| hit.path.as_deref())
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let evidence = Evidence {
        stale_paths: (!sources.is_empty()).then_some(stale_paths),
        truncated: headers.truncation.is_some(),
    };
    // The first ranked code symbol is the likeliest subject of a next exact
    // question; a document heading is not a graph symbol.
    let follow_up = hits
        .iter()
        .filter(|hit| hit.domain_id == "code")
        .find_map(|hit| hit.symbol.clone())
        .map(FollowUp::Symbol);
    Ok(QueryOutput::new(text, display)
        .with_evidence(evidence)
        .with_follow_up(follow_up))
}

#[cfg(test)]
mod tests;
