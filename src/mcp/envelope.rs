//! The one renderer that finishes every MCP tool result.
//!
//! `call_tool` passes each successful result through [`finish`] with the record
//! of its call. The renderer adds, in this order:
//!
//! 1. one `note:` line for each partial answer: a partial graph answer, or
//!    an answer from another copy while the copy of the checkout indexes;
//! 2. one `note: ignored_arguments …` line when the call dropped invalid
//!    enumerated values, naming the valid values;
//! 3. the `next:` line that names the graph tools for the subject of the
//!    result, when the caller gives one;
//! 4. the freshness footer when the index is not current.
//!
//! It also writes the same facts as structured metadata, so a host can read
//! them without parsing text:
//!
//! - `semctlWarnings`: the partial answers, as their `note:` text;
//! - `semctlIgnoredArguments`: `[{argument, value, valid}]`;
//! - `semctlFreshness`: `{state, indexedRevision, graphFresh, stalePaths,
//!   complete}`. A field that the call does not know is absent.
//!
//! An error result has no answer to qualify, so it passes unchanged.

use rmcp::model::{CallToolResult, Content, Meta};
use serde_json::{Map, Value, json};

use super::budget::CallRecord;
use super::freshness::{Freshness, IndexState};
use crate::client::PartialAnswer;
use crate::query::with_index_warning;

/// The footer of an index whose code graph lags its files.
const GRAPH_LAGS: &str = "(index freshness: the code graph lags the indexed files — graph \
                          results may be stale; run sync_status)";

/// Finish `result` with the facts of its call.
pub(super) fn finish(
    mut result: CallToolResult,
    record: &CallRecord,
    partial: &[PartialAnswer],
    follow_up: Option<&str>,
    freshness: Option<&Freshness>,
) -> CallToolResult {
    if result.is_error == Some(true) {
        return result;
    }
    let meta = result.meta.get_or_insert_with(Meta::new);

    if !partial.is_empty() {
        let warnings: Vec<String> = partial.iter().map(ToString::to_string).collect();
        result.content.extend(
            warnings
                .iter()
                .map(|warning| Content::text(format!("note: {warning}"))),
        );
        meta.insert("semctlWarnings".into(), json!(warnings));
    }

    if !record.ignored.is_empty() {
        let listed: Vec<String> = record.ignored.iter().map(ToString::to_string).collect();
        result.content.push(Content::text(format!(
            "note: ignored_arguments {}",
            listed.join("; ")
        )));
        let structured: Vec<Value> = record
            .ignored
            .iter()
            .map(|ignored| {
                json!({
                    "argument": ignored.argument,
                    "value": ignored.value,
                    "valid": ignored.valid,
                })
            })
            .collect();
        meta.insert("semctlIgnoredArguments".into(), Value::Array(structured));
    }

    if let Some(follow_up) = follow_up {
        result.content.push(Content::text(follow_up));
    }

    let state = freshness.map(|freshness| freshness.state);
    let graph_fresh = freshness.and_then(|freshness| freshness.graph_fresh);
    let footer = state
        .and_then(IndexState::footer)
        .or((graph_fresh == Some(false)).then_some(GRAPH_LAGS));
    if let Some(footer) = footer {
        result.content.push(Content::text(footer));
    }
    if let Some(display) = meta.remove("semctlDisplay")
        && let Some(display) = with_search_warning(display, footer)
    {
        meta.insert("semctlDisplay".into(), display);
    }

    // `complete` is true only when nothing the call knows says that the
    // answer may lack something: no partial graph answer, no cut, no stale
    // path, and a current index.
    let complete = partial.is_empty()
        && !record.evidence.truncated
        && record.evidence.stale_paths.unwrap_or(0) == 0
        && footer.is_none();
    let mut structured = Map::new();
    if let Some(state) = state {
        structured.insert("state".into(), json!(state.name()));
    }
    if let Some(revision) = freshness.and_then(|freshness| freshness.indexed_revision.as_deref()) {
        structured.insert("indexedRevision".into(), json!(revision));
    }
    if let Some(graph_fresh) = graph_fresh {
        structured.insert("graphFresh".into(), json!(graph_fresh));
    }
    if let Some(stale_paths) = record.evidence.stale_paths {
        structured.insert("stalePaths".into(), json!(stale_paths));
    }
    structured.insert("complete".into(), json!(complete));
    meta.insert("semctlFreshness".into(), Value::Object(structured));
    result
}

/// A search display carries the freshness footer for the native inspector.
/// Other displays pass unchanged.
fn with_search_warning(display: Value, footer: Option<&str>) -> Option<Value> {
    if display.get("kind").and_then(Value::as_str) == Some("search") {
        with_index_warning(display, footer)
    } else {
        Some(display)
    }
}

#[cfg(test)]
mod tests;
