//! Explicit local indexed-structure query; no source probes, model or embedding calls.

use super::display::OverviewInput;
use super::listing::{GRAPH_LIST_CAP, Listing, read_edges_into};
use super::{Client, QueryOutput, QueryPresentation, ToolError, api, bound_codebase};
use crate::client::ApiFailure;

pub async fn overview(
    client: &Client,
    presentation: QueryPresentation,
) -> Result<QueryOutput, ToolError> {
    let snapshot = client.available_snapshot();
    let client = &snapshot;
    let cb = bound_codebase(client, "overview")?;
    let mut caveats = Vec::new();
    let mut loading = false;
    let tree = match client
        .get::<Vec<api::FileTreeNode>>(&format!("/v1/codebases/{cb}/files/tree"))
        .await
    {
        Ok(tree) => tree,
        Err(error) => {
            unavailable_layer(&error, "File tree", &mut caveats, &mut loading)?;
            Vec::new()
        }
    };
    let projects = match client
        .get::<api::ProjectGraph>(&format!("/v1/codebases/{cb}/projects"))
        .await
    {
        Ok(projects) => projects,
        Err(error) => {
            unavailable_layer(&error, "Projects", &mut caveats, &mut loading)?;
            api::ProjectGraph {
                projects: Vec::new(),
                groups: Vec::new(),
            }
        }
    };
    let imports = available_edges::<api::ImportEdge>(
        client,
        &format!("/v1/codebases/{cb}/graph/imports"),
        "Resolved imports",
        &mut caveats,
        &mut loading,
    )
    .await?;
    let references = available_edges::<api::SymbolEdge>(
        client,
        &format!("/v1/codebases/{cb}/graph/symbol-edges"),
        "Resolved symbol bindings",
        &mut caveats,
        &mut loading,
    )
    .await?;
    let display = super::display::project_overview(
        client,
        OverviewInput {
            tree: &tree,
            projects: &projects,
            imports: &imports.rows,
            imports_complete: imports.complete,
            references: &references.rows,
            references_complete: references.complete,
            caveats,
            loading,
        },
    )?;
    let text = display["caveats"]
        .as_array()
        .expect("overview projection owns its caveats")
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect::<Vec<_>>()
        .join("\n\n");
    Ok(QueryOutput::new(
        text,
        (presentation == QueryPresentation::Inspector).then_some(display),
    ))
}

// Only a typed loading response establishes that a structural layer is temporarily
// unavailable. Authentication, transport, unsupported routes and malformed data fail.
fn unavailable_layer(
    error: &anyhow::Error,
    label: &str,
    caveats: &mut Vec<String>,
    loading: &mut bool,
) -> Result<(), ToolError> {
    if error.chain().any(|cause| {
        cause
            .downcast_ref::<ApiFailure>()
            .is_some_and(ApiFailure::is_loading)
    }) {
        *loading = true;
        caveats.push(format!(
            "{label} unavailable while the backend loads this layer: {error:#}"
        ));
        Ok(())
    } else {
        Err(ToolError::from_client("overview", error))
    }
}

async fn available_edges<T: serde::de::DeserializeOwned>(
    client: &Client,
    endpoint: &str,
    label: &str,
    caveats: &mut Vec<String>,
    loading: &mut bool,
) -> Result<Listing<T>, ToolError> {
    let mut listing = Listing::default();
    if let Err(error) = read_edges_into(client, endpoint, &mut listing).await {
        unavailable_layer(&error, label, caveats, loading)?;
    }
    if !listing.complete && !listing.rows.is_empty() {
        caveats.push(format!("{label} incomplete: received the first {} rows (local fetch limit {GRAPH_LIST_CAP}). Available rows are retained.", listing.rows.len()));
    }
    Ok(listing)
}

#[cfg(test)]
mod tests;
