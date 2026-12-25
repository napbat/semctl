//! Unit tests for the `code` runtime.

use std::path::PathBuf;
use std::time::Duration;

use super::backend::FixtureBackend;
use super::model::CodeRequest;
use super::run_code;

#[tokio::test]
async fn syntax_error_reports_without_running_backend() {
    let temp = tempfile::tempdir().expect("tempdir");
    let fixture = temp.path().join("empty.json");
    std::fs::write(
        &fixture,
        r#"{"paths":[],"symbols":[],"refs":[],"meaning":{}}"#,
    )
    .expect("write fixture");
    let backend = FixtureBackend::load(&fixture, Duration::ZERO).expect("load fixture");
    let out = run_code(
        PathBuf::from(temp.path()),
        &backend,
        CodeRequest::new("function ( {".to_owned(), None),
        Vec::new(),
    )
    .await
    .expect("syntax error returns text");
    assert!(out.text.starts_with("SyntaxError:"), "{}", out.text);
    assert_eq!(out.metrics.rounds, 0);
}

#[tokio::test]
async fn infinite_loop_hits_runtime_limit_cleanly() {
    let temp = tempfile::tempdir().expect("tempdir");
    let fixture = temp.path().join("empty.json");
    std::fs::write(
        &fixture,
        r#"{"paths":[],"symbols":[],"refs":[],"meaning":{}}"#,
    )
    .expect("write fixture");
    let backend = FixtureBackend::load(&fixture, Duration::ZERO).expect("load fixture");
    let out = run_code(
        PathBuf::from(temp.path()),
        &backend,
        CodeRequest::new("while (true) {}".to_owned(), None),
        Vec::new(),
    )
    .await
    .expect("infinite loop terminates safely");
    assert!(
        out.text.contains("interrupted") || out.text.contains("RuntimeLimit"),
        "{}",
        out.text
    );
}

#[tokio::test]
async fn missing_file_path_reports_file_miss_without_backend_lookup() {
    let temp = tempfile::tempdir().expect("tempdir");
    let fixture = temp.path().join("empty.json");
    std::fs::write(
        &fixture,
        r#"{"paths":[],"symbols":[],"refs":[],"meaning":{}}"#,
    )
    .expect("write fixture");
    let backend = FixtureBackend::load(&fixture, Duration::ZERO).expect("load fixture");
    let out = run_code(
        PathBuf::from(temp.path()),
        &backend,
        CodeRequest::new(r#"find("src/does_not_exist.rs")"#.to_owned(), None),
        Vec::new(),
    )
    .await
    .expect("missing file path returns cleanly");
    assert!(
        out.text
            .contains("no file matches `src/does_not_exist.rs`."),
        "{}",
        out.text
    );
    assert_eq!(out.metrics.rounds, 0);
}

#[tokio::test]
async fn regex_search_renders_enclosing_owner_for_visible_lines() {
    let temp = tempfile::tempdir().expect("tempdir");
    let src = temp.path().join("src");
    std::fs::create_dir_all(&src).expect("mkdir src");
    std::fs::write(
        src.join("lib.rs"),
        "fn greet() {\n    let needle = \"a → b\";\n}\n",
    )
    .expect("write lib.rs");
    let fixture = temp.path().join("one.json");
    std::fs::write(
        &fixture,
        r#"{
            "paths": ["src/lib.rs"],
            "symbols": [{
                "name": "greet",
                "owner": "",
                "qual": "greet",
                "kind": "fn",
                "path": 0,
                "line": 1,
                "end": 3,
                "sig": "fn greet()",
                "is_test": false,
                "parent": null
            }],
            "refs": [],
            "meaning": {}
        }"#,
    )
    .expect("write fixture");
    let backend = FixtureBackend::load(&fixture, Duration::ZERO).expect("load fixture");
    let out = run_code(
        PathBuf::from(temp.path()),
        &backend,
        CodeRequest::new(r"find(/needle/)".to_owned(), None),
        Vec::new(),
    )
    .await
    .expect("regex search succeeds");
    assert!(out.text.contains("‹greet›"), "{}", out.text);
    assert!(out.text.contains("a → b"), "{}", out.text);
}

#[tokio::test]
async fn lazy_regex_pushdown_supports_in_not_first_and_js_materialization() {
    let temp = tempfile::tempdir().expect("tempdir");
    let src = temp.path().join("src");
    let tests = temp.path().join("tests");
    std::fs::create_dir_all(&src).expect("mkdir src");
    std::fs::create_dir_all(&tests).expect("mkdir tests");
    std::fs::write(src.join("a.rs"), "let tag = 1;\nlet tag = 2;\n").expect("write a.rs");
    std::fs::write(tests.join("t.rs"), "let tag = 3;\n").expect("write t.rs");
    let fixture = temp.path().join("empty.json");
    std::fs::write(
        &fixture,
        r#"{"paths":[],"symbols":[],"refs":[],"meaning":{}}"#,
    )
    .expect("write fixture");
    let backend = FixtureBackend::load(&fixture, Duration::ZERO).expect("load fixture");

    let js = r#"
const all = find(/tag/);
all.length;
all.not("tests").in("src/").first(1).lines();
all.filter(p => p.path.endsWith("t.rs")).map(p => p.line).join(",");
find("missing.rs");
"#;
    let out = run_code(
        PathBuf::from(temp.path()),
        &backend,
        CodeRequest::new(js.to_owned(), None),
        Vec::new(),
    )
    .await
    .expect("lazy regex run succeeds");
    assert!(out.text.contains("all.length = 3"), "{}", out.text);
    assert!(out.text.contains("let tag = 1;"), "{}", out.text);
    assert!(out.text.contains("= 1\n"), "{}", out.text);
    assert!(
        out.text.contains("no file matches `missing.rs`."),
        "{}",
        out.text
    );
}

#[tokio::test]
async fn sandbox_removes_eval_promise_and_locks_print_hook() {
    let temp = tempfile::tempdir().expect("tempdir");
    let fixture = temp.path().join("empty.json");
    std::fs::write(
        &fixture,
        r#"{"paths":[],"symbols":[],"refs":[],"meaning":{}}"#,
    )
    .expect("write fixture");
    let backend = FixtureBackend::load(&fixture, Duration::ZERO).expect("load fixture");

    let js = r#"
typeof eval;
typeof Promise;
typeof __host;
try { __print = () => {}; "mutated"; } catch (e) { "locked"; }
help().includes("repo.unused");
"#;
    let out = run_code(
        PathBuf::from(temp.path()),
        &backend,
        CodeRequest::new(js.to_owned(), None),
        Vec::new(),
    )
    .await
    .expect("sandbox probe completes");
    assert!(out.text.contains("typeof eval = undefined"), "{}", out.text);
    assert!(
        out.text.contains("typeof Promise = undefined"),
        "{}",
        out.text
    );
    assert!(
        out.text.contains("typeof __host = undefined"),
        "{}",
        out.text
    );
    assert!(out.text.contains("= true"), "{}", out.text);
    assert!(
        !out.text.contains("mutated"),
        "globalThis.__print must not be overwritable: {}",
        out.text
    );
}

#[tokio::test]
async fn live_rest_repl_covers_search_symbols_at_hierarchy_flow_and_repo() {
    use super::backend::LiveRestBackend;
    use crate::client::Client;
    use crate::client::stub::{Reply, Stub};

    let temp = tempfile::tempdir().expect("tempdir");
    let src = temp.path().join("src");
    std::fs::create_dir_all(&src).expect("mkdir src");
    std::fs::write(src.join("a.rs"), "pub fn alpha() {}\n").expect("write a.rs");
    std::fs::write(src.join("b.rs"), "pub fn beta() { alpha(); }\n").expect("write b.rs");

    let def_json = r#"[{"domainId":"code","id":"1","score":1.0,"path":"src/a.rs","snippetLineStart":1,"snippetLineEnd":1,"symbol":"alpha","qualifiedSymbol":"crate::alpha","kind":"block","snippet":"pub fn alpha() {}"}]"#;
    let who_calls_json = r#"[{"domainId":"code","id":"2","score":1.0,"path":"src/b.rs","snippetLineStart":1,"snippetLineEnd":1,"symbol":"beta","qualifiedSymbol":"crate::beta","kind":"block","snippet":"pub fn beta() { alpha(); }"}]"#;
    let search_json = r#"[{"domainId":"docs","id":"adr-1","score":0.95,"path":null,"kind":"doc","snippet":"Use retries with exponential backoff."}]"#;
    let syms_json = r#"[{"codebaseId":"c","path":"src/a.rs","nameRange":{"start":{"line":1,"column":8,"columnUtf16":8,"byte":7},"end":{"line":1,"column":13,"columnUtf16":13,"byte":12}},"range":{"start":{"line":1,"column":1,"columnUtf16":1,"byte":0},"end":{"line":1,"column":17,"columnUtf16":17,"byte":16}},"name":"alpha","qualifiedName":"crate::alpha","kind":"function","project":"app","language":"rust","score":100}]"#;
    let sym_at_json = r#"{"domainId":"code","id":"1","score":1.0,"path":"src/a.rs","snippetLineStart":1,"snippetLineEnd":1,"symbol":"alpha","qualifiedSymbol":"crate::alpha","kind":"block","snippet":"pub fn alpha() {}"}"#;
    let hier_json = r#"{"roots":["id:alpha"],"nodes":[{"identity":"id:alpha","name":"alpha","qualifiedName":"crate::alpha","path":"src/a.rs","kind":"trait","external":false},{"identity":"id:sub","name":"Sub","qualifiedName":"crate::Sub","path":"src/b.rs","kind":"struct","external":false}],"edges":[{"subtype":"id:sub","supertype":"id:alpha","relation":"implements","origin":"declared","depth":1}],"complete":true,"caveat":null}"#;
    let reaches_json = r#"["sql.Query","http.Write"]"#;
    let projects_json = r#"{"projects":[{"kind":"cargo","name":"app","root":".","configFile":"Cargo.toml","fileCount":2}],"groups":[]}"#;
    let read_json = r#"{"path":"src/a.rs","contentHash":"abc","content":"pub fn alpha() {}\n","encoding":"utf-8","isBinary":false,"size":18,"byteStart":0,"byteEnd":18,"lineStart":1,"lineEnd":1,"truncated":false}"#;

    let stub = Stub::routes(vec![
        ("GET /v1/codebases/c/graph/definitions", Reply::ok(def_json)),
        (
            "GET /v1/codebases/c/graph/who-calls",
            Reply::ok(who_calls_json),
        ),
        ("POST /v1/search", Reply::ok(search_json)),
        ("GET /v1/codebases/c/graph/symbols", Reply::ok(syms_json)),
        (
            "GET /v1/codebases/c/graph/symbol-at-position",
            Reply::ok(sym_at_json),
        ),
        (
            "GET /v1/codebases/c/graph/type-hierarchy",
            Reply::ok(hier_json),
        ),
        (
            "GET /v1/codebases/c/graph/flow/reaches",
            Reply::ok(reaches_json),
        ),
        ("GET /v1/codebases/c/projects", Reply::ok(projects_json)),
        ("GET /v1/codebases/c/files/content", Reply::ok(read_json)),
    ])
    .await;

    let client = Client::for_test_server(&stub.url).with_codebase("c".into());
    let backend = LiveRestBackend::new(client, "c".into());

    let js = r#"
find("alpha").callers().lines();
search("retries", { domains: ["docs"], topK: 3 }).body();
symbols("alp", { mode: "prefix" }).lines();
at("src/a.rs", 1, 8).lines();
find("alpha").subtypes().lines();
reaches("http.Request");
repo.projects().projects.map(p => p.name);
repo.read("src/a.rs", { rev: "abc" }).content_hash;
"#;
    let out = run_code(
        PathBuf::from(temp.path()),
        &backend,
        CodeRequest::new(js.to_owned(), Some(8_000)),
        Vec::new(),
    )
    .await
    .unwrap_or_else(|err| {
        panic!(
            "live rest repl failed: {err:?}; requests={:?}",
            stub.request_lines()
        )
    });

    assert!(out.text.contains("crate::beta"), "{}", out.text);
    assert!(
        out.text.contains("Use retries with exponential backoff."),
        "{}",
        out.text
    );
    assert!(out.text.contains("crate::alpha"), "{}", out.text);
    assert!(out.text.contains("crate::Sub"), "{}", out.text);
    assert!(out.text.contains("sql.Query"), "{}", out.text);
    assert!(out.text.contains("app"), "{}", out.text);
    assert!(out.text.contains("abc"), "{}", out.text);
}

async fn ergonomic_test_stub() -> crate::client::stub::Stub {
    use crate::client::stub::{Reply, Stub};

    let widget_def = r#"[{"domainId":"code","id":"1","score":1.0,"path":"crates/my-crate/src/ui.rs","snippetLineStart":1,"snippetLineEnd":3,"symbol":"Widget","qualifiedSymbol":"my_crate::ui::Widget","kind":"struct","snippet":"/// Widget.\n#[derive(Debug)]\npub struct Widget;"}]"#;
    let outline = r#"{"path":"crates/my-crate/src/ui.rs","entries":[
        {"chunkId":"m1","nameRange":{"start":{"line":1,"column":1,"columnUtf16":1,"byte":0},"end":{"line":1,"column":2,"columnUtf16":2,"byte":1}},"range":{"start":{"line":1,"column":1,"columnUtf16":1,"byte":0},"end":{"line":1,"column":2,"columnUtf16":2,"byte":1}},"kind":"container","symbol":"my_crate","qualifiedSymbol":"my_crate","symbolKind":"namespace","depth":0},
        {"chunkId":"m2","nameRange":{"start":{"line":1,"column":1,"columnUtf16":1,"byte":0},"end":{"line":1,"column":2,"columnUtf16":2,"byte":1}},"range":{"start":{"line":1,"column":1,"columnUtf16":1,"byte":0},"end":{"line":1,"column":2,"columnUtf16":2,"byte":1}},"kind":"container","symbol":"ui","qualifiedSymbol":"my_crate::ui","symbolKind":"namespace","depth":0},
        {"chunkId":"c1","nameRange":{"start":{"line":3,"column":12,"columnUtf16":12,"byte":0},"end":{"line":3,"column":18,"columnUtf16":18,"byte":6}},"range":{"start":{"line":1,"column":1,"columnUtf16":1,"byte":0},"end":{"line":6,"column":1,"columnUtf16":1,"byte":80}},"kind":"container","symbol":"Widget","qualifiedSymbol":"my_crate::ui::Widget","symbolKind":"struct","depth":0},
        {"chunkId":"c2","nameRange":{"start":{"line":5,"column":12,"columnUtf16":12,"byte":0},"end":{"line":5,"column":16,"columnUtf16":16,"byte":4}},"range":{"start":{"line":5,"column":5,"columnUtf16":5,"byte":0},"end":{"line":5,"column":26,"columnUtf16":26,"byte":21}},"kind":"function","symbol":"draw","qualifiedSymbol":"my_crate::ui::Widget::draw","symbolKind":"method","depth":1}
    ]}"#;
    let hier_json = r#"{"roots":["id:Widget"],"nodes":[{"identity":"id:Widget","name":"Widget","qualifiedName":"my_crate::ui::Widget","path":"crates/my-crate/src/ui.rs","kind":"struct","external":false},{"identity":"id:Base","name":"Base","qualifiedName":"my_crate::ui::Base","path":"crates/my-crate/src/a.rs","kind":"trait","external":false}],"edges":[{"subtype":"id:Widget","supertype":"id:Base","relation":"implements","origin":"declared","depth":1}],"complete":true,"caveat":null}"#;
    let cg_json = r#"{"nodes":[{"domainId":"code","id":"2","score":1.0,"path":"crates/my-crate/src/ui.rs","snippetLineStart":5,"snippetLineEnd":5,"symbol":"draw","qualifiedSymbol":"my_crate::ui::Widget::draw","kind":"block","snippet":"pub fn draw(&self) {}"}],"edges":[{"from":"main","to":"my_crate::ui::Widget::draw"}]}"#;
    Stub::routes(vec![
        (
            "GET /v1/codebases/c/graph/definitions",
            Reply::ok(widget_def),
        ),
        ("GET /v1/codebases/c/graph/outline", Reply::ok(outline)),
        (
            "GET /v1/codebases/c/graph/type-hierarchy",
            Reply::ok(hier_json),
        ),
        ("GET /v1/codebases/c/graph/call-graph", Reply::ok(cg_json)),
        ("GET /v1/codebases/c/graph/symbols", Reply::ok("[]")),
        ("GET /v1/codebases/c/graph/references", Reply::ok("[]")),
        ("POST /v1/codebases/c/graph/batch", Reply::ok("[]")),
        ("GET /v1/codebases/c/graph/who-calls", Reply::ok("[]")),
        ("GET /v1/codebases/c/graph/implementations", Reply::ok("[]")),
    ])
    .await
}

#[tokio::test]
async fn ergonomic_adjustments_handle_chaining_spans_dirs_members_and_hints() {
    use super::backend::LiveRestBackend;
    use crate::client::Client;

    let temp = tempfile::tempdir().expect("tempdir");
    let crate_src = temp.path().join("crates/my-crate/src");
    std::fs::create_dir_all(&crate_src).expect("mkdir crate src");
    std::fs::write(
        crate_src.join("ui.rs"),
        "/// Widget.\n#[derive(Debug)]\npub struct Widget;\nimpl Widget {\n    pub fn draw(&self) {}\n}\n",
    )
    .expect("write ui.rs");
    for name in ["a.rs", "b.rs", "c.rs", "d.rs"] {
        std::fs::write(crate_src.join(name), "pub fn f() {}\n").expect("write filler");
    }

    let stub = ergonomic_test_stub().await;
    let client = Client::for_test_server(&stub.url).with_codebase("c".into());
    let backend = LiveRestBackend::new(client, "c".into());

    let ts = r#"
const w: Places = find("my_crate::Widget");
w.members().filter(m => m.name === "draw").sigs();
w.hierarchy("up").sigs();
w.hierarchy().complete;
w.callGraph("in").sigs();
w.callGraph().edges.length;
w.callers();
w.impls();
find("crates/my-crate/src/ui.rs:1-4").lines();
find("crates/my-crate/src/ui.rs").members().lines();
find("crates/my-crate/src/");
help().includes("interface Places");
"#;
    let out = run_code(
        PathBuf::from(temp.path()),
        &backend,
        CodeRequest::new(ts.to_owned(), Some(12_000)),
        Vec::new(),
    )
    .await
    .expect("ergonomic run succeeds");

    assert!(
        out.text.contains("my_crate::ui::Widget::draw"),
        "{}",
        out.text
    );
    assert!(
        !out.text.contains("0 callers"),
        "live REST must not assert 0 callers: {}",
        out.text
    );
    assert!(out.text.contains("my_crate::ui::Base"), "{}", out.text);
    assert!(
        out.text.contains("w.hierarchy().complete = true"),
        "{}",
        out.text
    );
    assert!(
        out.text.contains("w.callGraph().edges.length = 1"),
        "{}",
        out.text
    );
    assert!(
        out.text.contains("is a type, not a function; try .refs()"),
        "{}",
        out.text
    );
    assert!(
        out.text
            .contains("is a concrete type; .impls() finds implementors of a trait/interface."),
        "{}",
        out.text
    );
    assert!(
        out.text.contains("3\tpub struct Widget;"),
        "explicit span .lines() should print range lines: {}",
        out.text
    );
    assert!(
        !out.text.contains("mod my_crate\n"),
        "duplicate ancestor namespace mod on same line must be dropped: {}",
        out.text
    );
    assert!(
        out.text.contains("crates/my-crate/src/a.rs  1 lines"),
        "directory with >3 files should list compactly: {}",
        out.text
    );
    assert!(
        out.text
            .contains("help().includes(\"interface Places\") = true"),
        "{}",
        out.text
    );
}

#[tokio::test]
async fn miss_hints_suggest_regex_for_literals_and_symbols_for_identifiers() {
    let temp = tempfile::tempdir().expect("tempdir");
    let fixture = temp.path().join("empty.json");
    std::fs::write(
        &fixture,
        r#"{"paths":[],"symbols":[],"refs":[],"meaning":{}}"#,
    )
    .expect("write fixture");
    let backend = FixtureBackend::load(&fixture, Duration::ZERO).expect("load fixture");

    let js = r#"
find("X-Custom-Header");
find("MissingType");
"#;
    let out = run_code(
        PathBuf::from(temp.path()),
        &backend,
        CodeRequest::new(js.to_owned(), None),
        Vec::new(),
    )
    .await
    .expect("miss hints succeed");

    assert!(
        out.text
            .contains("For literal text, use find(/X-Custom-Header/)."),
        "{}",
        out.text
    );
    assert!(
        out.text
            .contains("Try symbols(\"MissingType\") or find(/MissingType/)."),
        "{}",
        out.text
    );
}

#[tokio::test]
async fn kind_filter_matches_class_and_plural_aliases() {
    let temp = tempfile::tempdir().expect("tempdir");
    let src = temp.path().join("src");
    std::fs::create_dir_all(&src).expect("mkdir src");
    std::fs::write(src.join("ctrl.cs"), "public class SearchController {}\n")
        .expect("write ctrl.cs");
    let fixture = temp.path().join("class.json");
    std::fs::write(
        &fixture,
        r#"{
            "paths": ["src/ctrl.cs"],
            "symbols": [{
                "name": "SearchController",
                "owner": "",
                "qual": "App.SearchController",
                "kind": "class",
                "path": 0,
                "line": 1,
                "end": 1,
                "sig": "public class SearchController",
                "is_test": false,
                "parent": null
            }],
            "refs": [],
            "meaning": {}
        }"#,
    )
    .expect("write fixture");
    let backend = FixtureBackend::load(&fixture, Duration::ZERO).expect("load fixture");

    let js = r#"
find("SearchController").kind("class").length;
find("SearchController").kind("classes").length;
find("SearchController").kind("types").length;
"#;
    let out = run_code(
        PathBuf::from(temp.path()),
        &backend,
        CodeRequest::new(js.to_owned(), None),
        Vec::new(),
    )
    .await
    .expect("kind filter succeeds");

    assert!(
        out.text.contains("kind(\"class\").length = 1"),
        "{}",
        out.text
    );
    assert!(
        out.text.contains("kind(\"classes\").length = 1"),
        "{}",
        out.text
    );
    assert!(
        out.text.contains("kind(\"types\").length = 1"),
        "{}",
        out.text
    );
}

#[tokio::test]
async fn slice_chaining_unfiltered_repo_files_and_empty_query_guards_succeed() {
    let temp = tempfile::tempdir().expect("tempdir");
    let src = temp.path().join("src");
    std::fs::create_dir_all(&src).expect("mkdir src");
    std::fs::write(
        src.join("a.rs"),
        "fn alpha() {}\nfn beta() {}\nfn gamma() {}\n",
    )
    .expect("write a.rs");
    let fixture = temp.path().join("empty.json");
    std::fs::write(
        &fixture,
        r#"{"paths":[],"symbols":[],"refs":[],"meaning":{}}"#,
    )
    .expect("write fixture");
    let backend = FixtureBackend::load(&fixture, Duration::ZERO).expect("load fixture");

    let js = r#"
find(/fn \w+/).slice(-1).around(0);
symbols("", { mode: "substring" });
search("   ");
repo.files().total;
"#;
    let out = run_code(
        PathBuf::from(temp.path()),
        &backend,
        CodeRequest::new(js.to_owned(), None),
        Vec::new(),
    )
    .await
    .expect("hard-eval regression program succeeds");

    assert!(out.text.contains("fn gamma()"), "{}", out.text);
    assert!(!out.text.contains("TypeError"), "{}", out.text);
    assert!(
        out.text
            .contains("symbols(query) requires a non-empty query"),
        "{}",
        out.text
    );
    assert!(
        out.text
            .contains("search(query) requires a non-empty query."),
        "{}",
        out.text
    );
    assert!(out.text.contains("repo.files().total = 0"), "{}", out.text);
}

#[tokio::test]
async fn repo_tree_filters_by_prefix_and_max_depth_without_mutating_cache() {
    use super::backend::LiveRestBackend;
    use crate::client::Client;
    use crate::client::stub::{Reply, Stub};

    let tree_json = r#"[
        {
            "name": "crates",
            "path": "crates",
            "isDirectory": true,
            "children": [
                {
                    "name": "app",
                    "path": "crates/app",
                    "isDirectory": true,
                    "children": [
                        {
                            "name": "src",
                            "path": "crates/app/src",
                            "isDirectory": true,
                            "children": [
                                {"name": "lib.rs", "path": "crates/app/src/lib.rs", "isDirectory": false, "size": 42}
                            ]
                        },
                        {"name": "Cargo.toml", "path": "crates/app/Cargo.toml", "isDirectory": false, "size": 12}
                    ]
                },
                {"name": "app-extra", "path": "crates/app-extra", "isDirectory": true, "children": []}
            ]
        },
        {"name": "Cargo.toml", "path": "Cargo.toml", "isDirectory": false, "size": 10}
    ]"#;
    let stub = Stub::routes(vec![(
        "GET /v1/codebases/c/files/tree",
        Reply::ok(tree_json),
    )])
    .await;
    let temp = tempfile::tempdir().expect("tempdir");
    let client = Client::for_test_server(&stub.url).with_codebase("c".into());
    let backend = LiveRestBackend::new(client, "c".into());

    let ts = r#"
repo.tree("crates", 1);
repo.tree("crates", 1)[0].children.map(c => `${c.path}:${c.children.length}`);
repo.tree("./crates/app/").map(n => `${n.path}:${n.children.length}`);
repo.tree("crates/app/src");
repo.tree(0).map(n => `${n.path}:${n.children.length}`);
repo.tree({ path: "crates/app", maxDepth: 1 })[0].children.map(c => `${c.path}:${c.children.length}`);
repo.tree()[0].children[0].children[0].children[0].path;
repo.tree("crates/missing").length;
const hasTreeDecl = help().includes("tree(prefix?: string | number");
hasTreeDecl;
"#;
    let out = run_code(
        PathBuf::from(temp.path()),
        &backend,
        CodeRequest::new(ts.to_owned(), Some(8_000)),
        Vec::new(),
    )
    .await
    .expect("repo.tree filtering succeeds");

    assert!(
        out.text
            .contains("crates/\n  app/  (2 entries)\n  app-extra/"),
        "{}",
        out.text
    );
    assert!(
        out.text.contains("crates/app/src/\n  lib.rs  42B"),
        "{}",
        out.text
    );
    assert!(out.text.contains("crates/app:0"), "{}", out.text);
    assert!(out.text.contains("crates/app-extra:0"), "{}", out.text);
    assert!(out.text.contains("crates/app:2"), "{}", out.text);
    assert!(out.text.contains("crates/app/src/lib.rs"), "{}", out.text);
    assert!(out.text.contains("crates:0\nCargo.toml:0"), "{}", out.text);
    assert!(
        out.text
            .contains("crates/app/src:0\ncrates/app/Cargo.toml:0"),
        "{}",
        out.text
    );
    assert!(
        out.text
            .contains("repo.tree(\"crates/missing\").length = 0"),
        "{}",
        out.text
    );
    assert!(
        out.text
            .contains("repo.tree(\"crates/missing\") matched no path."),
        "{}",
        out.text
    );
    assert!(out.text.contains("hasTreeDecl = true"), "{}", out.text);
    assert_eq!(
        stub.request_lines().len(),
        1,
        "tree should only be fetched once across filtered calls"
    );
}

#[tokio::test]
async fn dry_fixes_preserve_zero_pad_hyphenated_line_col_type_alias_and_test_path_parity() {
    let temp = tempfile::tempdir().expect("tempdir");
    let src = temp.path().join("crates/my-crate/src");
    std::fs::create_dir_all(&src).expect("mkdir src");
    std::fs::write(src.join("ui.rs"), "line1\nline2\nline3\nline4\nline5\n").expect("write ui.rs");
    std::fs::write(src.join("Foo.Test.cs"), "class FooTest {}\n").expect("write Foo.Test.cs");

    let fixture = temp.path().join("kinds.json");
    std::fs::write(
        &fixture,
        r#"{
            "paths": ["crates/my-crate/src/ui.rs", "crates/my-crate/src/Foo.Test.cs"],
            "symbols": [{
                "name": "Alias",
                "owner": "",
                "qual": "my_crate::Alias",
                "kind": "type",
                "path": 0,
                "line": 1,
                "end": 1,
                "sig": "type Alias = usize;",
                "is_test": false,
                "parent": null
            }],
            "refs": [],
            "meaning": {}
        }"#,
    )
    .expect("write fixture");
    let backend = FixtureBackend::load(&fixture, Duration::ZERO).expect("load fixture");

    let js = r#"
const loc = find("crates/my-crate/src/ui.rs:2:5");
`${loc.line}-${loc.end}`;
find(/line3/).around(0);
find(/line/).first(0).length;
find("Alias").kind("type_alias").length;
find("crates/my-crate/src/Foo.Test.cs").isTest;
"#;
    let out = run_code(
        PathBuf::from(temp.path()),
        &backend,
        CodeRequest::new(js.to_owned(), None),
        Vec::new(),
    )
    .await
    .expect("dry regression program succeeds");

    assert!(
        out.text.contains("2-2"),
        "hyphenated path:line:col must not parse col as end line: {}",
        out.text
    );
    assert!(out.text.contains("3\tline3"), "{}", out.text);
    assert!(
        !out.text.contains("2\tline2"),
        ".around(0) must not coerce 0 to 3: {}",
        out.text
    );
    assert!(
        out.text.contains(".first(0).length = 0"),
        ".first(0) must return 0 items: {}",
        out.text
    );
    assert!(
        out.text.contains("kind(\"type_alias\").length = 1"),
        "{}",
        out.text
    );
    assert!(
        out.text.contains("Foo.Test.cs\").isTest = true"),
        "case-insensitive .Test.cs must match Rust is_test_path: {}",
        out.text
    );
}

#[test]
fn cooperative_cancellation_interrupts_quickjs_immediately() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use super::js;
    use super::local::LocalTree;
    use super::model::GraphCache;

    let temp = tempfile::tempdir().expect("tempdir");
    let local = LocalTree::open(temp.path().to_path_buf());
    let cancelled = Arc::new(AtomicBool::new(false));
    let trigger = Arc::clone(&cancelled);
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(40));
        trigger.store(true, Ordering::Relaxed);
    });

    let started = Instant::now();
    let (pass, _, _) = js::run_pass(
        "while (true) {}",
        3_000,
        0,
        Duration::from_secs(5),
        &cancelled,
        GraphCache::default(),
        local,
    );
    handle.join().expect("canceller thread");

    assert!(
        started.elapsed() < Duration::from_secs(2),
        "cancellation should interrupt far before the 3 s pass timeout: {:?}",
        started.elapsed()
    );
    assert!(
        pass.failure
            .as_deref()
            .is_some_and(|message| message.contains("interrupted")),
        "expected interrupted failure, got {:?}",
        pass.failure
    );
}

fn percentile(values: &[u64], pct: usize) -> u64 {
    if values.is_empty() {
        return 0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let idx = (sorted.len().saturating_sub(1) * pct) / 100;
    sorted[idx]
}

fn normalize_bench_output(text: &str) -> String {
    text.lines()
        .map(|line| line.split(" Similar:").next().unwrap_or(line).trim_end())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

fn print_metric_row(label: &str, values: &[u64]) {
    println!(
        "{label:<11} p50={} p90={} max={}",
        percentile(values, 50),
        percentile(values, 90),
        percentile(values, 100),
    );
}

#[tokio::test]
#[ignore = "reads exported benchmark fixtures from SEMCTX_CODE_BENCH_DIR"]
async fn replay_benchmark_matches_reference_programs() {
    #[derive(serde::Deserialize)]
    struct SavedProgram {
        repo: String,
        task: String,
        js: String,
        budget: Option<u32>,
        ref_out: String,
    }

    let dir = PathBuf::from(
        std::env::var("SEMCTX_CODE_BENCH_DIR")
            .expect("set SEMCTX_CODE_BENCH_DIR to run the replay benchmark"),
    );
    let load_start = std::time::Instant::now();
    let semctl_backend = FixtureBackend::load(&dir.join("semctl.fixture.json"), Duration::ZERO)
        .expect("load semctl fixture");
    let reify_backend = FixtureBackend::load(&dir.join("reify.fixture.json"), Duration::ZERO)
        .expect("load reify fixture");
    let load_ms = load_start.elapsed().as_millis();

    let progs: Vec<SavedProgram> = serde_json::from_slice(
        &std::fs::read(dir.join("programs194.json")).expect("read programs194.json"),
    )
    .expect("parse programs194.json");

    let mut exact_matches = 0usize;
    let mut js_errors = 0usize;
    let mut rounds = Vec::with_capacity(progs.len());
    let mut lookups = Vec::with_capacity(progs.len());
    let mut wire_bytes = Vec::with_capacity(progs.len());
    let mut js_ms = Vec::with_capacity(progs.len());
    let mut total_ms = Vec::with_capacity(progs.len());
    let mut diffs = Vec::new();

    for (idx, prog) in progs.iter().enumerate() {
        let (backend, root) = if prog.repo == "semctl" {
            (&semctl_backend, dir.join("semctl"))
        } else {
            (&reify_backend, dir.join("reify"))
        };
        let out = run_code(
            root,
            backend,
            CodeRequest::new(prog.js.clone(), prog.budget),
            Vec::new(),
        )
        .await
        .expect("run_code succeeds");

        let got = normalize_bench_output(&out.text);
        let want = normalize_bench_output(&prog.ref_out);
        if got == want {
            exact_matches += 1;
        } else if diffs.len() < 12 {
            diffs.push((
                idx,
                prog.repo.clone(),
                prog.task.clone(),
                prog.js.clone(),
                got,
                want,
            ));
        }
        if out.text.starts_with("SyntaxError:")
            || out.text.starts_with("TypeError:")
            || out.text.starts_with("ReferenceError:")
            || out.text.starts_with("RuntimeLimit")
        {
            js_errors += 1;
        }
        rounds.push(out.metrics.rounds as u64);
        lookups.push(out.metrics.lookups as u64);
        wire_bytes.push(out.metrics.wire_bytes as u64);
        js_ms.push(out.metrics.js_ms);
        total_ms.push(out.metrics.total_ms);
    }

    println!("fixtures loaded in {load_ms} ms");
    println!(
        "programs: {} | exact_parity: {}/{} | js_errors: {}",
        progs.len(),
        exact_matches,
        progs.len(),
        js_errors
    );
    print_metric_row("rounds:", &rounds);
    print_metric_row("lookups:", &lookups);
    print_metric_row("wire_bytes:", &wire_bytes);
    print_metric_row("js_ms:", &js_ms);
    print_metric_row("total_ms:", &total_ms);
    for (idx, repo, task, js, got, want) in diffs {
        println!(
            "\n--- DIFF #{idx} [{repo}/{task}] ---\nJS: {}",
            js.replace('\n', " ")
        );
        println!(
            "GOT  ({}c): {}",
            got.len(),
            got.chars().take(300).collect::<String>()
        );
        println!(
            "WANT ({}c): {}",
            want.len(),
            want.chars().take(300).collect::<String>()
        );
    }
}

#[tokio::test]
async fn impls_skip_derive_lines_and_repo_files_renders_compactly() {
    let temp = tempfile::tempdir().expect("tempdir");
    let src = temp.path().join("src");
    std::fs::create_dir_all(&src).expect("mkdir src");
    std::fs::write(
        src.join("lib.rs"),
        "pub trait Pass {}\n#[derive(Debug)]\npub struct Alpha;\nimpl Pass for Alpha {}\n#[derive(Debug)]\npub struct Beta;\n",
    )
    .expect("write lib.rs");
    let fixture = temp.path().join("impls.json");
    let json = r#"{
        "paths": ["src/lib.rs"],
        "symbols": [
            {"name":"Pass","owner":"","qual":"Pass","kind":"trait","path":0,"line":1,"end":1,"sig":"pub trait Pass","is_test":false,"parent":null},
            {"name":"Alpha","owner":"","qual":"Alpha","kind":"struct","path":0,"line":2,"end":3,"sig":"pub struct Alpha","is_test":false,"parent":null,"impls":[0]},
            {"name":"Beta","owner":"","qual":"Beta","kind":"struct","path":0,"line":5,"end":6,"sig":"pub struct Beta","is_test":false,"parent":null,"impls":[0]}
        ],
        "refs": [[0, 0, 4, null, false]],
        "meaning": {}
    }"#;
    std::fs::write(&fixture, json).expect("write fixture");
    let backend = FixtureBackend::load(&fixture, Duration::ZERO).expect("load fixture");

    let js = "find(\"Pass\").impls().sigs(); repo.files()";
    let out = run_code(
        PathBuf::from(temp.path()),
        &backend,
        CodeRequest::new(js.to_owned(), None),
        Vec::new(),
    )
    .await
    .expect("run_code succeeds");

    assert!(out.text.contains("impl Pass for Alpha"), "{}", out.text);
    assert!(out.text.contains("pub struct Beta"), "{}", out.text);
    assert!(!out.text.contains("#[derive(Debug)]"), "{}", out.text);
    assert!(out.text.contains("// 0 files (total 0)"), "{}", out.text);
    assert!(!out.text.contains("content_hash"), "{}", out.text);
}
