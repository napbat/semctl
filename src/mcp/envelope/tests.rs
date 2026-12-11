//! The result renderer: notes, footers, and structured metadata.

use rmcp::model::{CallToolResult, Content};
use serde_json::Value;

use super::finish;
use crate::mcp::budget::CallRecord;
use crate::mcp::freshness::{Freshness, IndexState};
use crate::query::Evidence;
use crate::query::choices::IgnoredArgument;

fn texts(result: &Value) -> Vec<String> {
    result["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["text"].as_str().unwrap().to_string())
        .collect()
}

fn render(record: &CallRecord, freshness: Option<&Freshness>) -> Value {
    let result = CallToolResult::success(vec![Content::text("answer")]);
    serde_json::to_value(finish(result, record, &[], None, freshness)).unwrap()
}

#[test]
fn a_follow_up_line_comes_after_the_answer_and_before_the_freshness_footer() {
    let failed = Freshness {
        state: IndexState::SyncFailed,
        indexed_revision: None,
        graph_fresh: None,
    };
    let result = CallToolResult::success(vec![Content::text("answer")]);
    let next = "next: for symbol `run`, `who_calls` returns its callers, in one call each.";
    let result = serde_json::to_value(finish(
        result,
        &CallRecord::default(),
        &[],
        Some(next),
        Some(&failed),
    ))
    .unwrap();
    let texts = texts(&result);
    assert_eq!(texts[..2], ["answer", next]);
    assert!(texts[2].contains("the last sync FAILED"), "{texts:?}");
}

#[test]
fn an_ignored_argument_is_a_note_and_metadata_with_the_valid_values() {
    let record = CallRecord {
        ignored: vec![IgnoredArgument {
            argument: "direction",
            value: "Up".into(),
            valid: vec!["Callers", "Callees", "Both"],
        }],
        ..CallRecord::default()
    };
    let result = render(&record, None);
    assert_eq!(
        texts(&result),
        [
            "answer",
            r#"note: ignored_arguments direction="Up" (valid: Callers, Callees, Both)"#
        ]
    );
    assert_eq!(result["_meta"]["semctlIgnoredArguments"][0]["value"], "Up");
    assert_eq!(result["_meta"]["semctlFreshness"]["complete"], true);
}

#[test]
fn a_current_index_adds_metadata_but_no_footer() {
    let freshness = Freshness {
        state: IndexState::Current,
        indexed_revision: Some("rev-1".into()),
        graph_fresh: Some(true),
    };
    let record = CallRecord {
        evidence: Evidence {
            stale_paths: Some(0),
            truncated: false,
        },
        ..CallRecord::default()
    };
    let result = render(&record, Some(&freshness));
    assert_eq!(texts(&result), ["answer"]);
    let meta = &result["_meta"]["semctlFreshness"];
    assert_eq!(meta["state"], "current");
    assert_eq!(meta["indexedRevision"], "rev-1");
    assert_eq!(meta["stalePaths"], 0);
    assert_eq!(meta["complete"], true);
}

#[test]
fn a_failed_sync_a_lagging_graph_or_stale_paths_make_the_result_incomplete() {
    let failed = Freshness {
        state: IndexState::SyncFailed,
        indexed_revision: None,
        graph_fresh: None,
    };
    let result = render(&CallRecord::default(), Some(&failed));
    assert!(texts(&result)[1].contains("the last sync FAILED"));
    assert_eq!(result["_meta"]["semctlFreshness"]["complete"], false);

    let lagging = Freshness {
        state: IndexState::Current,
        indexed_revision: None,
        graph_fresh: Some(false),
    };
    let result = render(&CallRecord::default(), Some(&lagging));
    assert!(texts(&result)[1].contains("code graph lags"));

    let stale = CallRecord {
        evidence: Evidence {
            stale_paths: Some(2),
            truncated: false,
        },
        ..CallRecord::default()
    };
    let result = render(&stale, None);
    assert_eq!(result["_meta"]["semctlFreshness"]["stalePaths"], 2);
    assert_eq!(result["_meta"]["semctlFreshness"]["complete"], false);
}

#[test]
fn an_error_result_passes_unchanged() {
    let error = CallToolResult::error(vec![Content::text("failed")]);
    let record = CallRecord {
        ignored: vec![IgnoredArgument {
            argument: "mode",
            value: "x".into(),
            valid: vec!["Exact"],
        }],
        ..CallRecord::default()
    };
    let result = serde_json::to_value(finish(error, &record, &[], Some("next: x"), None)).unwrap();
    assert_eq!(texts(&result), ["failed"]);
    assert!(result.get("_meta").is_none());
}
