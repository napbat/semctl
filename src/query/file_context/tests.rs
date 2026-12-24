//! Tests of `file_context` against a loopback server. The outline, batch,
//! caller, and list requests of one call run concurrently, so the stub
//! answers by route, not by arrival order.

use serde_json::{Value, json};

use super::{FileContextRequest, MAX_OUTLINE_ROWS, MAX_TARGETS, codebase_path, file_context};
use crate::client::Client;
use crate::client::stub::{Reply, Stub};

const OUTLINE_LIB: &str = "GET /v1/codebases/c/graph/outline?path=src%2Flib.rs&";
const BATCH: &str = "POST /v1/codebases/c/graph/batch";
const IMPORTS: &str = "GET /v1/codebases/c/graph/imports?";
const LINKS: &str = "GET /v1/codebases/c/graph/external-links?";

fn at(line: u32, column: u32) -> Value {
    json!({"line": line, "column": column, "columnUtf16": column, "byte": 0})
}

/// `fn {symbol}` from `line` through `line + 2`.
fn entry(symbol: &str, line: u32, depth: u32) -> Value {
    json!({
        "chunkId": format!("chunk-{symbol}"),
        "nameRange": {"start": at(line, 4), "end": at(line, 4 + 3)},
        "range": {"start": at(line, 1), "end": at(line + 3, 1)},
        "kind": "function", "symbol": symbol, "depth": depth,
    })
}

fn outline(path: &str, entries: &[Value]) -> Reply {
    Reply::ok(&json!({"path": path, "entries": entries}).to_string())
}

/// An occurrence of `symbol` at column 5 of `line`.
fn hit(path: &str, line: u32, symbol: &str) -> Value {
    json!({
        "domainId": "code", "id": format!("{path}:{line}"), "score": 1.0,
        "path": path, "range": {"start": at(line, 5), "end": at(line, 8)},
        "symbol": symbol, "snippet": "",
    })
}

fn rows(values: &[Value]) -> String {
    Value::Array(values.to_vec()).to_string()
}

fn client(stub: &Stub) -> Client {
    Client::for_test_server(&stub.url).with_codebase("c".into())
}

fn targets(names: &[&str]) -> Vec<String> {
    names.iter().map(ToString::to_string).collect()
}

#[tokio::test]
async fn a_file_card_holds_its_outline_its_callers_and_both_import_directions() {
    let stub = Stub::routes(vec![
        (
            OUTLINE_LIB,
            outline(
                "src/lib.rs",
                &[
                    entry("run", 1, 0),
                    entry("inner", 2, 1),
                    entry("helper", 10, 0),
                ],
            ),
        ),
        (
            "GET /v1/codebases/c/graph/who-calls?symbol=run",
            Reply::ok(&rows(&[
                hit("src/main.rs", 4, "main"),
                hit("src/cli.rs", 9, "start"),
                hit("src/lib.rs", 20, "helper"),
            ])),
        ),
        (
            "GET /v1/codebases/c/graph/who-calls?symbol=helper",
            Reply::ok("[]"),
        ),
        (
            IMPORTS,
            Reply::cursor_page(
                &rows(&[
                    json!({"from": "src/lib.rs", "to": "src/util.rs", "importPath": "util"}),
                    json!({"from": "src/main.rs", "to": "src/lib.rs", "importPath": "lib"}),
                    json!({"from": "src/a.rs", "to": "src/b.rs", "importPath": "b"}),
                ]),
                None,
                None,
            ),
        ),
    ])
    .await;
    let names = targets(&["src/lib.rs"]);

    let output = file_context(&client(&stub), &FileContextRequest::new(&names, &[]))
        .await
        .expect("the card answers");

    let text = output.text;
    assert!(text.starts_with("## `src/lib.rs`"), "{text}");
    assert!(text.contains("outline (3 rows):"), "{text}");
    assert!(text.contains("  - 2:4 function `inner`"), "{text}");
    assert!(
        text.contains(
            "- `run`: 3 callers in 2 other files: src/main.rs:4:5, src/cli.rs:9:5, src/lib.rs:20:5"
        ),
        "{text}"
    );
    assert!(
        text.contains("- `helper`: no callers recorded (not proven absent"),
        "{text}"
    );
    assert!(
        !text.contains("`inner`:"),
        "a nested declaration gets no caller lookup: {text}"
    );
    assert!(text.contains("imports (1): src/util.rs"), "{text}");
    assert!(text.contains("imported by (1): src/main.rs"), "{text}");
    assert!(!text.contains("dropped_targets"), "{text}");
    assert!(!output.evidence.truncated);
    assert!(
        !stub
            .request_lines()
            .iter()
            .any(|line| line.starts_with(LINKS)),
        "external links are opt-in: {:?}",
        stub.request_lines()
    );
    assert!(
        stub.request_lines().iter().any(|line| line
            .starts_with("GET /v1/codebases/c/graph/imports?path=src%2Flib.rs&pageSize=")),
        "the import list is read for the file targets only: {:?}",
        stub.request_lines()
    );
}

#[tokio::test]
async fn concurrent_targets_keep_their_order_and_drop_only_the_unanswered_ones() {
    let stub = Stub::routes(vec![
        (OUTLINE_LIB, outline("src/lib.rs", &[entry("run", 1, 0)])),
        // `src/missing.rs` and `README.md` have no outline: the default 404.
        (
            BATCH,
            Reply::ok(
                &json!([
                    {"symbol": "Config", "hits": [hit("src/config.rs", 7, "Config")]},
                    {"symbol": "README.md", "hits": []},
                ])
                .to_string(),
            ),
        ),
        ("GET /v1/codebases/c/graph/who-calls?", Reply::ok("[]")),
        (IMPORTS, Reply::cursor_page("[]", None, None)),
    ])
    .await;
    let names = targets(&[
        "Config",
        "src/lib.rs",
        "src/missing.rs",
        "README.md",
        "Config",
    ]);

    let output = file_context(&client(&stub), &FileContextRequest::new(&names, &[]))
        .await
        .expect("the answered targets still answer");

    let text = output.text;
    let symbol_card = text.find("## symbol `Config`").expect("a symbol card");
    let file_card = text.find("## `src/lib.rs`").expect("a file card");
    assert!(symbol_card < file_card, "cards follow target order: {text}");
    assert_eq!(
        text.matches("## symbol `Config`").count(),
        1,
        "a repeated target answers once"
    );
    assert!(
        text.contains("definitions (1): src/config.rs:7:5"),
        "{text}"
    );
    let dropped = &text[text.find("dropped_targets:").expect("a dropped list")..];
    assert!(
        dropped.contains("- `src/missing.rs`: not an indexed file of this codebase"),
        "{dropped}"
    );
    assert!(
        dropped.contains("- `README.md`: no definition in this codebase"),
        "a bare name.ext without an outline is looked up as a symbol: {dropped}"
    );
    assert_eq!(
        stub.request_lines()
            .iter()
            .filter(|line| line.starts_with(BATCH))
            .count(),
        1,
        "all symbol targets share one batch lookup"
    );
}

#[tokio::test]
async fn targets_past_the_limit_are_dropped_with_the_limit_named() {
    let stub = Stub::routes(vec![(BATCH, Reply::ok("[]"))]).await;
    let names: Vec<String> = (0..=MAX_TARGETS)
        .map(|index| format!("symbol_{index}"))
        .collect();

    let output = file_context(
        &client(&stub),
        &FileContextRequest::new(&names, &["outline"]),
    )
    .await
    .expect("the call answers");

    let last = format!("- `symbol_{MAX_TARGETS}`: over the limit of {MAX_TARGETS} targets");
    assert!(output.text.contains(&last), "{}", output.text);
    assert_eq!(
        output
            .text
            .matches("no definition in this codebase")
            .count(),
        MAX_TARGETS
    );
}

#[tokio::test]
async fn a_long_outline_is_cut_with_its_total_and_external_links_answer_when_asked() {
    let entries: Vec<Value> = (0..40)
        .map(|index| entry(&format!("f{index}"), index * 3 + 1, 0))
        .collect();
    let stub = Stub::routes(vec![
        (OUTLINE_LIB, outline("src/lib.rs", &entries)),
        (
            LINKS,
            Reply::page(
                &rows(&[json!({
                    "fromFile": "src/lib.rs", "importPath": "serde", "ecosystem": "cargo",
                    "targetPackage": "serde", "descriptor": "Serialize",
                    "targetCodebaseId": "serde-cb", "targetFile": "src/ser.rs",
                    "targetName": "Serialize", "confidence": 9,
                })]),
                1,
            ),
        ),
    ])
    .await;
    let names = targets(&["src/lib.rs"]);

    let output = file_context(
        &client(&stub),
        &FileContextRequest::new(&names, &["outline", "external_links"]),
    )
    .await
    .expect("the card answers");

    let text = output.text;
    assert!(
        text.contains(&format!("outline ({MAX_OUTLINE_ROWS} of 40 rows):")),
        "{text}"
    );
    assert!(
        text.contains("external links (1): `serde` -> [serde-cb] src/ser.rs `Serialize`"),
        "{text}"
    );
    assert!(!text.contains("callers:"), "{text}");
    let lines = stub.request_lines();
    assert!(
        !lines.iter().any(|line| line.starts_with(IMPORTS)),
        "{lines:?}"
    );
    assert!(
        !lines.iter().any(|line| line.contains("who-calls")),
        "{lines:?}"
    );
}

#[tokio::test]
async fn a_failed_import_list_marks_only_that_part_unavailable() {
    let stub = Stub::routes(vec![
        (OUTLINE_LIB, outline("src/lib.rs", &[])),
        (IMPORTS, Reply::gateway("502 Bad Gateway")),
    ])
    .await;
    let names = targets(&["src/lib.rs"]);

    let output = file_context(
        &client(&stub),
        &FileContextRequest::new(&names, &["outline", "imports"]),
    )
    .await
    .expect("the card still answers");

    assert!(
        output.text.contains("outline: indexed, no declarations"),
        "{}",
        output.text
    );
    assert!(
        output.text.contains("imports: unavailable ("),
        "{}",
        output.text
    );
}

#[tokio::test]
async fn an_empty_target_list_is_an_invalid_argument() {
    let stub = Stub::routes(vec![]).await;
    let names = targets(&["  ", ""]);

    let error = file_context(&client(&stub), &FileContextRequest::new(&names, &[]))
        .await
        .expect_err("no target to answer");

    assert!(
        format!("{error:?}").contains("targets must name at least one"),
        "{error:?}"
    );
    assert_eq!(stub.request_lines(), Vec::<String>::new());
}

#[test]
fn an_absolute_target_in_the_checkout_becomes_a_codebase_path() {
    let root = std::env::temp_dir().join("repo");
    let portable = (
        root.clone(),
        root.join("src")
            .join("lib.rs")
            .to_string_lossy()
            .into_owned(),
    );
    // The checkout root is canonical, so on Windows it has the verbatim
    // prefix. A model names the file in the plain form.
    let verbatim = cfg!(windows).then(|| {
        (
            std::path::PathBuf::from(r"\\?\C:\Users\dev\repo"),
            r"C:\Users\dev\repo\src\lib.rs".to_string(),
        )
    });

    for (root, target) in std::iter::once(portable).chain(verbatim) {
        assert_eq!(
            codebase_path(Some(&root), &target),
            "src/lib.rs",
            "{target} under {}",
            root.display()
        );
    }
}

const CONTENT: &str = "GET /v1/codebases/c/files/content?";

#[tokio::test]
async fn a_skipped_file_gets_a_card_that_names_it_build_output_without_symbols() {
    // #214: the outline is empty and the content read names the skip reason.
    let stub = Stub::routes(vec![
        (
            "GET /v1/codebases/c/graph/outline?path=dist%2Fapp.js&",
            outline("dist/app.js", &[]),
        ),
        (
            CONTENT,
            Reply::ok(
                &json!({
                    "path": "dist/app.js", "contentHash": "h", "content": "x",
                    "encoding": "utf-8", "isBinary": false, "size": 9,
                    "byteStart": 0, "byteEnd": 1, "truncated": true,
                    "skipReason": "build_output"
                })
                .to_string(),
            ),
        ),
    ])
    .await;

    let output = file_context(
        &client(&stub),
        &FileContextRequest::new(&targets(&["dist/app.js"]), &["outline"]),
    )
    .await
    .expect("the call answers");

    assert!(output.text.contains("## `dist/app.js`"), "{}", output.text);
    assert!(
        output.text.contains("skipped: build output"),
        "{}",
        output.text
    );
    assert!(
        output.text.contains("no symbols and no chunks"),
        "{}",
        output.text
    );
    assert!(!output.text.contains("dropped_targets"), "{}", output.text);
    assert!(
        !stub
            .request_lines()
            .iter()
            .any(|line| line.contains("/files?")),
        "no catalog walk"
    );
}

#[tokio::test]
async fn a_file_with_an_outline_needs_no_content_read() {
    // Today's server and #214 alike: an outlined file is not skipped.
    let stub = Stub::routes(vec![(
        OUTLINE_LIB,
        outline("src/lib.rs", &[entry("run", 1, 0)]),
    )])
    .await;

    let output = file_context(
        &client(&stub),
        &FileContextRequest::new(&targets(&["src/lib.rs"]), &["outline"]),
    )
    .await
    .expect("the call answers");

    assert!(!output.text.contains("skipped"), "{}", output.text);
    assert!(
        !stub
            .request_lines()
            .iter()
            .any(|line| line.contains("/files")),
        "{:?}",
        stub.request_lines()
    );
}
