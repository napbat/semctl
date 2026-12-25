//! The `refactor` tool on a real checkout: what it writes, and when it writes
//! nothing.

use std::fs;

use serde_json::{Value, json};

use super::lookups::Session;
use super::{Checkout, PLAN_ID, POSTIMAGE, PREIMAGE, Request, Server, plan, summary};

/// A server that answers a rename with `edit` applied to the standard plan, and
/// that lists one copy of the checkout.
fn planner(generation: u32, canonical: bool, edit: fn(&mut Value)) -> Server {
    Server::start(move |request: &Request| {
        let source = request
            .headers
            .get("x-semctx-source-id")
            .map_or("remote-source", String::as_str);
        let data = match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/v1/codebases/A/edits/rename") => {
                assert_eq!(request.body["target"]["qualifiedName"], "crate::old_name");
                assert_eq!(request.body["allowUncertain"], false);
                let mut plan = plan("A", source);
                plan["renderedDiff"] = json!(format!(
                    "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,1 +1,1 @@\n-{PREIMAGE}+{POSTIMAGE}"
                ));
                edit(&mut plan);
                plan
            }
            ("GET", "/v1/codebases/A") => {
                let mut summary = summary("A");
                summary["graphGeneration"] = json!(generation);
                summary
            }
            ("GET", "/v1/codebases/A/versions") => {
                json!([{"id": "copy", "sourceId": source, "isCanonical": canonical}])
            }
            ("GET", "/v1/codebases/A/files/tree") => json!([{
                "name": "dist", "path": "dist", "isDirectory": true, "children": [{
                    "name": "app.js", "path": "dist/app.js", "isDirectory": false,
                    "status": "Skipped", "skipReason": "build_output"
                }]
            }]),
            // The background sync of the checkout is not under test.
            _ => {
                return json!({"success": false, "errors": [{"code": "NotStubbed", "message": "not stubbed"}]});
            }
        };
        json!({"success": true, "data": data})
    })
}

fn text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().expect("a text block")
}

fn rename() -> Value {
    json!({"change": {"op": "rename", "target": "crate::old_name", "to": "new_name"}})
}

fn undo() -> Value {
    json!({"change": {"op": "undo", "id": PLAN_ID}})
}

#[tokio::test]
async fn a_rename_is_written_and_undone_until_the_file_changes_again() {
    let checkout = Checkout::new();
    let file = checkout.root.join("src/lib.rs");
    // Neither of these files is a source, so no plan names them.
    fs::create_dir(checkout.root.join("dist")).unwrap();
    fs::write(checkout.root.join("dist/app.js"), "old_name()").unwrap();
    fs::write(checkout.root.join("logo.png"), b"\x89PNG\0old_name").unwrap();
    let server = planner(7, true, |_| {});
    let mut session = Session::open(&checkout, &server, &["mcp"]).await;

    let applied = session.call("refactor", rename()).await;
    assert_ne!(applied["isError"], true, "{applied}");
    let report = text(&applied);
    assert_eq!(fs::read_to_string(&file).unwrap(), POSTIMAGE);
    for part in [
        "src/lib.rs",
        &format!("undo id: {PLAN_ID}"),
        "-fn old_name() {}\n+fn new_name() {}",
    ] {
        assert!(report.contains(part), "missing {part:?}: {report}");
    }

    let later = format!("{POSTIMAGE}// later work\n");
    fs::write(&file, &later).unwrap();
    let refused = session.call("refactor", undo()).await;
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(text(&refused).contains("src/lib.rs"), "{refused}");
    assert_eq!(fs::read_to_string(&file).unwrap(), later);

    fs::write(&file, POSTIMAGE).unwrap();
    let undone = session.call("refactor", undo()).await;
    assert_ne!(undone["isError"], true, "{undone}");
    assert_eq!(fs::read_to_string(&file).unwrap(), PREIMAGE);
    session.finish().await;
}

#[tokio::test]
async fn a_refused_plan_and_a_changed_file_write_nothing() {
    for (name, local, edit, expected) in [
        (
            "refused plan",
            PREIMAGE,
            (|plan| {
                plan["applicable"] = json!(false);
                plan["files"] = json!([]);
                plan["renderedDiff"] = json!("");
                plan["refusalReasons"] = json!(["uncertain_references: a site is not bound"]);
                plan["uncertainSites"] = json!([{
                    "path": "docs/a.txt", "category": "unparsed_text", "reason": "same name",
                    "range": {"start": {"line": 4, "column": 2, "columnUtf16": 2, "byte": 9},
                              "end": {"line": 4, "column": 10, "columnUtf16": 10, "byte": 17}}
                }]);
            }) as fn(&mut Value),
            [
                "uncertain_references: a site is not bound",
                "docs/a.txt:4:2  unparsed_text: same name",
            ],
        ),
        (
            "changed file",
            "fn old_name() { edited(); }\n",
            |_| {},
            ["stale preimage", "src/lib.rs"],
        ),
    ] {
        let checkout = Checkout::new();
        let file = checkout.root.join("src/lib.rs");
        fs::write(&file, local).unwrap();
        let server = planner(7, true, edit);
        let mut session = Session::open(&checkout, &server, &["mcp"]).await;
        let result = session.call("refactor", rename()).await;
        assert_eq!(result["isError"], true, "{name}: {result}");
        for part in expected {
            assert!(text(&result).contains(part), "{name}: {result}");
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), local, "{name}");
        session.finish().await;
    }
}

/// The plan edits only the files that the index knows. A use that the index
/// does not hold must stop the change, because no preimage names its file.
#[tokio::test]
async fn a_new_use_of_the_old_name_in_another_file_writes_nothing() {
    let checkout = Checkout::new();
    fs::write(
        checkout.root.join("src/other.rs"),
        "fn f() { old_name() }\n",
    )
    .unwrap();
    let server = planner(7, true, |_| {});
    let mut session = Session::open(&checkout, &server, &["mcp"]).await;
    let result = session.call("refactor", rename()).await;
    assert_eq!(result["isError"], true, "{result}");
    for part in ["unsynced_checkout: 1 files", "src/other.rs"] {
        assert!(text(&result).contains(part), "{result}");
    }
    assert_eq!(
        fs::read_to_string(checkout.root.join("src/lib.rs")).unwrap(),
        PREIMAGE
    );
    session.finish().await;
}

/// The codebase reports the graph generation of its canonical copy. A checkout
/// with a copy of its own counts its generations alone.
#[tokio::test]
async fn only_the_canonical_copy_is_compared_with_the_graph_of_the_codebase() {
    for (canonical, content) in [(false, POSTIMAGE), (true, PREIMAGE)] {
        let checkout = Checkout::new();
        let server = planner(90, canonical, |_| {});
        let mut session = Session::open(&checkout, &server, &["mcp"]).await;
        let result = session.call("refactor", rename()).await;
        assert_eq!(
            fs::read_to_string(checkout.root.join("src/lib.rs")).unwrap(),
            content,
            "canonical={canonical}: {result}"
        );
        session.finish().await;
    }
}
