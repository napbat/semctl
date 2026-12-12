//! `type_hierarchy`: the declared and structural type relations of a symbol.
//!
//! The server names each type by an opaque identity, and each relation and
//! root refers to a type by that identity. The text shows the qualified name
//! of each type with its position instead. A name that two types share also
//! gets the position of each, so the reader can tell them apart.

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::client::{Client, api};
use crate::query::render::render_fenced;
use crate::query::{
    QueryOutput, QueryPresentation, ToolError, bound_codebase, display, graph_output, urlencode,
};

pub async fn type_hierarchy(
    client: &Client,
    symbol: &str,
    direction: &str,
    depth: u32,
    presentation: QueryPresentation,
) -> Result<QueryOutput, ToolError> {
    let cb = bound_codebase(client, "type_hierarchy")?;
    let url = format!(
        "/v1/codebases/{cb}/graph/type-hierarchy?symbol={}&direction={}&depth={}",
        urlencode(symbol),
        urlencode(direction),
        depth.clamp(1, 16)
    );
    match client.get::<api::TypeHierarchy>(&url).await {
        Ok(hierarchy) => Ok(graph_output(
            client,
            render_type_hierarchy(&hierarchy),
            display::GraphInput::Types {
                symbol,
                hierarchy: &hierarchy,
            },
            presentation,
        )),
        Err(error) => Err(ToolError::from_client("type_hierarchy", &error)),
    }
}

/// `path:line:column` of the declaration, or `external` for a type outside
/// the indexed files.
fn location(node: &api::TypeHierarchyNode) -> String {
    node.path.as_deref().map_or_else(
        || "external".into(),
        |path| api::located(path, node.anchor()),
    )
}

/// The qualified name of a type, or its name when the server sent no
/// qualified name.
fn name(node: &api::TypeHierarchyNode) -> &str {
    [node.qualified_name.as_str(), node.name.as_str()]
        .into_iter()
        .find(|name| !name.is_empty())
        .unwrap_or(node.identity.as_str())
}

/// The label of each type identity: its name, and its position too when
/// another type has the same name.
fn labels(nodes: &[api::TypeHierarchyNode]) -> HashMap<&str, String> {
    let mut uses: HashMap<&str, usize> = HashMap::new();
    for node in nodes {
        *uses.entry(name(node)).or_default() += 1;
    }
    nodes
        .iter()
        .map(|node| {
            let name = name(node);
            let label = if uses[name] > 1 {
                format!("{name} ({})", location(node))
            } else {
                name.to_owned()
            };
            (node.identity.as_str(), label)
        })
        .collect()
}

fn render_type_hierarchy(hierarchy: &api::TypeHierarchy) -> String {
    let labels = labels(&hierarchy.nodes);
    // An identity that no node describes stays as the server sent it.
    let label = |identity: &str| {
        labels
            .get(identity)
            .map_or_else(|| identity.to_owned(), Clone::clone)
    };
    let roots: Vec<String> = hierarchy.roots.iter().map(|root| label(root)).collect();
    let mut out = format!(
        "roots: {}\ncomplete: {}{}\n",
        roots.join(", "),
        hierarchy.complete,
        hierarchy
            .caveat
            .as_deref()
            .map_or_default(|caveat| format!(" ({caveat})"))
    );
    writeln!(out, "types ({})", hierarchy.nodes.len()).expect("writing to a String cannot fail");
    for node in &hierarchy.nodes {
        writeln!(out, "  {}  {}  {}", name(node), node.kind, location(node))
            .expect("writing to a String cannot fail");
    }
    writeln!(out, "relations ({})", hierarchy.edges.len())
        .expect("writing to a String cannot fail");
    for edge in &hierarchy.edges {
        writeln!(
            out,
            "  {} -> {}  {} {} depth={}",
            label(&edge.subtype),
            label(&edge.supertype),
            edge.relation,
            edge.origin,
            edge.depth
        )
        .expect("writing to a String cannot fail");
    }
    let mut rendered = String::new();
    render_fenced(&mut rendered, &out, None);
    rendered
}

#[cfg(test)]
mod tests;
