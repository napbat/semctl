//! The facts of the agent-context block, from the server.
//!
//! Projects come from the detected project graph. An entry point is a
//! conventional entry file of a project's language that the index holds; the
//! outline endpoint answers 404 for a file that it does not hold.

use anyhow::{Context, Result};
use tokio::task::JoinSet;

use super::block::{ContextFacts, ProjectFact};
use crate::client::{Client, api};

/// The most projects whose entry files the gatherer probes.
const MAX_PROBED_PROJECTS: usize = 6;
/// The most entry points of one project.
const MAX_ENTRY_POINTS_PER_PROJECT: usize = 2;

/// Conventional entry files of a project kind, relative to the project root,
/// in order of preference.
fn entry_candidates(kind: &str) -> &'static [&'static str] {
    match kind.to_ascii_lowercase().as_str() {
        "rust" => &["src/main.rs", "src/lib.rs"],
        "node" | "deno" => &[
            "src/index.ts",
            "src/main.ts",
            "index.ts",
            "main.ts",
            "mod.ts",
            "src/index.js",
            "index.js",
        ],
        "go" => &["main.go"],
        "python" => &["__main__.py", "main.py", "app.py"],
        "csharp" => &["Program.cs"],
        "fsharp" => &["Program.fs"],
        "visualbasic" | "visual_basic" => &["Program.vb"],
        "cpp" => &["src/main.cpp", "main.cpp"],
        _ => &[],
    }
}

/// `root/relative` with `/`, or `relative` for the checkout root.
fn join(root: &str, relative: &str) -> String {
    let root = root.trim_matches('/');
    if root.is_empty() || root == "." {
        relative.to_string()
    } else {
        format!("{root}/{relative}")
    }
}

/// The projects of a graph, largest first, then by name.
fn projects(graph: api::ProjectGraph) -> Vec<ProjectFact> {
    let mut projects: Vec<ProjectFact> = graph
        .projects
        .into_iter()
        .map(|project| ProjectFact {
            name: project.name,
            kind: project.kind,
            root: project
                .root
                .trim_matches('/')
                .trim_start_matches("./")
                .to_string(),
            files: project.file_count,
        })
        .collect();
    projects.sort_by(|a, b| b.files.cmp(&a.files).then_with(|| a.name.cmp(&b.name)));
    projects
}

/// Read the facts of `client`'s codebase.
pub(super) async fn gather(client: &Client) -> Result<ContextFacts> {
    let codebase = client.codebase()?.to_string();
    let graph: api::ProjectGraph = client
        .get(&format!("/v1/codebases/{codebase}/projects"))
        .await
        .context("read the project graph")?;
    let projects = projects(graph);

    let mut probes = JoinSet::new();
    for (index, project) in projects.iter().take(MAX_PROBED_PROJECTS).enumerate() {
        let client = client.clone();
        let codebase = codebase.clone();
        let candidates: Vec<String> = entry_candidates(&project.kind)
            .iter()
            .map(|relative| join(&project.root, relative))
            .collect();
        probes.spawn(async move {
            let mut found = Vec::new();
            for path in candidates {
                if found.len() == MAX_ENTRY_POINTS_PER_PROJECT {
                    break;
                }
                if indexed(&client, &codebase, &path).await {
                    found.push(path);
                }
            }
            (index, found)
        });
    }
    let mut found: Vec<(usize, Vec<String>)> = Vec::new();
    while let Some(joined) = probes.join_next().await {
        found.push(joined.context("probe entry points")?);
    }
    found.sort_by_key(|(index, _)| *index);
    let mut entry_points: Vec<String> = Vec::new();
    for path in found.into_iter().flat_map(|(_, paths)| paths) {
        if !entry_points.contains(&path) {
            entry_points.push(path);
        }
    }
    Ok(ContextFacts {
        codebase_id: codebase,
        projects,
        entry_points,
    })
}

/// Whether the index holds `path`. A failed probe counts as absent: an
/// entry point that the block omits costs nothing, and a wrong one misleads.
async fn indexed(client: &Client, codebase: &str, path: &str) -> bool {
    let url = format!(
        "/v1/codebases/{codebase}/graph/outline?path={}&includeBody=false&maxDepth=0",
        crate::query::urlencode(path)
    );
    matches!(client.get_opt::<api::FileOutline>(&url).await, Ok(Some(_)))
}

#[cfg(test)]
mod tests {
    use super::{entry_candidates, gather, join, projects};
    use crate::client::stub::{Reply, Stub};
    use crate::client::{Client, api};

    #[test]
    fn projects_sort_largest_first_and_roots_lose_their_slashes() {
        let graph: api::ProjectGraph = serde_json::from_value(serde_json::json!({
            "projects": [
                {"kind": "Node", "name": "web", "root": "./web/", "configFile": null, "fileCount": 5},
                {"kind": "Rust", "name": "core", "root": "", "configFile": "Cargo.toml", "fileCount": 50},
                {"kind": "Rust", "name": "aux", "root": "aux", "configFile": null, "fileCount": 5}
            ],
            "groups": []
        }))
        .unwrap();
        let names: Vec<(String, String)> = projects(graph)
            .into_iter()
            .map(|project| (project.name, project.root))
            .collect();
        assert_eq!(
            names,
            [
                ("core".to_string(), String::new()),
                ("aux".to_string(), "aux".to_string()),
                ("web".to_string(), "web".to_string())
            ]
        );
    }

    #[test]
    fn entry_candidates_join_the_project_root() {
        assert_eq!(join("", "src/main.rs"), "src/main.rs");
        assert_eq!(join("crates/cli/", "src/main.rs"), "crates/cli/src/main.rs");
        assert_eq!(entry_candidates("RUST")[0], "src/main.rs");
        assert_eq!(entry_candidates("Custom"), Vec::<&str>::new());
    }

    #[tokio::test]
    async fn the_gatherer_names_only_entry_files_that_the_index_holds() {
        let projects = r#"{"projects":[{"kind":"Rust","name":"semctl","root":"","configFile":"Cargo.toml","fileCount":9}],"groups":[]}"#;
        let missing = Reply::Answer {
            status: "404 Not Found",
            headers: Vec::new(),
            body: r#"{"success":false,"errors":[{"code":"NotFound","message":"no file"}]}"#.into(),
        };
        // The project graph, then `src/main.rs` (absent), then `src/lib.rs`.
        let stub = Stub::serve(vec![
            Reply::ok(projects),
            missing,
            Reply::ok(r#"{"path":"src/lib.rs","entries":[]}"#),
        ])
        .await;
        let client = Client::for_test_server(&stub.url).with_codebase("A".into());

        let facts = gather(&client).await.unwrap();

        assert_eq!(facts.codebase_id, "A");
        assert_eq!(facts.projects.len(), 1);
        assert_eq!(facts.entry_points, ["src/lib.rs"]);
    }
}
