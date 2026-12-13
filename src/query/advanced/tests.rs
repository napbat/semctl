use super::{
    SymbolSearchOptions, current_context, describe_copies, read_source, search_symbols,
    verified_local_window,
};
use crate::client::Client;
use crate::client::stub::{Reply, Stub};
use crate::query::QueryPresentation;
use crate::query::render::{markdown_cell, render_fenced, render_outline, source_language_hint};

async fn read_with_catalog_row(row: &str) -> String {
    let content = serde_json::json!({
        "path": "dist/app.js", "contentHash": "h", "content": "x=1\n",
        "encoding": "utf-8", "isBinary": false, "size": 4,
        "byteStart": 0, "byteEnd": 4, "truncated": false
    });
    let stub = Stub::serve(vec![
        Reply::ok(&content.to_string()),
        Reply::page(&format!("[{row}]"), 1),
    ])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("A".into());
    read_source(
        &client,
        "dist/app.js",
        None,
        None,
        None,
        QueryPresentation::Plain,
    )
    .await
    .unwrap()
    .text
}

#[tokio::test]
async fn a_skipped_file_reads_with_a_note_that_it_has_no_symbols() {
    let text = read_with_catalog_row(
        r#"{"path":"dist/app.js","size":4,"status":"Skipped","skipReason":"build_output"}"#,
    )
    .await;
    assert!(text.contains("x=1"), "{text}");
    assert!(text.contains("skipped: build output"), "{text}");
    assert!(text.contains("no symbols and no chunks"), "{text}");
    // Today's server: no skip fields, no note.
    let text =
        read_with_catalog_row(r#"{"path":"dist/app.js","size":4,"status":"Embedded"}"#).await;
    assert!(text.contains("x=1"), "{text}");
    assert!(!text.contains("skipped"), "{text}");
}

#[tokio::test]
async fn symbol_search_inspector_preserves_native_results_and_uses_one_request() {
    let query = "  run \"quoted\"\n雪  ";
    let options = SymbolSearchOptions {
        query,
        mode: "exact",
        kinds: &[],
        path_prefix: None,
        project: None,
        language: None,
        limit: 50,
    };
    for count in [0, 1, 33] {
        // `run` follows an emoji on line 8: character column 12 is UTF-16
        // column 13.
        let hit = serde_json::json!({
            "codebaseId": "A", "path": "src/lib.rs",
            "nameRange": {"start": {"line": 8, "column": 12, "columnUtf16": 13, "byte": 47},
                          "end": {"line": 8, "column": 15, "columnUtf16": 16, "byte": 50}},
            "range": {"start": {"line": 8, "column": 1, "columnUtf16": 1, "byte": 36},
                      "end": {"line": 10, "column": 1, "columnUtf16": 1, "byte": 60}},
            "name": "run", "qualifiedName": "crate::run",
            "kind": "function", "project": "app", "language": "rust", "score": 7
        });
        let body = serde_json::Value::Array(vec![hit; count]).to_string();
        let mut outputs = Vec::new();
        for presentation in [QueryPresentation::Plain, QueryPresentation::Inspector] {
            let stub = Stub::serve(vec![Reply::ok(&body)]).await;
            let client = Client::for_test_server(&stub.url).with_codebase("A".into());
            let output = search_symbols(&client, &options, presentation)
                .await
                .unwrap();
            if presentation == QueryPresentation::Inspector && count == 1 {
                let display = output.display.as_ref().unwrap();
                assert_eq!(display["kind"], "batch");
                assert_eq!(display["symbols"][0]["symbol"], query);
                assert_eq!(display["symbols"][0]["hits"][0]["score"], 7.0);
                assert_eq!(display["symbols"][0]["hits"][0]["project"], "app");
                let name = &display["symbols"][0]["hits"][0]["nameRange"]["start"];
                assert_eq!(name["column"], 12);
                assert_eq!(name["columnUtf16"], 13);
            } else {
                assert!(output.display.is_none());
            }
            if count > 0 {
                assert!(
                    output.text.starts_with("src/lib.rs:8:12  crate::run"),
                    "{}",
                    output.text
                );
            }
            assert_eq!(stub.requests(), 1);
            assert_eq!(
                stub.request_lines(),
                [format!(
                    "GET /v1/codebases/A/graph/symbols?query={}&mode=exact&limit=50 HTTP/1.1",
                    crate::query::urlencode(query)
                )]
            );
            outputs.push(output.text);
        }
        assert_eq!(outputs[0], outputs[1]);
    }
}

const COPIES: &str = r#"[
    {"id":"canonical","sourceId":"vcs-source","isCanonical":true,"revision":"canonical-rev","files":99},
    {"id":"selected","sourceId":"checkout-2","isCanonical":false,"revision":"selected-rev","files":42},
    {"id":"older","sourceId":"checkout-20","isCanonical":false,"revision":"older-rev","files":17},
    {"id":"case-distinct","sourceId":"CHECKOUT-2","isCanonical":false,"revision":null,"files":3}
]"#;

#[test]
fn source_hints_delegate_suffix_aliases_and_reject_unsafe_fence_tokens() {
    for (path, language) in [
        ("source.rs", "rs"),
        ("source.RS", "rs"),
        ("source.C", "cpp"),
        ("source.c", "c"),
        ("source.h", "h"),
        ("source.S", "s"),
        ("source.ps1", "ps1"),
        ("CMakeLists.txt", "cmake"),
        ("Makefile", "makefile"),
        ("Dockerfile", "dockerfile"),
        ("Dockerfile.custom", "custom"),
        ("source.unknown", "unknown"),
        ("source.mermaid", "text"),
        ("source.MERMAID", "text"),
        ("source.svg", "xml"),
        ("source.rs\n```", "text"),
        ("README", "text"),
    ] {
        let mut text = String::new();
        render_fenced(&mut text, "body", source_language_hint(path));
        assert!(text.starts_with(&format!("```{language}\n")));
        let outline = serde_json::from_value(serde_json::json!({
            "path": path,
            "entries": [{
                "chunkId": "one",
                "nameRange": {"start": {"line": 2, "column": 4, "columnUtf16": 4, "byte": 9},
                              "end": {"line": 2, "column": 7, "columnUtf16": 7, "byte": 12}},
                "range": {"start": {"line": 2, "column": 1, "columnUtf16": 1, "byte": 6},
                          "end": {"line": 4, "column": 1, "columnUtf16": 1, "byte": 30}},
                "kind": "function", "body": "\r\n    ```\r\n"
            }]
        }))
        .unwrap();
        let text = render_outline(&outline);
        assert!(text.contains(&format!("\n````{language}\n\r\n    ```\r\n````\n")));
    }
    for invalid in [None, Some(""), Some("rust\n```")] {
        let mut text = String::new();
        render_fenced(&mut text, "body", invalid);
        assert!(text.starts_with("```text\n"));
    }
}

#[tokio::test]
async fn source_results_keep_full_bodies_and_place_bounds_before_provenance() {
    let source = format!("\r\n    ```\r\n{}", "    source line\r\n".repeat(3_000));
    for (path, binary, language) in [
        ("remote/source.rs", false, "rs"),
        ("remote/source.unknown", false, "unknown"),
        ("remote/source.mermaid", false, "text"),
        ("remote/source.svg", false, "xml"),
        ("remote/source.rs", true, "text"),
    ] {
        let body = if binary { "YmluYXJ5AA==" } else { &source };
        let end = body.len() + 20;
        let response = serde_json::json!({
            "path": path, "contentHash": "pinned-hash", "content": body,
            "encoding": if binary { "base64" } else { "utf-8" },
            "isBinary": binary, "size": end + 100,
            "byteStart": 20, "byteEnd": end, "lineStart": 4, "lineEnd": 8,
            "truncated": true
        });
        let stub = Stub::serve(vec![Reply::ok(&response.to_string())]).await;
        let client = Client::for_test_server(&stub.url).with_codebase("A".into());
        let output = read_source(
            &client,
            path,
            Some("pinned-hash"),
            Some((20, u64::try_from(end).unwrap())),
            None,
            crate::query::QueryPresentation::Inspector,
        )
        .await
        .unwrap();
        if binary {
            let display = output.display.as_ref().unwrap();
            assert_eq!(display["text"], body);
            assert_eq!(display["sourceOrigin"], "content-plane");
            assert_eq!(display["binary"], true);
            assert_eq!(display["encoding"], "base64");
        } else {
            assert!(
                output.display.is_none(),
                "oversized source display is omitted, not truncated"
            );
        }
        let text = output.text;
        let heading = text.lines().next().unwrap();
        assert!(heading.contains(path));
        assert!(heading.contains(&format!("20-{end} of {}", end + 100)));
        assert!(heading.contains("lines 4-8"));
        assert!(heading.contains("content-plane"));
        assert!(heading.contains("truncated"));
        let fence = if binary { "```" } else { "````" };
        let separator = if body.ends_with('\n') { "" } else { "\n" };
        assert!(text.contains(&format!("{fence}{language}\n{body}{separator}{fence}\n")));
        let body_end = text.find(body).unwrap() + body.len();
        assert!(text[body_end..].contains("pinned-hash"));
        assert!(text[body_end..].contains("Codebase: `A`"));
        // The content read, then the catalog lookup of its skip note.
        assert_eq!(stub.requests(), 2);
        assert!(
            stub.request_lines()[0]
                .contains(&format!("revision=pinned-hash&byteStart=20&byteEnd={end}"))
        );
    }
}

#[test]
fn verified_local_windows_require_matching_content_identity_and_preserve_bytes() {
    let root = tempfile::tempdir().unwrap();
    let source = "prefix\r\n    exact source\t\r\nsuffix";
    std::fs::write(root.path().join("source.rs"), source).unwrap();
    let mut content: crate::client::api::FileContent = serde_json::from_value(serde_json::json!({
        "path": "source.rs", "contentHash": blake3::hash(source.as_bytes()).to_hex().to_string(),
        "content": "server body", "encoding": "utf-8", "isBinary": false,
        "size": source.len(), "byteStart": 6, "byteEnd": source.len() - 6,
        "truncated": false
    }))
    .unwrap();
    assert_eq!(
        verified_local_window(root.path(), "source.rs", &content).as_deref(),
        Some("\r\n    exact source\t\r\n"),
    );
    content.content_hash = "different-revision".into();
    assert!(verified_local_window(root.path(), "source.rs", &content).is_none());
}

#[tokio::test]
async fn indexed_copies_keep_distinct_identities_and_match_the_exact_checkout_source() {
    let stub = Stub::serve(vec![Reply::ok(COPIES)]).await;
    let client = Client::for_test_server(&stub.url);
    let text = describe_copies(&client, "A", Some("checkout-2")).await;

    for (id, source, canonical, checkout, revision, files) in [
        (
            "canonical",
            "vcs-source",
            true,
            "other",
            "canonical-rev",
            99,
        ),
        (
            "selected",
            "checkout-2",
            false,
            "current",
            "selected-rev",
            42,
        ),
        ("older", "checkout-20", false, "other", "older-rev", 17),
        ("case-distinct", "CHECKOUT-2", false, "other", "-", 3),
    ] {
        let row = text
            .lines()
            .find(|line| line.contains(&markdown_cell(id)))
            .unwrap();
        assert!(row.contains(&markdown_cell(source)), "{row}");
        assert!(
            row.contains(&format!("| {canonical} | {checkout} |")),
            "{row}"
        );
        assert!(row.contains(&markdown_cell(revision)), "{row}");
        assert!(row.ends_with(&format!("| {files} |")), "{row}");
    }
    assert_eq!(stub.requests(), 1);
    assert_eq!(
        stub.request_lines(),
        ["GET /v1/codebases/A/versions HTTP/1.1"]
    );
}

#[tokio::test]
async fn indexed_copy_cells_cannot_create_columns_or_select_a_missing_checkout() {
    let id = "copy\\|`id`\n# not a heading";
    let source = "(none)";
    let revision = "rev|```";
    let data = serde_json::json!([{
        "id": id,
        "sourceId": source,
        "isCanonical": true,
        "revision": revision,
        "files": 5
    }]);
    let stub = Stub::serve(vec![Reply::ok(&data.to_string())]).await;
    let client = Client::for_test_server(&stub.url);
    let text = describe_copies(&client, "A", None).await;

    let row = text
        .lines()
        .find(|line| line.contains(&markdown_cell(id)))
        .unwrap();
    assert!(row.contains(&markdown_cell(source)));
    assert!(row.contains(&markdown_cell(revision)));
    assert!(row.contains("| true | unknown |"));
    assert!(!text.contains("\n# not a heading"));
    assert_eq!(stub.requests(), 1);
}

#[tokio::test]
async fn indexed_copy_failures_keep_native_details_without_opening_markdown_blocks() {
    let message = "native\n# message with | and ```";
    let stub = Stub::serve(vec![Reply::Answer {
        status: "400 Bad Request",
        headers: Vec::new(),
        body: serde_json::json!({
            "success": false,
            "errors": [{"code": "CopyUnavailable", "message": message}]
        })
        .to_string(),
    }])
    .await;
    let client = Client::for_test_server(&stub.url);
    let text = describe_copies(&client, "A", Some("checkout")).await;

    assert!(text.contains("CopyUnavailable"), "{text}");
    assert!(text.contains("native\\n# message with | and ```"), "{text}");
    assert!(!text.contains("\n# message"));
    assert_eq!(stub.requests(), 1);
}

async fn context_with_stats(stats: &str) -> String {
    let stub = Stub::routes(vec![
        ("GET /v1/codebases/A/stats", Reply::ok(stats)),
        ("GET /v1/codebases/A/versions", Reply::ok(COPIES)),
        (
            "GET /v1/codebases/A",
            Reply::ok(r#"{"id":"A","slug":"a","remoteUrl":null,"graphFresh":true}"#),
        ),
    ])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("A".into());
    current_context(&client, false, None, None).await
}

#[tokio::test]
async fn context_counts_skipped_files_as_complete_and_reads_their_absence_as_zero() {
    let text = context_with_stats(
        r#"{"embeddedFiles":7,"skippedFiles":2,"failedFiles":0,"pendingFiles":1}"#,
    )
    .await;
    assert!(
        text.contains("| files | `embedded 7; skipped 2; failed 0; pending 1` |"),
        "{text}"
    );
    let text = context_with_stats(r#"{"embeddedFiles":9,"failedFiles":0,"pendingFiles":0}"#).await;
    assert!(
        text.contains("| files | `embedded 9; skipped 0; failed 0; pending 0` |"),
        "{text}"
    );
}

#[tokio::test]
async fn context_reports_copies_without_waiting_for_a_loading_summary() {
    let stub = Stub::serve(vec![Reply::loading("5"), Reply::ok(COPIES)]).await;
    let client = Client::for_test_server(&stub.url).with_codebase("A".into());
    let text = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        current_context(&client, false, None, None),
    )
    .await
    .expect("this status probe does not wait for the restore");

    assert!(text.contains("GraphLoading"), "{text}");
    for id in ["canonical", "selected", "older", "case-distinct"] {
        assert!(text.contains(&markdown_cell(id)), "{text}");
    }
    assert_eq!(stub.requests(), 2);
    assert_eq!(
        stub.request_lines(),
        [
            "GET /v1/codebases/A HTTP/1.1",
            "GET /v1/codebases/A/versions HTTP/1.1"
        ]
    );
}
