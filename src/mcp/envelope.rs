//! The one renderer that finishes every MCP tool result.
//!
//! `call_tool` passes each successful result through [`finish`] with the record
//! of its call, and [`finish_execution`] renders a [`CodeExecution`] with the
//! same blocks and metadata. The renderer adds, in this order:
//!
//! 1. one `note:` line for each partial answer: a partial graph answer, or
//!    an answer from another copy while the copy of the checkout indexes;
//! 2. the freshness footer when the index is not current.
//!
//! It also writes the same facts as structured metadata, so a host can read
//! them without parsing text:
//!
//! - `semctlWarnings`: the partial answers, as their `note:` text;
//! - `semctlFreshness`: `{state, indexedRevision, graphFresh, complete}`. A
//!   field that the call does not know is absent.
//!
//! An error result has no answer to qualify, so it passes unchanged.

use rmcp::model::{CallToolResult, Content, Meta, RawContent};
use serde_json::{Map, Value, json};

use super::budget::CallRecord;
use super::freshness::Freshness;
use crate::client::PartialAnswer;
use crate::code::qualify_partial_text;
use crate::code::service::CodeExecution;

/// Render a completed [`CodeExecution`] into an MCP [`CallToolResult`].
pub(crate) fn finish_execution(execution: CodeExecution) -> CallToolResult {
    let mut content = vec![Content::text(execution.text)];
    if let Some(note) = execution.update_note {
        content.push(Content::text(note));
    }
    let mut meta = Meta::new();
    if !execution.warnings.is_empty() {
        content.extend(
            execution
                .warnings
                .iter()
                .map(|warning| Content::text(format!("note: {warning}"))),
        );
        meta.insert("semctlWarnings".into(), json!(execution.warnings));
    }
    if let Some(footer) = execution.freshness.as_ref().and_then(Freshness::footer) {
        content.push(Content::text(footer));
    }
    meta.insert(
        "semctlFreshness".into(),
        build_freshness_meta(execution.freshness.as_ref(), execution.complete),
    );
    let mut result = CallToolResult::success(content);
    result.meta = Some(meta);
    result
}

/// Finish `result` with the facts of its call.
pub(super) fn finish(
    mut result: CallToolResult,
    record: &CallRecord,
    partial: &[PartialAnswer],
    freshness: Option<&Freshness>,
) -> CallToolResult {
    if result.is_error == Some(true)
        || result
            .meta
            .as_ref()
            .is_some_and(|meta| meta.contains_key("semctlFreshness"))
    {
        return result;
    }
    let meta = result.meta.get_or_insert_with(Meta::new);

    if !partial.is_empty() {
        for block in &mut result.content {
            if let RawContent::Text(raw) = &mut block.raw {
                raw.text = qualify_partial_text(&raw.text);
            }
        }
        let warnings: Vec<String> = partial.iter().map(ToString::to_string).collect();
        result.content.extend(
            warnings
                .iter()
                .map(|warning| Content::text(format!("note: {warning}"))),
        );
        meta.insert("semctlWarnings".into(), json!(warnings));
    }

    let footer = freshness.and_then(Freshness::footer);
    if let Some(footer) = footer {
        result.content.push(Content::text(footer));
    }

    // `complete` is true only when nothing the call knows says that the
    // answer may lack something: no partial graph answer, no budget cut, and a
    // current index.
    let complete = partial.is_empty() && !record.truncated && footer.is_none();
    meta.insert(
        "semctlFreshness".into(),
        build_freshness_meta(freshness, complete),
    );
    result
}

/// Build the structured `semctlFreshness` metadata object.
pub(crate) fn build_freshness_meta(freshness: Option<&Freshness>, complete: bool) -> Value {
    let mut structured = Map::new();
    if let Some(freshness) = freshness {
        structured.insert("state".into(), json!(freshness.state.name()));
        if let Some(revision) = freshness.indexed_revision.as_deref() {
            structured.insert("indexedRevision".into(), json!(revision));
        }
        if let Some(graph_fresh) = freshness.graph_fresh {
            structured.insert("graphFresh".into(), json!(graph_fresh));
        }
    }
    structured.insert("complete".into(), json!(complete));
    Value::Object(structured)
}

#[cfg(test)]
mod tests;
