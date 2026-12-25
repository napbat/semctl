//! The result renderer: notes, footers, and structured metadata.

use rmcp::model::{CallToolResult, Content};
use serde_json::Value;

use super::finish;
use crate::mcp::budget::CallRecord;
use crate::mcp::freshness::{Freshness, IndexState};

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
    serde_json::to_value(finish(result, record, &[], freshness)).unwrap()
}

#[test]
fn a_current_index_adds_metadata_but_no_footer() {
    let freshness = Freshness {
        state: IndexState::Current,
        indexed_revision: Some("rev-1".into()),
        graph_fresh: Some(true),
    };
    let result = render(&CallRecord::default(), Some(&freshness));
    assert_eq!(texts(&result), ["answer"]);
    let meta = &result["_meta"]["semctlFreshness"];
    assert_eq!(meta["state"], "current");
    assert_eq!(meta["indexedRevision"], "rev-1");
    assert_eq!(meta["complete"], true);
}

#[test]
fn a_failed_sync_a_lagging_graph_or_truncation_makes_the_result_incomplete() {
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
    assert_eq!(result["_meta"]["semctlFreshness"]["complete"], false);

    let truncated = CallRecord {
        truncated: true,
        ..CallRecord::default()
    };
    let result = render(&truncated, None);
    assert_eq!(result["_meta"]["semctlFreshness"]["complete"], false);
}

#[test]
fn partial_answers_replace_complete_marker_and_add_warning_note() {
    use reqwest::header::{HeaderMap, HeaderValue};

    use crate::client::PartialAnswer;

    let mut headers = HeaderMap::new();
    headers.insert("X-Semctx-Graph-State", HeaderValue::from_static("partial"));
    headers.insert(
        "X-Semctx-Graph-Invalidation",
        HeaderValue::from_static("providers-loading"),
    );
    let partial = PartialAnswer::from_test_headers(&headers);
    let result = CallToolResult::success(vec![Content::text("## Foo — 1 (complete)\n")]);
    let rendered =
        serde_json::to_value(finish(result, &CallRecord::default(), &partial, None)).unwrap();
    let lines = texts(&rendered);
    assert_eq!(lines[0], "## Foo — 1 (partial graph)\n");
    assert!(lines[1].contains("providers-loading"), "{lines:?}");
    assert_eq!(rendered["_meta"]["semctlFreshness"]["complete"], false);
}

#[test]
fn an_error_result_passes_unchanged() {
    let error = CallToolResult::error(vec![Content::text("failed")]);
    let record = CallRecord {
        truncated: true,
        ..CallRecord::default()
    };
    let result = serde_json::to_value(finish(error, &record, &[], None)).unwrap();
    assert_eq!(texts(&result), ["failed"]);
    assert!(result.get("_meta").is_none());
}
