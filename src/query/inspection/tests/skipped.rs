//! Skipped files (build output) against today's server and #214.

use super::*;

const TREE: &str = r#"[{"name":"src","path":"src","isDirectory":true,"children":[{"name":"nested","path":"src/nested","isDirectory":true,"children":[{"name":"```","path":"src/nested/```","isDirectory":false}]},{"name":"sibling.rs","path":"src/sibling.rs","isDirectory":false}]},{"name":"root.rs","path":"root.rs","isDirectory":false}]"#;

async fn tree_with_catalog(rows: &str) -> String {
    let stub = Stub::routes(vec![
        ("GET /v1/codebases/A/files/tree", Reply::ok(TREE)),
        ("GET /v1/codebases/A/files?", Reply::page(rows, 2)),
    ])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("A".to_string());
    crate::query::inspection::file_tree(&client).await.unwrap()
}

#[tokio::test]
async fn file_tree_retains_sibling_and_parent_relationships() {
    // Today's server: no skip fields.
    let text = tree_with_catalog(
        r#"[{"path":"root.rs","size":1,"status":"Embedded"},{"path":"src/sibling.rs","size":1,"status":"Pending"}]"#,
    )
    .await;
    assert_eq!(
        fenced_body(&text),
        "src/\n  nested/\n    ```\n  sibling.rs\nroot.rs\n"
    );
}

#[tokio::test]
async fn file_tree_marks_skipped_build_output() {
    let text = tree_with_catalog(
        r#"[{"path":"root.rs","size":1,"status":"Embedded"},{"path":"src/sibling.rs","size":1,"status":"Skipped","skipReason":"build_output"}]"#,
    )
    .await;
    assert_eq!(
        fenced_body(&text),
        "src/\n  nested/\n    ```\n  sibling.rs (skipped: build output)\nroot.rs\n"
    );
}

#[tokio::test]
async fn list_files_marks_skipped_build_output_and_leaves_todays_rows_plain() {
    let stub = Stub::serve(vec![Reply::page(
        r#"[{"path":"dist/app.js","size":9,"status":"Skipped","skipReason":"build_output"},{"path":"src/lib.rs","size":5,"status":"Embedded"}]"#,
        2,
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
}

async fn fresh_session_status(rows: &str, total: u32) -> String {
    let stub = Stub::serve(vec![Reply::page(rows, total)]).await;
    let client = Client::for_test_server(&stub.url).with_codebase("A".into());
    // A fresh `semctl mcp`: the coordinator has recorded no job yet.
    let status = checkout(None, None);
    sync_status(
        &client,
        Some(&status),
        crate::query::QueryPresentation::Plain,
    )
    .await
    .unwrap()
    .text
}

#[tokio::test]
async fn a_fresh_session_on_a_complete_copy_reports_it_indexed() {
    // Today's server: every row embedded, no skip fields.
    let text = fresh_session_status(
        r#"[{"path":"a.rs","size":1,"status":"Embedded"},{"path":"b.rs","size":1,"status":"Embedded"}]"#,
        2,
    )
    .await;
    assert!(
        text.lines().next().unwrap().contains("**Indexed**"),
        "{text}"
    );
    assert!(
        text.contains("embedded 2; skipped 0; failed 0; pending 0"),
        "{text}"
    );

    // #214: a skipped file is complete, never pending.
    let text = fresh_session_status(
        r#"[{"path":"a.rs","size":1,"status":"Embedded"},{"path":"dist/b.js","size":1,"status":"Skipped","skipReason":"build_output"}]"#,
        2,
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
        r#"[{"path":"a.rs","size":1,"status":"Embedded"},{"path":"b.rs","size":1,"status":"Pending"}]"#,
        2,
    )
    .await;
    assert!(text.lines().next().unwrap().contains("unknown"), "{text}");
    assert!(text.contains("pending 1"), "{text}");
}

#[test]
fn job_counts_settle_skipped_files_and_read_absent_counters_as_zero() {
    let job: crate::client::api::JobStatus = serde_json::from_str(
        r#"{"filesToEmbed":10,"filesToDelete":0,"filesEmbedded":6,"filesSkipped":3,"filesFailed":0,"startedAt":"s"}"#,
    )
    .unwrap();
    let text = render_job("j", &job);
    assert!(
        text.contains("embedded 6; skipped 3; failed 0; pending 1"),
        "{text}"
    );
    let today: crate::client::api::JobStatus = serde_json::from_str(
        r#"{"filesToEmbed":10,"filesToDelete":0,"filesEmbedded":6,"filesFailed":0,"startedAt":"s"}"#,
    )
    .unwrap();
    assert!(render_job("j", &today).contains("skipped 0; failed 0; pending 4"));
}
