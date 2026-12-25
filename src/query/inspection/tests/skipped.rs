//! Skipped files (build output), the pages of `list_files`, and the catalog
//! totals of `sync_status`.

use super::*;

async fn tree(sibling: &str) -> (String, usize) {
    let tree = format!(
        r#"[{{"name":"src","path":"src","isDirectory":true,"children":[{{"name":"nested","path":"src/nested","isDirectory":true,"children":[{{"name":"```","path":"src/nested/```","isDirectory":false}}]}},{sibling}]}},{{"name":"root.rs","path":"root.rs","isDirectory":false}}]"#
    );
    let stub = Stub::serve(vec![Reply::ok(&tree)]).await;
    let client = Client::for_test_server(&stub.url).with_codebase("A".to_string());
    let text = crate::query::inspection::file_tree(&client).await.unwrap();
    (text, stub.requests())
}

#[tokio::test]
async fn file_tree_retains_sibling_and_parent_relationships() {
    // Today's server: no status or skip reason on tree nodes.
    let (text, requests) =
        tree(r#"{"name":"sibling.rs","path":"src/sibling.rs","isDirectory":false}"#).await;
    assert_eq!(
        fenced_body(&text),
        "src/\n  nested/\n    ```\n  sibling.rs\nroot.rs\n"
    );
    assert_eq!(requests, 1);
}

#[tokio::test]
async fn file_tree_marks_skipped_build_output() {
    let (text, requests) = tree(
        r#"{"name":"sibling.rs","path":"src/sibling.rs","isDirectory":false,"status":"Skipped","skipReason":"build_output"}"#,
    )
    .await;
    assert_eq!(
        fenced_body(&text),
        "src/\n  nested/\n    ```\n  sibling.rs (skipped: build output)\nroot.rs\n"
    );
    assert_eq!(requests, 1);
}

#[tokio::test]
async fn list_files_marks_skipped_build_output() {
    let stub = Stub::serve(vec![Reply::cursor_page(
        r#"[{"path":"dist/app.js","size":9,"status":"Skipped","skipReason":"build_output"},{"path":"src/lib.rs","size":5,"status":"Embedded"}]"#,
        Some(2),
        None,
    )])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("A".to_string());
    let text = crate::query::inspection::list_files(&client, None, None, None)
        .await
        .unwrap();
    assert!(
        text.contains("| `dist/app.js` (skipped: build output) | 9 |"),
        "{text}"
    );
    assert!(text.contains("| `src/lib.rs` | 5 |"), "{text}");
    assert!(text.contains("(2 of 2 files)"), "{text}");
}

#[tokio::test]
async fn a_filtered_listing_is_one_request_and_names_the_next_page() {
    let stub = Stub::serve(vec![
        Reply::cursor_page(
            r#"[{"path":"src/a b.rs","size":5,"status":"Embedded"}]"#,
            Some(20_000),
            Some("src/a b.rs"),
        ),
        Reply::cursor_page("[]", None, None),
    ])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("A".to_string());
    let list = async |after| {
        crate::query::inspection::list_files(&client, Some("SRC/"), after, Some(1))
            .await
            .unwrap()
    };

    let text = list(None).await;
    assert!(
        text.ends_with(
            "(1 of 20000 files match `SRC/`; more follow: pass after=`src/a b.rs` for the next 1)\n"
        ),
        "{text}"
    );
    assert_eq!(
        list(Some("src/a b.rs")).await,
        "(no indexed files after `src/a b.rs` match `SRC/`)"
    );
    let lines = stub.request_lines();
    assert_eq!(lines.len(), 2, "one request for each page: {lines:?}");
    assert!(
        lines[0].starts_with("GET /v1/codebases/A/files?pageSize=1&path=SRC%2F "),
        "{lines:?}"
    );
    assert!(
        lines[1].contains("&path=SRC%2F&cursor=src%2Fa%20b.rs "),
        "{lines:?}"
    );
}

async fn fresh_session_status(totals: &str) -> String {
    let stub = Stub::serve(vec![Reply::ok(totals)]).await;
    let client = Client::for_test_server(&stub.url).with_codebase("A".into());
    // A fresh `semctl mcp`: the coordinator has recorded no job yet.
    let status = checkout(None, None);
    let text = sync_status(
        &client,
        Some(&status),
        crate::query::QueryPresentation::Plain,
    )
    .await
    .unwrap()
    .text;
    assert_eq!(stub.requests(), 1, "the totals are one aggregate");
    text
}

#[tokio::test]
async fn a_fresh_session_on_a_complete_copy_reports_it_indexed() {
    let text = fresh_session_status(
        r#"{"embeddedFiles":20000,"skippedFiles":0,"failedFiles":0,"pendingFiles":0,"indexedBytes":2048}"#,
    )
    .await;
    assert!(text.contains("20000 files; 2.0 KiB (2048 bytes)"), "{text}");
    assert!(
        text.lines().next().unwrap().contains("**Indexed**"),
        "{text}"
    );
    assert!(
        text.contains("embedded 20000; skipped 0; failed 0; pending 0"),
        "{text}"
    );

    // A skipped file is complete, never pending.
    let text = fresh_session_status(
        r#"{"embeddedFiles":1,"skippedFiles":1,"failedFiles":0,"pendingFiles":0,"indexedBytes":2}"#,
    )
    .await;
    assert!(
        text.lines().next().unwrap().contains("**Indexed**"),
        "{text}"
    );
    assert!(
        text.contains("embedded 1; skipped 1; failed 0; pending 0"),
        "{text}"
    );
    assert!(text.contains("Skipped files are complete"), "{text}");

    // A pending file keeps the state unknown.
    let text = fresh_session_status(
        r#"{"embeddedFiles":1,"skippedFiles":0,"failedFiles":0,"pendingFiles":1,"indexedBytes":2}"#,
    )
    .await;
    assert!(text.lines().next().unwrap().contains("unknown"), "{text}");
    assert!(text.contains("pending 1"), "{text}");
}

#[test]
fn job_counts_settle_skipped_files() {
    let job: crate::client::api::JobStatus = serde_json::from_str(
        r#"{"filesToEmbed":10,"filesToDelete":0,"filesEmbedded":6,"filesDeleted":0,"filesSkipped":3,"filesFailed":0,"startedAt":"s"}"#,
    )
    .unwrap();
    let text = render_job("j", &job);
    assert!(
        text.contains("embedded 6; skipped 3; failed 0; pending 1"),
        "{text}"
    );
}
