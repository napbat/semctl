use super::{SearchOpts, search};
use crate::client::Client;
use crate::client::stub::{Reply, Stub};
use crate::query::QueryPresentation;

/// Two hits that the reranker ordered against their fused order.
const RERANKED: &str = r#"[
    {"domainId":"code","id":"a","score":0.0312,"rerankScore":0.8766,"path":"a.rs",
     "chunk":{"lineStart":1,"lineEnd":2,"byteStart":0,"byteEnd":1},"kind":"block","snippet":"a"},
    {"domainId":"code","id":"b","score":0.0451,"rerankScore":0.4382,"path":"b.rs",
     "chunk":{"lineStart":1,"lineEnd":2,"byteStart":0,"byteEnd":1},"kind":"block","snippet":"b"}
]"#;

const FUSED: &str = r#"[
    {"domainId":"code","id":"a","score":0.0312,"path":"a.rs",
     "chunk":{"lineStart":1,"lineEnd":2,"byteStart":0,"byteEnd":1},"kind":"block","snippet":"a"}
]"#;

/// The text of one search whose answer is `data` with `headers`.
async fn search_text(headers: Vec<(&'static str, &'static str)>, data: &str) -> String {
    let stub = Stub::serve(vec![Reply::Answer {
        status: "200 OK",
        headers,
        body: format!(r#"{{"success":true,"data":{data}}}"#),
    }])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("A".to_string());
    search(
        &client,
        "q",
        8,
        &[],
        &SearchOpts::default(),
        QueryPresentation::Plain,
    )
    .await
    .expect("the search is a success")
    .text
}

#[tokio::test]
async fn a_reranked_search_shows_the_rerank_scores_and_no_status() {
    let text = search_text(
        vec![
            ("X-Semctx-Rerank", "applied"),
            ("X-Semctx-Rerank-Model", "bge-reranker"),
        ],
        RERANKED,
    )
    .await;

    assert!(
        text.contains("Score: 0.877 (rerank; fused 0.031)"),
        "{text}"
    );
    assert!(
        text.contains("Score: 0.438 (rerank; fused 0.045)"),
        "{text}"
    );
    assert!(text.contains("| 1\u{a0}▰▰▰▰▰ |"), "{text}");
    assert!(text.contains("| 2\u{a0}▰▰▰▱▱ |"), "{text}");
    assert!(!text.contains("note:"), "{text}");
}

#[tokio::test]
async fn a_search_without_a_rerank_says_so_in_one_line() {
    for (status, reason, line) in [
        (
            "none",
            Some("no reranker configured"),
            "note: the search skipped the rerank (no reranker configured); the hits are in \
             their fused order, not reranked.",
        ),
        (
            "degraded",
            Some("timeout"),
            "note: the reranker failed (timeout); the hits are in their fused order, not \
             reranked.",
        ),
        (
            "degraded",
            None,
            "note: the reranker failed (no reason given); the hits are in their fused order, \
             not reranked.",
        ),
    ] {
        let mut headers = vec![("X-Semctx-Rerank", status)];
        if let Some(reason) = reason {
            headers.push(("X-Semctx-Rerank-Reason", reason));
        }
        let text = search_text(headers, FUSED).await;

        assert_eq!(text.lines().next(), Some(line), "{text}");
        assert_eq!(text.matches("note:").count(), 1, "{text}");
        assert!(text.contains("Score: 0.031\n"), "{text}");
    }
}

#[tokio::test]
async fn a_search_that_reports_no_rerank_stage_has_no_status() {
    let text = search_text(Vec::new(), FUSED).await;

    assert!(!text.contains("note:"), "{text}");
    assert!(text.contains("Score: 0.031\n"), "{text}");
}
