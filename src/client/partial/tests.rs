use reqwest::header::{HeaderMap, HeaderValue};

use super::{MAX_RECORDED, PartialAnswer, PartialAnswers, observe};
use crate::sync::SyncProgress;

fn partial_headers(reason: &str, repair: &'static str) -> HeaderMap {
    let mut map = HeaderMap::new();
    map.insert("X-Semctx-Graph-State", HeaderValue::from_static("partial"));
    map.insert(
        "X-Semctx-Graph-Invalidation",
        HeaderValue::from_str(reason).expect("a valid header value"),
    );
    map.insert("X-Semctx-Graph-Repair", HeaderValue::from_static(repair));
    map
}

fn fallback_headers(progress: &'static str) -> HeaderMap {
    let mut map = HeaderMap::new();
    map.insert("X-Semctx-Copy", HeaderValue::from_static("copy-1"));
    map.insert(
        "X-Semctx-Copy-Fallback",
        HeaderValue::from_static("checkout-indexing"),
    );
    map.insert(
        "X-Semctx-Checkout-Progress",
        HeaderValue::from_static(progress),
    );
    map
}

fn texts(record: &PartialAnswers) -> Vec<String> {
    record.answers().iter().map(ToString::to_string).collect()
}

#[test]
fn a_record_keeps_each_distinct_answer_once_in_arrival_order() {
    let record = PartialAnswers::default();
    let clone = record.clone();

    for (reason, repair) in [
        ("flow-truncated", "none"),
        ("providers-loading", "pending"),
        ("flow-truncated", "none"),
    ] {
        observe("GET", "/g", &partial_headers(reason, repair), Some(&clone));
    }
    observe("GET", "/g", &HeaderMap::new(), Some(&clone));

    assert_eq!(
        texts(&record),
        vec![
            "the graph answer is partial (flow-truncated); a retry returns the same result",
            "the graph answer is partial (providers-loading); the server still builds the \
             missing part, so a later call can return more",
        ],
        "a clone adds to the same record, and a complete answer adds nothing"
    );
}

#[test]
fn a_record_keeps_a_bounded_number_of_answers() {
    let record = PartialAnswers::default();

    for n in 0..=MAX_RECORDED {
        observe(
            "GET",
            "/g",
            &partial_headers(&format!("reason-{n}"), "none"),
            Some(&record),
        );
    }

    let texts = texts(&record);
    assert_eq!(texts.len(), MAX_RECORDED);
    assert!(texts[0].contains("(reason-0)"), "{texts:?}");
}

#[test]
fn a_call_records_one_note_for_its_answers_from_another_copy() {
    let record = PartialAnswers::default();

    observe("GET", "/a", &fallback_headers("12/40 files"), Some(&record));
    observe("GET", "/b", &fallback_headers("13/40 files"), Some(&record));

    assert_eq!(
        texts(&record),
        vec![
            "the copy of this checkout is still indexing (13/40 files indexed on the server), \
             so the answer comes from the published copy copy-1"
        ]
    );
}

#[test]
fn one_answer_can_be_partial_and_come_from_another_copy() {
    let record = PartialAnswers::default();
    let mut map = partial_headers("graph-loading", "pending");
    map.extend(fallback_headers("1/2 files"));

    observe("GET", "/g", &map, Some(&record));

    let answers = record.answers();
    assert_eq!(answers.len(), 2);
    assert!(matches!(answers[0], PartialAnswer::Graph(_)));
    assert!(answers[1].needs_local_sync());
}

#[test]
fn local_sync_progress_goes_only_to_the_answer_from_another_copy() {
    let record = PartialAnswers::default();
    let mut map = partial_headers("graph-loading", "pending");
    map.extend(fallback_headers("1/2 files"));
    observe("GET", "/g", &map, Some(&record));
    let progress = SyncProgress::Uploading {
        uploaded_files: 1,
        total_files: 4,
    };

    let mut answers = record.take();
    let graph = answers[0].to_string();
    for answer in &mut answers {
        answer.set_local_sync(&progress);
    }

    assert_eq!(answers[0].to_string(), graph);
    assert_eq!(
        answers[1].to_string(),
        "the copy of this checkout is still indexing (1/2 files indexed on the server; local \
         sync: uploading 1/4 files), so the answer comes from the published copy copy-1"
    );
}
