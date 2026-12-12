use serde_json::{Value, json};

use super::type_hierarchy;
use crate::client::Client;
use crate::client::stub::{Reply, Stub};
use crate::query::QueryPresentation;

fn span(line: u32, column: u32) -> Value {
    let at =
        |column: u32| json!({"line": line, "column": column, "columnUtf16": column, "byte": 0});
    json!({"start": at(column), "end": at(column + 5)})
}

/// The text of one type hierarchy whose answer is `data`.
async fn hierarchy_text(data: &Value) -> String {
    let stub = Stub::serve(vec![Reply::ok(&data.to_string())]).await;
    let client = Client::for_test_server(&stub.url).with_codebase("A".to_string());
    type_hierarchy(&client, "Child", "Both", 4, QueryPresentation::Plain)
        .await
        .expect("the hierarchy is a success")
        .text
}

#[tokio::test]
async fn a_type_hierarchy_names_each_type_with_its_position() {
    let text = hierarchy_text(&json!({
        "roots": ["t:9f3a01"],
        "nodes": [
            {"identity": "t:9f3a01", "name": "Child", "qualifiedName": "app::Child",
             "path": "src/app.rs", "nameRange": span(5, 12), "range": span(5, 1),
             "kind": "struct", "external": false},
            {"identity": "t:77c2e4", "name": "Base", "qualifiedName": "pkg::Base",
             "kind": "external", "external": true}
        ],
        "edges": [
            {"subtype": "t:9f3a01", "supertype": "t:77c2e4", "relation": "implements",
             "origin": "declared", "depth": 0}
        ],
        "complete": false,
        "caveat": "Native hierarchy reached its depth bound or an external declaration."
    }))
    .await;

    assert_eq!(
        text,
        "```text\n\
         roots: app::Child\n\
         complete: false (Native hierarchy reached its depth bound or an external declaration.)\n\
         types (2)\n  \
         app::Child  struct  src/app.rs:5:12\n  \
         pkg::Base  external  external\n\
         relations (1)\n  \
         app::Child -> pkg::Base  implements declared depth=0\n\
         ```\n"
    );
    assert!(!text.contains("t:"), "no raw identity: {text}");
}

#[tokio::test]
async fn types_that_share_a_name_are_told_apart_by_position() {
    let text = hierarchy_text(&json!({
        "roots": ["t:1"],
        "nodes": [
            {"identity": "t:1", "name": "Shape", "qualifiedName": "Shape", "path": "a.ts",
             "nameRange": span(1, 7), "range": span(1, 1), "kind": "interface", "external": false},
            {"identity": "t:2", "name": "Shape", "qualifiedName": "Shape", "path": "b.ts",
             "nameRange": span(3, 7), "range": span(3, 1), "kind": "class", "external": false}
        ],
        "edges": [
            {"subtype": "t:2", "supertype": "t:1", "relation": "implements",
             "origin": "declared", "depth": 0},
            {"subtype": "t:2", "supertype": "t:unknown", "relation": "extends",
             "origin": "structural", "depth": 1}
        ],
        "complete": true
    }))
    .await;

    assert!(text.contains("roots: Shape (a.ts:1:7)\n"), "{text}");
    assert!(
        text.contains("  Shape (b.ts:3:7) -> Shape (a.ts:1:7)  implements declared depth=0\n"),
        "{text}"
    );
    assert!(
        text.contains("  Shape (b.ts:3:7) -> t:unknown  extends structural depth=1\n"),
        "an identity that no type describes stays as it is: {text}"
    );
}
