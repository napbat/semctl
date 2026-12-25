//! Structural results retain source bytes and relationships in Markdown hosts.

use crate::client::Client;
use crate::client::stub::{Reply, Stub};
use crate::query::render::{markdown_cell, render_fenced, render_outline, render_projects};

fn fenced_body(text: &str) -> &str {
    let (opener, rest) = text.split_once('\n').expect("a fenced block has an opener");
    let fence = &opener[..opener.bytes().take_while(|byte| *byte == b'`').count()];
    assert!(fence.len() >= 3);
    let body = rest
        .strip_suffix(&format!("{fence}\n"))
        .expect("the matching closer terminates the block");
    assert!(
        !body.lines().any(|line| {
            let line = line.trim();
            line.len() >= fence.len() && line.bytes().all(|byte| byte == b'`')
        }),
        "body delimiters cannot terminate the block early"
    );
    body
}

fn first_fenced_block(text: &str) -> &str {
    let mut start = 0;
    for opener in text.split_inclusive('\n') {
        let fence_len = opener.bytes().take_while(|byte| *byte == b'`').count();
        if fence_len >= 3 {
            let fence = &opener[..fence_len];
            let mut end = start + opener.len();
            for line in text[end..].split_inclusive('\n') {
                end += line.len();
                if line.trim_end_matches(['\r', '\n']) == fence {
                    return &text[start..end];
                }
            }
            panic!("missing matching fence closer: {text}");
        }
        start += opener.len();
    }
    panic!("missing fenced block: {text}");
}

#[tokio::test]
async fn batch_results_keep_unmatched_and_multiple_locations_attributed() {
    let at = |line: u32, column: u32| serde_json::json!({"line": line, "column": column, "columnUtf16": column + 1, "byte": 100});
    // A declaration, a reference, and a chunk without columns.
    let results = serde_json::json!([
        {"symbol": "missing|symbol", "hits": []},
        {"symbol": "lookup", "hits": [
            {"domainId": "code", "id": "first", "score": 0.0, "path": "z|source.rs",
             "range": {"start": at(7, 1), "end": at(10, 1)},
             "nameRange": {"start": at(7, 9), "end": at(7, 15)}, "snippet": ""},
            {"domainId": "code", "id": "second", "score": 0.0, "path": "a.rs",
             "range": {"start": at(12, 5), "end": at(12, 11)}, "snippet": ""}
        ]},
        {"symbol": "last", "hits": [
            {"domainId": "code", "id": "third", "score": 0.0, "path": "b.rs",
             "chunk": {"lineStart": 30, "lineEnd": 31, "byteStart": 0, "byteEnd": 9},
             "snippet": ""}
        ]}
    ]);
    for references in [false, true] {
        let stub = Stub::serve(vec![Reply::ok(&results.to_string())]).await;
        let client = Client::for_test_server(&stub.url).with_codebase("A".into());
        let output = super::batch_lookup(
            &client,
            &["missing|symbol".into(), "lookup".into(), "last".into()],
            references,
            crate::query::QueryPresentation::Inspector,
        )
        .await
        .unwrap();
        let display = output.display.as_ref().unwrap();
        assert_eq!(display["symbols"][0]["symbol"], "missing|symbol");
        assert_eq!(display["symbols"][0]["hits"], serde_json::json!([]));
        assert_eq!(
            display["symbols"][1]["hits"][0]["binding"]["state"],
            "not-probed"
        );
        let text = output.text;
        let kind = if references {
            "references"
        } else {
            "definitions"
        };
        let summary = text.lines().next().unwrap();
        assert!(summary.contains("3 symbols"), "{text}");
        assert!(summary.contains(&format!("3 {kind}")), "{text}");
        assert!(summary.contains("1 unmatched"), "{text}");

        let missing = markdown_cell("missing|symbol");
        let missing_row = text.lines().find(|line| line.contains(&missing)).unwrap();
        assert!(missing_row.contains(&format!("No {kind}")), "{text}");
        let mut previous = text.find(&missing).unwrap();
        for (symbol, location) in [
            ("lookup", "z|source.rs:7:9"),
            ("lookup", "a.rs:12:5"),
            ("last", "b.rs:30-31"),
        ] {
            let location = markdown_cell(location);
            let row = text.lines().find(|line| line.contains(&location)).unwrap();
            assert!(row.contains(&markdown_cell(symbol)), "{row}");
            let position = text.find(&location).unwrap();
            assert!(position > previous, "server order must survive: {text}");
            previous = position;
        }
    }
}

#[test]
fn fenced_structures_retain_whitespace_and_embedded_delimiters() {
    for body in [
        "src/\n  child/\n    ```\n  sibling.rs\n",
        "\r\n  fn example() {\r\n    `````\r\n    **literal**\t\r\n  }\r\n",
        "",
        "last line without a newline",
    ] {
        let mut text = String::new();
        render_fenced(&mut text, body, None);
        let rendered_body = fenced_body(&text);
        assert!(rendered_body.starts_with(body), "{text}");
        assert_eq!(
            rendered_body.len() - body.len(),
            usize::from(!body.ends_with('\n')),
            "only the closing-fence separator may be added"
        );
    }
}

#[test]
fn table_values_cannot_add_columns_or_rows() {
    for value in ["left|right", r"left\|right", "|", "``|\n# hidden", r"\\|`"] {
        let cell = markdown_cell(value);
        assert!(!cell.contains(['\n', '\r']));
        for (index, character) in cell.char_indices() {
            if character == '|' {
                let preceding_slashes = cell[..index]
                    .chars()
                    .rev()
                    .take_while(|character| *character == '\\')
                    .count();
                assert_eq!(preceding_slashes, 1, "{cell}");
            }
        }
        assert_eq!(cell.matches('|').count(), value.matches('|').count());
    }
}

#[test]
fn outline_bodies_retain_exact_source_and_explicit_nesting() {
    let source = "\r\n    fn nested() {\r\n      ```\r\n      **literal**\r\n    }\r\n";
    let outline: crate::client::api::FileOutline = serde_json::from_value(serde_json::json!({
        "path": "src/outline.rs",
        "entries": [{
            "chunkId": "nested",
            "nameRange": {"start": {"line": 4, "column": 8, "columnUtf16": 8, "byte": 40},
                          "end": {"line": 4, "column": 14, "columnUtf16": 14, "byte": 46}},
            "range": {"start": {"line": 4, "column": 5, "columnUtf16": 5, "byte": 37},
                      "end": {"line": 9, "column": 1, "columnUtf16": 1, "byte": 90}},
            "kind": "function",
            "qualifiedSymbol": "Outer::nested|name",
            "depth": 2,
            "body": source
        }]
    }))
    .unwrap();

    let text = render_outline(&outline);
    let (summary, body) = text.split_once("\n### ").unwrap();
    assert!(summary.contains("Outer::nested"));
    assert!(summary.contains(&markdown_cell("Outer::nested|name")));
    assert!(summary.lines().any(|line| line.starts_with("| 2 | 4:8 |")));
    assert!(text.contains("### `src/outline.rs:4:8`"), "{text}");
    let (_, block) = body.split_once("\n\n").unwrap();
    assert_eq!(fenced_body(block.strip_suffix('\n').unwrap()), source);
}

#[test]
fn project_fields_remain_attached_to_their_project() {
    let graph: crate::client::api::ProjectGraph = serde_json::from_value(serde_json::json!({
        "groups": [{
            "kind": "workspace",
            "name": "root",
            "root": ".",
            "children": ["one", "two"]
        }],
        "projects": [
            {"kind": "rust", "name": "one|crate", "root": "src/one", "configFile": "src/one/Cargo.toml", "fileCount": 7},
            {"kind": "rust", "name": "two", "root": "src/two", "configFile": null, "fileCount": 3}
        ]
    }))
    .unwrap();
    let text = render_projects(&graph);
    for project in &graph.projects {
        let row = text
            .lines()
            .find(|line| line.contains(&markdown_cell(&project.name)))
            .unwrap();
        assert!(row.contains(&markdown_cell(&project.root)));
        assert!(row.contains(&project.file_count.to_string()));
        if let Some(config) = &project.config_file {
            assert!(row.contains(&markdown_cell(config)));
        }
    }
}

#[tokio::test]
async fn source_windows_keep_original_bytes_and_truncation_identity() {
    let source = "\r\n    **literal**\t\r\n`````\r\n# not a heading\r\n";
    let stub = Stub::serve(vec![Reply::ok(
        &serde_json::json!({
            "path": "remote/source.md",
            "contentHash": "pinned-hash",
            "content": source,
            "encoding": "utf-8",
            "isBinary": false,
            "size": 500,
            "byteStart": 20,
            "byteEnd": 80,
            "truncated": true
        })
        .to_string(),
    )])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("A".to_string());
    let output = crate::query::read_source(
        &client,
        "remote/source.md",
        Some("pinned-hash"),
        Some((20, 80)),
        None,
        crate::query::QueryPresentation::Plain,
    )
    .await
    .unwrap();
    assert!(
        output.display.is_none(),
        "plain queries do not construct inspector metadata"
    );
    let text = output.text;
    assert!(text.contains("pinned-hash"), "{text}");
    assert!(text.contains("20-80 of 500"), "{text}");
    assert!(text.contains("truncated"), "{text}");
    assert_eq!(fenced_body(first_fenced_block(&text)), source);
}

mod skipped;
