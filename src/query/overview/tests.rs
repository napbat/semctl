use serde_json::json;

use super::*;
use crate::client::stub::{Reply, Stub};

const TREE: &str = r#"[{"name":"a.rs","path":"a.rs","isDirectory":false,"status":"Pending"},{"name":"b.rs","path":"b.rs","isDirectory":false,"status":"Failed"},{"name":"isolated.rs","path":"isolated.rs","isDirectory":false,"status":"Embedded"}]"#;
const SETTLED_TREE: &str =
    r#"[{"name":"a.rs","path":"a.rs","isDirectory":false,"status":"Embedded"}]"#;
const PROJECTS: &str = r#"{"projects":[],"groups":[]}"#;
fn page(data: &serde_json::Value, next: Option<&str>) -> Reply {
    Reply::cursor_page(&data.to_string(), None, next)
}
fn failure(status: &'static str, code: &str) -> Reply {
    Reply::Answer {
        status,
        headers: Vec::new(),
        body: json!({"success":false,"errors":[{"code":code}]}).to_string(),
    }
}
fn node<'a>(display: &'a serde_json::Value, path: &str) -> &'a serde_json::Value {
    display["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["path"] == path)
        .unwrap()
}

/// A one-line definition on `line`.
fn definition(line: u32) -> serde_json::Value {
    let at =
        |column: u32| json!({"line": line, "column": column, "columnUtf16": column, "byte": 0});
    json!({"start": at(1), "end": at(6)})
}

#[tokio::test]
async fn pending_and_failed_embeddings_preserve_all_available_structure_and_exact_bindings() {
    let stub = Stub::serve(vec![
        Reply::ok(TREE),
        Reply::ok(
            r#"{"projects":[{"kind":"cargo","name":"root","root":".","fileCount":3}],"groups":[]}"#,
        ),
        page(
            &json!([{"from":"a.rs","to":"b.rs","importPath":"first"}]),
            Some("i1"),
        ),
        page(
            &json!([{"from":"b.rs","to":"a.rs","importPath":"back"}]),
            None,
        ),
        page(
            &json!([{"fromFile":"a.rs","toFile":"b.rs","name":"First","moniker":"b.rs#10",
                     "nameRange":definition(10),"range":definition(10)}]),
            Some("s1"),
        ),
        page(
            &json!([{"fromFile":"b.rs","toFile":"a.rs","name":"Back","moniker":"a.rs#20",
                     "nameRange":definition(20),"range":definition(20)}]),
            None,
        ),
    ])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("A".into());
    let output = overview(&client, QueryPresentation::Inspector)
        .await
        .unwrap();
    let display = output.display.unwrap();
    assert_eq!(display["nodes"].as_array().unwrap().len(), 5);
    assert_eq!(node(&display, "a.rs")["indexing"], "pending");
    assert_eq!(node(&display, "b.rs")["indexing"], "failed");
    assert_eq!(node(&display, "isolated.rs")["indexing"], "ready");
    assert!(node(&display, "b.rs").get("indexingError").is_none());
    let references: Vec<_> = display["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|edge| edge["kind"] == "reference")
        .collect();
    assert_eq!(references.len(), 2);
    assert_eq!(references[0]["symbol"], "First");
    assert_eq!(references[0]["moniker"], "b.rs#10");
    assert_eq!(references[1]["symbol"], "Back");
    assert!(output.text.contains("2 of 2 resolved symbol bindings"));
    assert!(output.text.contains("3 files"));
    assert_eq!(display["truncated"], true);
    assert!(display.get("loading").is_none());
    let heads = stub.request_lines();
    assert_eq!(heads.len(), 6, "the tree is the only file read: {heads:?}");
    assert!(heads[0].starts_with("GET /v1/codebases/A/files/tree "));
    assert!(heads[1].starts_with("GET /v1/codebases/A/projects "));
    assert!(heads[2].contains("/graph/imports?pageSize=1000 "));
    assert!(heads[3].contains("/graph/imports?pageSize=1000&cursor=i1 "));
    assert!(heads[4].contains("/graph/symbol-edges?pageSize=1000 "));
    assert!(heads[5].contains("/graph/symbol-edges?pageSize=1000&cursor=s1 "));
}

#[tokio::test]
async fn loading_layers_return_catalog_immediately_without_waiting_or_inventing_status() {
    let stub = Stub::serve(vec![
        Reply::ok(TREE),
        Reply::loading("5"),
        Reply::loading("5"),
        Reply::loading("5"),
    ])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("A".into());
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        overview(&client, QueryPresentation::Inspector),
    )
    .await
    .unwrap()
    .unwrap();
    let display = output.display.unwrap();
    assert_eq!(display["nodes"].as_array().unwrap().len(), 4);
    assert_eq!(display["truncated"], true);
    assert_eq!(display["loading"], true);
    assert_eq!(node(&display, "a.rs")["indexing"], "pending");
    assert!(output.text.contains("Projects unavailable"));
    assert!(output.text.contains("Resolved imports unavailable"));
    assert!(output.text.contains("Resolved symbol bindings unavailable"));
    assert!(
        output
            .text
            .contains("resolved file imports (total unknown)")
    );
    assert!(
        output
            .text
            .contains("resolved symbol bindings (total unknown)")
    );
    assert!(!output.text.contains("0 of 0"));
    assert_eq!(stub.requests(), 4);
}

#[tokio::test]
async fn incomplete_pages_preserve_available_relationships_with_explicit_caveats() {
    let stub = Stub::serve(vec![
        Reply::ok(TREE),
        Reply::ok(PROJECTS),
        page(
            &json!([{"from":"a.rs","to":"b.rs","importPath":"kept"}]),
            Some("i1"),
        ),
        Reply::loading("1"),
        page(&json!([]), None),
    ])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("A".into());
    let output = overview(&client, QueryPresentation::Inspector)
        .await
        .unwrap();
    let display = output.display.unwrap();
    assert_eq!(display["truncated"], true);
    assert_eq!(display["loading"], true);
    assert!(
        display["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|edge| edge["label"] == "imports · kept")
    );
    assert!(output.text.contains("Resolved imports incomplete"));
}

#[tokio::test]
async fn auth_transport_unknown_conflicts_unsupported_routes_and_invalid_payloads_remain_fatal() {
    for reply in [
        failure("401 Unauthorized", "Unauthorized"),
        failure("403 Forbidden", "Forbidden"),
        failure("404 Not Found", "NotFound"),
        failure("409 Conflict", "StaleRevision"),
        Reply::gateway("502 Bad Gateway"),
        Reply::ok(r#"{"not":"a project graph"}"#),
    ] {
        let stub = Stub::serve(vec![Reply::ok(TREE), reply]).await;
        let client = Client::for_test_server(&stub.url).with_codebase("A".into());
        assert!(
            overview(&client, QueryPresentation::Inspector)
                .await
                .is_err()
        );
    }
    let stub = Stub::serve(vec![
        Reply::ok(TREE),
        Reply::ok(PROJECTS),
        page(
            &json!([{"from":"../bad","to":"a.rs","importPath":"bad"}]),
            None,
        ),
        page(&json!([]), None),
    ])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("A".into());
    assert!(
        overview(&client, QueryPresentation::Inspector)
            .await
            .unwrap_err()
            .summary()
            .contains("invalid codebase-relative path")
    );
}

#[tokio::test]
async fn truly_empty_relationship_layers_are_reported_as_zero_not_as_unavailable() {
    let stub = Stub::serve(vec![
        Reply::ok(SETTLED_TREE),
        Reply::ok(PROJECTS),
        page(&json!([]), None),
        page(&json!([]), None),
    ])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("A".into());
    let output = overview(&client, QueryPresentation::Inspector)
        .await
        .unwrap();
    assert!(output.text.contains("0 of 0 resolved symbol bindings"));
    assert!(!output.text.contains("unavailable"));
    assert_eq!(output.display.unwrap()["truncated"], false);
}
