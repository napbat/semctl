use reqwest::header::{HeaderMap, HeaderValue};

use super::CopyFallback;
use crate::sync::SyncProgress;

const COPY: &str = "0199a2b3-0000-7000-8000-000000000001";

fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        map.insert(*name, HeaderValue::from_static(value));
    }
    map
}

fn fallback(pairs: &[(&'static str, &'static str)]) -> CopyFallback {
    CopyFallback::from_headers(&headers(pairs)).expect("the answer names a fallback")
}

#[test]
fn an_answer_from_the_copy_of_the_checkout_has_no_note() {
    assert_eq!(
        CopyFallback::from_headers(&headers(&[("X-Semctx-Copy", COPY)])),
        None
    );
    assert_eq!(
        CopyFallback::from_headers(&headers(&[("X-Semctx-Result-Unindexed", "0")])),
        None
    );
}

#[test]
fn a_fallback_names_the_server_progress_and_the_copy_that_answered() {
    let note = fallback(&[
        ("X-Semctx-Copy", COPY),
        ("X-Semctx-Copy-Fallback", "checkout-indexing"),
        ("X-Semctx-Checkout-Progress", "12/40 files"),
    ]);

    assert_eq!(
        note.to_string(),
        format!(
            "the copy of this checkout is still indexing (12/40 files indexed on the server), \
             so the answer comes from the published copy {COPY}"
        )
    );
}

#[test]
fn a_fallback_adds_the_local_sync_progress() {
    let mut note = fallback(&[
        ("X-Semctx-Copy", COPY),
        ("X-Semctx-Copy-Fallback", " Checkout-Indexing "),
        ("X-Semctx-Checkout-Progress", "12/40 files"),
    ]);
    note.set_local_sync(&SyncProgress::Uploading {
        uploaded_files: 3,
        total_files: 10,
    });

    assert_eq!(
        note.to_string(),
        format!(
            "the copy of this checkout is still indexing (12/40 files indexed on the server; \
             local sync: uploading 3/10 files), so the answer comes from the published copy \
             {COPY}"
        )
    );
}

#[test]
fn a_fallback_without_progress_or_copy_still_explains_the_answer() {
    let note = fallback(&[("X-Semctx-Copy-Fallback", "checkout-indexing")]);

    assert_eq!(
        note.to_string(),
        "the copy of this checkout is still indexing, so the answer comes from the published copy"
    );
}

#[test]
fn an_unknown_fallback_value_is_reported_as_it_is() {
    let note = fallback(&[
        ("X-Semctx-Copy", COPY),
        ("X-Semctx-Copy-Fallback", "copy-retired"),
    ]);

    assert_eq!(
        note.to_string(),
        format!(
            "the copy of this checkout did not answer (copy-retired), so the answer comes from \
             the published copy {COPY}"
        )
    );
}

#[test]
fn an_empty_search_of_a_checkout_still_indexing_says_why() {
    let note = fallback(&[
        ("X-Semctx-Copy-Fallback", "checkout-indexing"),
        ("X-Semctx-Checkout-Progress", "0/3087 files"),
        ("X-Semctx-Result-Unindexed", "1"),
    ]);

    assert_eq!(
        note.to_string(),
        "the copy of this checkout is still indexing (0/3087 files indexed on the server), and \
         no published copy can answer yet, so the search left it out; search again when the \
         index is ready"
    );
}

#[test]
fn a_search_that_left_out_codebases_counts_them() {
    for (count, expected) in [
        (
            "1",
            "the search left out 1 codebase that has no published index yet",
        ),
        (
            "3",
            "the search left out 3 codebases that have no published index yet",
        ),
    ] {
        let note = fallback(&[("X-Semctx-Result-Unindexed", count)]);
        assert!(!note.is_fallback());
        assert_eq!(note.to_string(), expected);
    }
}

#[test]
fn a_later_answer_updates_the_note_and_keeps_the_first_copy() {
    let mut note = fallback(&[
        ("X-Semctx-Copy", COPY),
        ("X-Semctx-Copy-Fallback", "checkout-indexing"),
        ("X-Semctx-Checkout-Progress", "12/40 files"),
    ]);
    note.merge(fallback(&[
        ("X-Semctx-Copy-Fallback", "checkout-indexing"),
        ("X-Semctx-Checkout-Progress", "13/40 files"),
    ]));

    assert_eq!(
        note.to_string(),
        format!(
            "the copy of this checkout is still indexing (13/40 files indexed on the server), \
             so the answer comes from the published copy {COPY}"
        )
    );
}
