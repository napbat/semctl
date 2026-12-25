//! Unit tests for [`super::LiveRestBackend`].

use std::collections::BTreeSet;

use super::{LiveRestBackend, extract_sig_and_kind};
use crate::client::Client;
use crate::client::stub::{Reply, Stub};
use crate::code::backend::CodeBackend;
use crate::code::model::{BatchQuery, LookupKey, SymbolSearchSpec};
use crate::query::ToolError;

#[test]
fn extract_sig_skips_doc_comments_and_refines_block_kind() {
    let snippet = "/// Runs the job.\n#[inline]\npub(crate) async fn run_job() -> Result<()> {";
    let (sig, kind) = extract_sig_and_kind(snippet, "block");
    assert_eq!(sig, "pub(crate) async fn run_job() -> Result<()> {");
    assert_eq!(kind, "fn");

    for (raw_snippet, raw_kind, expected_kind) in [
        (
            "internal static class NativeSemanticSearch",
            "container",
            "class",
        ),
        (
            "public async Task<IReadOnlyList<GrepMatchDto>> GrepAsync(CodebaseGrepRequest request)",
            "block",
            "fn",
        ),
        (
            "private IReadOnlyList<SearchResultDto> Report(SearchOutcome outcome)",
            "block",
            "fn",
        ),
        ("static MBA: CorePass = CorePass {", "block", "static"),
        (
            "public const string ContentBudget = \"content-budget\";",
            "block",
            "const",
        ),
    ] {
        let (_, inferred) = extract_sig_and_kind(raw_snippet, raw_kind);
        assert_eq!(inferred, expected_kind, "{raw_snippet}");
    }
}

#[tokio::test]
async fn live_backend_batches_names_resolves_callers_imports_and_outline_nesting() {
    let batch_json = r#"[
        {"symbol":"alpha","hits":[{"domainId":"code","id":"1","score":1.0,"path":"src/a.rs","snippetLineStart":1,"snippetLineEnd":3,"symbol":"alpha","qualifiedSymbol":"crate::alpha","kind":"block","snippet":"fn alpha() {}"}]},
        {"symbol":"beta","hits":[{"domainId":"code","id":"2","score":1.0,"path":"src/b.rs","snippetLineStart":1,"snippetLineEnd":3,"symbol":"beta","qualifiedSymbol":"crate::beta","kind":"block","snippet":"fn beta() {}"}]}
    ]"#;
    let who_calls_json = r#"[{
        "domainId":"code","id":"3","score":1.0,"path":"src/main.rs",
        "snippetLineStart":10,"snippetLineEnd":15,"symbol":"main",
        "qualifiedSymbol":"crate::main","kind":"block","snippet":"fn main() {}"
    }]"#;
    let imports_rows = r#"[{"from":"src/main.rs","to":"src/a.rs","importPath":"crate::a"}]"#;
    let outline_json = r#"{
        "path":"src/a.rs",
        "entries":[
            {"chunkId":"c1","nameRange":{"start":{"line":1,"column":1,"columnUtf16":1,"byte":0},"end":{"line":1,"column":5,"columnUtf16":5,"byte":4}},"range":{"start":{"line":1,"column":1,"columnUtf16":1,"byte":0},"end":{"line":10,"column":1,"columnUtf16":1,"byte":90}},"kind":"container","symbol":"Foo","qualifiedSymbol":"crate::Foo","symbolKind":"struct","depth":0},
            {"chunkId":"c2","nameRange":{"start":{"line":2,"column":5,"columnUtf16":5,"byte":14},"end":{"line":2,"column":8,"columnUtf16":8,"byte":17}},"range":{"start":{"line":2,"column":5,"columnUtf16":5,"byte":14},"end":{"line":2,"column":12,"columnUtf16":12,"byte":21}},"kind":"field","symbol":"bar","qualifiedSymbol":"crate::Foo::bar","symbolKind":"field","depth":1}
        ]
    }"#;
    let stub = Stub::routes(vec![
        ("POST /v1/codebases/c/graph/batch", Reply::ok(batch_json)),
        (
            "GET /v1/codebases/c/graph/who-calls",
            Reply::ok(who_calls_json),
        ),
        (
            "GET /v1/codebases/c/graph/imports",
            Reply::cursor_page(imports_rows, Some(1), None),
        ),
        ("GET /v1/codebases/c/graph/outline", Reply::ok(outline_json)),
    ])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("c".into());
    let backend = LiveRestBackend::new(client, "c".into());

    let resp = backend
        .fetch_batch(BatchQuery {
            lookups: BTreeSet::from([
                LookupKey::ByName("alpha".into()),
                LookupKey::ByName("beta".into()),
                LookupKey::Callers("crate::alpha".into()),
                LookupKey::FileImports("src/main.rs".into()),
                LookupKey::ByFile("src/a.rs".into()),
            ]),
            dirty_files: Vec::new(),
            snapshot_pin: None,
        })
        .await
        .expect("batch succeeds");

    assert_eq!(resp.by_name.get("alpha").unwrap().syms.len(), 1);
    assert_eq!(resp.by_name.get("beta").unwrap().syms.len(), 1);
    let callers = resp.callers.get("crate::alpha").unwrap();
    assert!(callers.supported);
    assert_eq!(callers.callers.len(), 1);
    assert_eq!(callers.callers[0].caller.qual, "crate::main");
    let imports = resp.file_imports.get("src/main.rs").unwrap();
    assert!(imports.supported);
    assert_eq!(imports.edges.len(), 1);
    assert_eq!(imports.edges[0].to, "src/a.rs");
    let outline = resp.by_file.get("src/a.rs").unwrap();
    assert_eq!(outline.len(), 2);
    assert_eq!(outline[0].children_ids, vec!["crate::Foo::bar".to_owned()]);
    assert_eq!(outline[1].parent_id.as_deref(), Some("crate::Foo"));
}

#[tokio::test]
async fn live_backend_fetches_callees_and_call_path_and_tracks_wire_bytes() {
    let trace_json = r#"{
        "definition": [],
        "callers": [],
        "callees": [{
            "domainId": "code",
            "id": "1",
            "score": 1.0,
            "path": "src/worker.rs",
            "snippetLineStart": 10,
            "snippetLineEnd": 20,
            "symbol": "step",
            "qualifiedSymbol": "crate::worker::step",
            "kind": "block",
            "snippet": "/// One step.\nfn step() {}"
        }]
    }"#;
    let call_path_json = r#"[{
        "domainId": "code",
        "id": "2",
        "score": 1.0,
        "path": "src/main.rs",
        "snippetLineStart": 1,
        "snippetLineEnd": 5,
        "symbol": "main",
        "qualifiedSymbol": "crate::main",
        "kind": "block",
        "snippet": "fn main() {}"
    }]"#;
    let stub = Stub::routes(vec![
        ("GET /v1/codebases/c/graph/trace", Reply::ok(trace_json)),
        (
            "GET /v1/codebases/c/graph/call-path",
            Reply::ok(call_path_json),
        ),
    ])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("c".into());
    let backend = LiveRestBackend::new(client, "c".into());

    let resp = backend
        .fetch_batch(BatchQuery {
            lookups: BTreeSet::from([
                LookupKey::RefsFrom("crate::main".into()),
                LookupKey::CallPath {
                    from: "crate::main".into(),
                    to: "crate::worker::step".into(),
                },
            ]),
            dirty_files: Vec::new(),
            snapshot_pin: None,
        })
        .await
        .expect("batch succeeds");

    assert!(resp.wire_bytes > 0);
    let refs = resp.refs_from.get("crate::main").expect("refs_from entry");
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].sym_id, "crate::worker::step");
    let callee = resp
        .symbols
        .get("crate::worker::step")
        .expect("side-loaded callee symbol");
    assert_eq!(callee.kind, "fn");
    assert_eq!(callee.sig, "fn step() {}");
    let chain = resp
        .call_paths
        .get(&("crate::main".into(), "crate::worker::step".into()))
        .and_then(Option::as_ref)
        .expect("call path resolved");
    assert_eq!(chain.len(), 1);
    assert_eq!(chain[0].kind, "fn");
}

#[tokio::test]
async fn live_backend_filters_nested_locals_on_type_members_and_expands_fn_kind() {
    let members_json = r#"[
        {"codebaseId":"c","path":"src/tools.cs","nameRange":{"start":{"line":10,"column":1,"columnUtf16":1,"byte":0},"end":{"line":10,"column":5,"columnUtf16":5,"byte":4}},"range":{"start":{"line":10,"column":1,"columnUtf16":1,"byte":0},"end":{"line":20,"column":1,"columnUtf16":1,"byte":40}},"name":"SearchAsync","qualifiedName":"App.McpTools::SearchAsync","kind":"method","project":"app","language":"csharp","score":100},
        {"codebaseId":"c","path":"src/tools.cs","nameRange":{"start":{"line":10,"column":15,"columnUtf16":15,"byte":14},"end":{"line":10,"column":19,"columnUtf16":19,"byte":18}},"range":{"start":{"line":10,"column":15,"columnUtf16":15,"byte":14},"end":{"line":10,"column":19,"columnUtf16":19,"byte":18}},"name":"args","qualifiedName":"App.McpTools::SearchAsync::args","kind":"param","project":"app","language":"csharp","score":90}
    ]"#;
    let stub = Stub::routes(vec![(
        "GET /v1/codebases/c/graph/symbols",
        Reply::ok(members_json),
    )])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("c".into());
    let backend = LiveRestBackend::new(client, "c".into());

    let resp = backend
        .fetch_batch(BatchQuery {
            lookups: BTreeSet::from([
                LookupKey::TypeMembers("App.McpTools".into()),
                LookupKey::SymbolSearch(SymbolSearchSpec {
                    query: "Search".into(),
                    mode: "Substring".into(),
                    kinds: vec!["fn".into()],
                    path_prefix: None,
                    project: None,
                    language: None,
                    limit: 10,
                }),
            ]),
            dirty_files: Vec::new(),
            snapshot_pin: None,
        })
        .await
        .expect("batch succeeds");

    let members = resp.type_members.get("App.McpTools").expect("type members");
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].name, "SearchAsync");

    let requests = stub.request_lines();
    assert!(
        requests
            .iter()
            .any(|r| r.contains("kinds=function&kinds=method")),
        "expected fn kind alias expansion in {requests:?}"
    );
}

#[tokio::test]
async fn live_backend_coalesces_symbol_and_refs_to_lookups_into_graph_batch() {
    let batch_json = r#"[
        {"symbol":"crate::a","hits":[{"domainId":"code","id":"1","score":1.0,"path":"src/a.rs","snippetLineStart":1,"snippetLineEnd":3,"symbol":"a","qualifiedSymbol":"crate::a","kind":"block","snippet":"fn a() {}"}]},
        {"symbol":"crate::b","hits":[{"domainId":"code","id":"2","score":1.0,"path":"src/b.rs","snippetLineStart":5,"snippetLineEnd":5,"symbol":"b","qualifiedSymbol":"crate::b","kind":"block","snippet":"a();","enclosingSymbol":"crate::caller"}]}
    ]"#;
    let stub = Stub::routes(vec![(
        "POST /v1/codebases/c/graph/batch",
        Reply::ok(batch_json),
    )])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("c".into());
    let backend = LiveRestBackend::new(client, "c".into());

    let resp = backend
        .fetch_batch(BatchQuery {
            lookups: BTreeSet::from([
                LookupKey::Symbol("crate::a".into()),
                LookupKey::Symbol("crate::missing".into()),
                LookupKey::RefsTo("crate::a".into()),
                LookupKey::RefsTo("crate::b".into()),
            ]),
            dirty_files: Vec::new(),
            snapshot_pin: None,
        })
        .await
        .expect("coalesced batch succeeds");

    assert!(resp.symbols.contains_key("crate::a"));
    assert!(!resp.symbols.contains_key("crate::missing"));
    assert_eq!(resp.refs_to.get("crate::b").unwrap().refs.len(), 1);
    assert_eq!(
        resp.refs_to.get("crate::b").unwrap().refs[0]
            .from_id
            .as_deref(),
        Some("crate::caller")
    );
    let requests = stub.request_lines();
    assert_eq!(
        requests.len(),
        2,
        "expected exactly 2 POST /graph/batch requests (symbols + refs): {requests:?}"
    );
    assert!(
        requests
            .iter()
            .all(|line| line.starts_with("POST /v1/codebases/c/graph/batch")),
        "{requests:?}"
    );
}

#[tokio::test]
async fn live_backend_similar_names_ranks_non_test_symbols_ahead_of_tests() {
    let span = r#""nameRange":{"start":{"line":10,"column":1,"columnUtf16":1,"byte":0},"end":{"line":10,"column":5,"columnUtf16":5,"byte":4}},"range":{"start":{"line":10,"column":1,"columnUtf16":1,"byte":0},"end":{"line":20,"column":1,"columnUtf16":1,"byte":40}}"#;
    let similar_json = format!(
        r#"[
            {{"codebaseId":"c","path":"crates/reify-mcp/src/jobs.rs",{span},"name":"job_id","qualifiedName":"reify_mcp::jobs::wait_for_job::job_id","kind":"param","project":"reify","language":"rust","score":99}},
            {{"codebaseId":"c","path":"crates/reify-mcp/tests/jobs.rs",{span},"name":"a_job_wait_ends_at_the_cancel_of_the_job_in_a_workspace","qualifiedName":"reify_mcp::jobs::a_job_wait_ends_at_the_cancel_of_the_job_in_a_workspace","kind":"function","project":"reify","language":"rust","score":95}},
            {{"codebaseId":"c","path":"crates/reify-daemon/src/snippets.rs",{span},"name":"the_inputs_of_an_action_are_checked_and_a_failed_request_raises","qualifiedName":"reify_daemon::snippets::the_inputs_of_an_action_are_checked_and_a_failed_request_raises","kind":"function","project":"reify","language":"rust","score":90}},
            {{"codebaseId":"c","path":"crates/reify-mcp/src/jobs.rs",{span},"name":"wait_for_job","qualifiedName":"reify_mcp::jobs::wait_for_job","kind":"function","project":"reify","language":"rust","score":85}},
            {{"codebaseId":"c","path":"crates/reify-mcp/src/jobs.rs",{span},"name":"JobWaiter","qualifiedName":"reify_mcp::jobs::JobWaiter","kind":"struct","project":"reify","language":"rust","score":80}}
        ]"#
    );
    let stub = Stub::routes(vec![
        ("GET /v1/codebases/c/graph/definitions", Reply::ok("[]")),
        (
            "GET /v1/codebases/c/graph/symbols",
            Reply::ok(&similar_json),
        ),
    ])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("c".into());
    let backend = LiveRestBackend::new(client, "c".into());

    let resp = backend
        .fetch_batch(BatchQuery {
            lookups: BTreeSet::from([LookupKey::ByName("job_wait".into())]),
            dirty_files: Vec::new(),
            snapshot_pin: None,
        })
        .await
        .expect("similar lookup succeeds");

    let names: Vec<&str> = resp
        .by_name
        .get("job_wait")
        .expect("entry present")
        .similar
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec![
            "wait_for_job",
            "JobWaiter",
            "the_inputs_of_an_action_are_checked_and_a_failed_request_raises",
            "a_job_wait_ends_at_the_cancel_of_the_job_in_a_workspace",
        ],
    );
}

#[tokio::test]
async fn live_backend_reads_v07_catalog_stats_cursor_files_and_external_links() {
    let summary_json = r#"{"id":"c","slug":"c","displayName":"C","remoteUrl":null,"sourceKind":"Local","visibility":"Personal","revision":"rev-7","graphGeneration":3,"graphMaterializedGeneration":3,"graphFresh":true}"#;
    let stats_json = r#"{"embeddedFiles":40,"skippedFiles":2,"failedFiles":1,"pendingFiles":3,"indexedBytes":8192}"#;
    let files_page_0 = r#"[{"path":"src/a.rs","size":10,"status":"Embedded"}]"#;
    let files_page_1 =
        r#"[{"path":"src/b.rs","size":20,"status":"Skipped","skipReason":"BuildOutput"}]"#;
    let links_rows = r#"[{"fromFile":"src/a.rs","importPath":"serde","ecosystem":"cargo","targetPackage":"serde","descriptor":"serde#","targetCodebaseId":"cb-serde","targetFile":"src/lib.rs","targetName":"Serialize","confidence":100}]"#;
    let stub = Stub::routes(vec![
        ("GET /v1/codebases/c/stats", Reply::ok(stats_json)),
        ("GET /v1/codebases/c/versions", Reply::ok("[]")),
        (
            "GET /v1/codebases/c/files?pageSize=1&path=src%2F&cursor=src%2Fa.rs",
            Reply::cursor_page(files_page_1, Some(2), None),
        ),
        (
            "GET /v1/codebases/c/files?pageSize=1&path=src%2F",
            Reply::cursor_page(files_page_0, Some(2), Some("src/a.rs")),
        ),
        (
            "GET /v1/codebases/c/graph/external-links",
            Reply::page(links_rows, 1),
        ),
        ("GET /v1/codebases/c", Reply::ok(summary_json)),
    ])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("c".into());
    let backend = LiveRestBackend::new(client, "c".into());

    let resp = backend
        .fetch_batch(BatchQuery {
            lookups: BTreeSet::from([
                LookupKey::Status,
                LookupKey::ServerFiles {
                    filter: Some("src/".into()),
                    page: 1,
                    page_size: 1,
                },
                LookupKey::ExternalLinks(None),
            ]),
            dirty_files: Vec::new(),
            snapshot_pin: None,
        })
        .await
        .expect("v0.7 endpoints succeed");

    let status = resp.status.expect("status");
    assert_eq!(
        (
            status.embedded_files,
            status.skipped_files,
            status.failed_files,
            status.pending_files,
        ),
        (40, 2, 1, 3)
    );
    let page = resp
        .server_files
        .get(&(Some("src/".into()), 1, 1))
        .expect("cursor page 1");
    assert_eq!(page.total, 2);
    assert_eq!(page.files.len(), 1);
    assert_eq!(page.files[0].path, "src/b.rs");
    assert_eq!(page.files[0].status, "skipped");
    let links = resp.external_links.get(&None).expect("external links");
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].import_path, "serde");
}

#[tokio::test]
async fn meaning_search_reuses_hit_symbols_without_outline_fanout_and_marks_inline_tests() {
    let temp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(temp.path().join("src/ipc")).expect("mkdir");
    std::fs::write(
        temp.path().join("src/ipc/unix.rs"),
        "pub fn connect() {}\n#[cfg(test)] mod tests { fn check_handshake() {} }\n",
    )
    .expect("write unix.rs");
    std::fs::write(
        temp.path().join("docs.md"),
        "# Access Policy\nWorking copies stay isolated.\n",
    )
    .expect("write docs.md");

    let search_json = r##"[
        {"domainId":"code","id":"1","score":0.95,"path":"src/ipc/unix.rs","snippetLineStart":1,"snippetLineEnd":1,"symbol":"connect","qualifiedSymbol":"crate::ipc::unix::connect","kind":"block","snippet":"pub fn connect() {}"},
        {"domainId":"code","id":"2","score":0.90,"path":"src/ipc/unix.rs","snippetLineStart":2,"snippetLineEnd":2,"symbol":"check_handshake","qualifiedSymbol":"crate::ipc::unix::tests::check_handshake","kind":"block","snippet":"fn check_handshake() {}"},
        {"domainId":"docs","id":"3","score":0.85,"path":"docs.md","snippetLineStart":1,"snippetLineEnd":2,"symbol":"Access Policy","qualifiedSymbol":"docs::Access Policy","kind":"section","snippet":"# Access Policy"}
    ]"##;
    // Deliberately omit `/graph/outline`, `/graph/references`, and
    // `/graph/who-calls`: semantic search hits must render in one round without
    // outline, badge, or Markdown-section caller fan-out.
    let stub = Stub::routes(vec![("POST /v1/search", Reply::ok(search_json))]).await;
    let client = Client::for_test_server(&stub.url).with_codebase("c".into());
    let backend = LiveRestBackend::new(client, "c".into());

    let out = crate::code::run_code(
        temp.path().to_path_buf(),
        &backend,
        crate::code::model::CodeRequest::new(
            r#"find("daemon socket handshake").not("tests"); find("daemon socket handshake").filter(p => p.kind === "section").callers()"#.to_owned(),
            None,
        ),
        Vec::new(),
    )
    .await
    .expect("run_code succeeds without outline or doc-section caller fan-out");

    assert!(
        out.text.contains("crate::ipc::unix::connect"),
        "{}",
        out.text
    );
    assert!(
        !out.text.contains("check_handshake"),
        "inline mod tests symbol must be excluded by .not(\"tests\"): {}",
        out.text
    );
    assert!(out.text.contains("none"), "{}", out.text);
}

#[tokio::test]
async fn impls_refs_callees_and_large_type_lists_avoid_redundant_graph_fanout() {
    let temp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(temp.path().join("src")).expect("mkdir");
    std::fs::write(
        temp.path().join("src/lib.rs"),
        "pub trait Handler {}\npub struct Alpha;\nimpl Handler for Alpha {}\npub fn caller() { work(); }\npub fn work() {}\n",
    )
    .expect("write lib.rs");
    for i in 0..8 {
        std::fs::write(
            temp.path().join(format!("src/h{i}.rs")),
            format!("pub struct Impl{i};\nimpl Handler for Impl{i} {{}}\n"),
        )
        .expect("write impl file");
    }

    let handler_def = r#"[{"domainId":"code","id":"h","score":1.0,"path":"src/lib.rs","snippetLineStart":1,"snippetLineEnd":1,"symbol":"Handler","qualifiedSymbol":"crate::Handler","kind":"container","snippet":"pub trait Handler {}"}]"#;
    let caller_def = r#"[{"domainId":"code","id":"c","score":1.0,"path":"src/lib.rs","snippetLineStart":4,"snippetLineEnd":4,"symbol":"caller","qualifiedSymbol":"crate::caller","kind":"block","snippet":"pub fn caller() { work(); }"}]"#;
    let mut impl_entries = vec![
        r#"{"domainId":"code","id":"fake","score":1.0,"path":"src/lib.rs","snippetLineStart":2,"snippetLineEnd":2,"symbol":"FakeHost","qualifiedSymbol":"crate::tests::FakeHost","kind":"container","snippet":"struct FakeHost;"}"#.to_owned(),
    ];
    let mut ref_entries = Vec::new();
    for i in 0..8 {
        impl_entries.push(format!(
            r#"{{"domainId":"code","id":"i{i}","score":1.0,"path":"src/h{i}.rs","snippetLineStart":1,"snippetLineEnd":1,"symbol":"Impl{i}","qualifiedSymbol":"crate::h{i}::Impl{i}","kind":"container","snippet":"pub struct Impl{i};"}}"#
        ));
        ref_entries.push(format!(
            r#"{{"domainId":"code","id":"r{i}","score":1.0,"path":"src/h{i}.rs","snippetLineStart":2,"snippetLineEnd":2,"symbol":"Impl{i}","qualifiedSymbol":"crate::h{i}::Impl{i}","enclosingSymbol":"crate::h{i}::Impl{i}","kind":"block","snippet":"impl Handler for Impl{i} {{}}"}}"#
        ));
    }
    let impls_json = format!("[{}]", impl_entries.join(","));
    let refs_json = format!("[{}]", ref_entries.join(","));
    let mut batch_entries = vec![
        format!(r#"{{"symbol":"Handler","hits":{handler_def}}}"#),
        format!(r#"{{"symbol":"caller","hits":{caller_def}}}"#),
    ];
    for i in 0..8 {
        batch_entries.push(format!(r#"{{"symbol":"crate::h{i}::Impl{i}","hits":[]}}"#));
    }
    let batch_json = format!("[{}]", batch_entries.join(","));
    let trace_json = r#"{"definition":[],"callers":[],"callees":[{"domainId":"code","id":"w","score":1.0,"path":"src/lib.rs","snippetLineStart":5,"snippetLineEnd":5,"symbol":"work","qualifiedSymbol":"crate::work","kind":"block","snippet":"pub fn work() {}"}]}"#;

    // Deliberately omit `/graph/outline`, `/graph/symbols` (TypeMembers), and
    // per-type `/graph/definitions?symbol=Impl*` routes: none may be requested.
    let stub = Stub::routes(vec![
        (
            "GET /v1/codebases/c/graph/implementations?symbol=crate%3A%3AHandler",
            Reply::ok(&impls_json),
        ),
        (
            "GET /v1/codebases/c/graph/references?symbol=crate%3A%3AHandler",
            Reply::ok(&refs_json),
        ),
        (
            "GET /v1/codebases/c/graph/references?symbol=crate%3A%3Awork",
            Reply::ok("[]"),
        ),
        ("POST /v1/codebases/c/graph/batch", Reply::ok(&batch_json)),
        (
            "GET /v1/codebases/c/graph/trace?symbol=crate%3A%3Acaller",
            Reply::ok(trace_json),
        ),
    ])
    .await;
    let client = Client::for_test_server(&stub.url).with_codebase("c".into());
    let backend = LiveRestBackend::new(client, "c".into());

    let out = crate::code::run_code(
        temp.path().to_path_buf(),
        &backend,
        crate::code::model::CodeRequest::new(
            r#"find("Handler").impls().not("tests"); find("Handler").refs(); find("caller").callees()"#.to_owned(),
            None,
        ),
        Vec::new(),
    )
    .await
    .expect("run_code succeeds with zero ByName/outline/TypeMembers/concrete-impls fan-out");

    assert!(out.text.contains("crate::h0::Impl0"), "{}", out.text);
    assert!(
        !out.text.contains("FakeHost"),
        "inline test module implementor must be filtered out: {}",
        out.text
    );
    assert!(out.text.contains("crate::work"), "{}", out.text);
}

const FULL_STATS: &str = r#"{"embeddedFiles":40,"skippedFiles":2,"failedFiles":1,"pendingFiles":0,"indexedBytes":8192,"activeJob":null}"#;
const CANONICAL_SUMMARY: &str = r#"{"id":"c","slug":"c","revision":"old","graphGeneration":3,"graphMaterializedGeneration":2,"graphFresh":false}"#;
const TWO_COPIES: &str = r#"[{"id":"v-main","sourceId":"server","isCanonical":true,"revision":"old","files":9,"published":true},{"id":"v-mine","sourceId":"mine","isCanonical":false,"revision":"new","files":43,"published":true}]"#;

fn checkout_backend(stub: &Stub) -> LiveRestBackend<'static> {
    let client = Client::for_test_server(&stub.url)
        .with_codebase("c".into())
        .with_test_checkout("status-checkout".into(), "mine");
    LiveRestBackend::new(client, "c".into())
}

fn only(key: LookupKey) -> BatchQuery {
    BatchQuery {
        lookups: BTreeSet::from([key]),
        ..BatchQuery::default()
    }
}

#[tokio::test]
async fn the_status_describes_the_copy_of_this_checkout() {
    let stub = Stub::routes(vec![
        ("GET /v1/codebases/c/versions", Reply::ok(TWO_COPIES)),
        (
            "GET /v1/codebases/c/stats?versionId=v-mine",
            Reply::ok(FULL_STATS),
        ),
        ("GET /v1/codebases/c", Reply::ok(CANONICAL_SUMMARY)),
    ])
    .await;
    let response = checkout_backend(&stub)
        .fetch_batch(only(LookupKey::Status))
        .await
        .expect("the status answers");
    let status = response.status.expect("status");
    assert_eq!(status.copy.as_deref(), Some("v-mine"));
    assert_eq!(status.revision.as_deref(), Some("new"));
    assert!(status.graph_fresh);
    assert_eq!(status.graph_generation, None, "it is of the other copy");
    assert_eq!((status.embedded_files, status.failed_files), (40, 1));
    assert_eq!(status.sync, None, "no coordinator serves the checkout");
}

#[tokio::test]
async fn a_status_without_file_counts_or_copies_is_an_error() {
    for missing in ["stats", "versions"] {
        let mut routes = vec![("GET /v1/codebases/c", Reply::ok(CANONICAL_SUMMARY))];
        let broken = Reply::gateway("500 Internal Server Error");
        let (stats, versions) = if missing == "stats" {
            (broken, Reply::ok(TWO_COPIES))
        } else {
            (Reply::ok(FULL_STATS), broken)
        };
        routes.insert(0, ("GET /v1/codebases/c/stats", stats));
        routes.insert(0, ("GET /v1/codebases/c/versions", versions));
        let stub = Stub::routes(routes).await;
        let result = checkout_backend(&stub)
            .fetch_batch(only(LookupKey::Status))
            .await;
        assert!(result.is_err(), "{missing}: {result:?}");
    }
}

fn plan_json(applicable: bool) -> String {
    let (files, refusals, sites) = if applicable {
        (
            r#"[{"path":"src/a.rs","preimageHash":"p","edits":[{"start":0,"end":1,"replacement":""}],"expectedPostimageHash":"q"}]"#,
            "[]",
            "[]",
        )
    } else {
        (
            "[]",
            r#"["uncertain_references: a site is not bound"]"#,
            r#"[{"path":"src/a.rs","category":"unresolved","reason":"dynamic","range":{"start":{"line":2,"column":3,"columnUtf16":3,"byte":9},"end":{"line":2,"column":5,"columnUtf16":5,"byte":11}}}]"#,
        )
    };
    format!(
        r#"{{"schemaVersion":1,"planId":"x","operation":"o","codebaseId":"c","graphGeneration":1,"sourceIdentity":"mine","graphComplete":true,"providerGenerationsCurrent":true,"dependentCodebases":[],"applicable":{applicable},"confidence":"high","files":{files},"warnings":[],"refusalReasons":{refusals},"unresolvedSites":{sites},"uncertainSites":[],"formatter":null,"renderedDiff":""}}"#
    )
}

async fn run_plans(stub: &Stub, js: &str) -> Result<crate::code::model::CodeOutput, ToolError> {
    let temp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(temp.path().join("src")).expect("mkdir");
    std::fs::write(temp.path().join("src/a.rs"), "fn a() {}\n  b();\n").expect("write a.rs");
    crate::code::run_code(
        temp.path().to_path_buf(),
        &checkout_backend(stub),
        crate::code::model::CodeRequest::new(js.to_owned(), None),
        Vec::new(),
    )
    .await
}

#[tokio::test]
async fn a_filter_plans_every_target_in_one_batch_and_reads_a_refusal() {
    let definition = r#"[{"domainId":"code","id":"1","score":1.0,"path":"src/a.rs","snippetLineStart":1,"snippetLineEnd":1,"symbol":"a","qualifiedSymbol":"crate::a","kind":"block","snippet":"fn a() {}"}]"#;
    let stub = Stub::routes(vec![
        (
            "POST /v1/codebases/c/edits/safe-delete",
            Reply::ok(&plan_json(true)),
        ),
        (
            "POST /v1/codebases/c/edits/rename",
            Reply::ok(&plan_json(false)),
        ),
        (
            "GET /v1/codebases/c/graph/definitions",
            Reply::ok(definition),
        ),
        ("GET /v1/codebases/c/graph/references", Reply::ok("[]")),
        ("GET /v1/codebases/c/graph/who-calls", Reply::ok("[]")),
    ])
    .await;

    let batch = run_plans(
        &stub,
        r#"["m::a", "m::b", "m::c"].filter(t => plan.delete(t).applicable).join("+")"#,
    )
    .await
    .expect("the filter runs");
    assert!(batch.text.contains("m::a+m::b+m::c"), "{}", batch.text);
    assert_eq!((batch.metrics.rounds, batch.metrics.lookups), (1, 3));

    let out = run_plans(
        &stub,
        r#"
find("a").filter(p => plan.delete(p).applicable).length;
const refused = plan.rename("crate::a", "z", { includeComments: true });
refused;
refused.uncertain.lines();
plan.rename([], "z").refusals[0].code;
plan.delete("crate::a", { force: true });
"#,
    )
    .await
    .expect("a refusal is an answer");
    for part in [
        "= 1",
        "applicable: false",
        "refused: uncertain_references: a site is not bound",
        "uncertain: src/a.rs:2  unresolved: dynamic",
        "b();",
        "not_one_target",
        "unknown field `force`",
    ] {
        assert!(out.text.contains(part), "missing {part:?}: {}", out.text);
    }
}

#[tokio::test]
async fn too_many_plans_fail_without_a_request_and_a_failed_request_is_an_error() {
    let stub = Stub::serve(vec![Reply::gateway("500 Internal Server Error")]).await;
    let out = run_plans(
        &stub,
        r"Array.from({ length: 17 }, (_, i) => plan.delete(`m::f${i}`).applicable)",
    )
    .await
    .expect("the bound is an error of the program");
    assert!(
        out.text.contains("one program can ask for 16 plans"),
        "{}",
        out.text
    );
    assert_eq!(stub.requests(), 0);

    assert!(run_plans(&stub, r#"plan.delete("m::f")"#).await.is_err());
}
