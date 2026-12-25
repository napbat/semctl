//! The proof that a plan read the files that the checkout holds now.
//!
//! The preimages guard only the files that a plan edits. A file that changed
//! after the last sync can use the old name, or a deleted declaration, and no
//! edit names it. So the plan names every source that the server read, and
//! this check compares them with a scan of the checkout.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

use super::Refusal;
use crate::client::{Client, api};
use crate::sync;

/// The paths that a refusal names. The count states the rest, and a few paths
/// show whether one edit or a complete branch is not synced.
const SHOWN_PATHS: usize = 5;

/// Refuse `plan` when a file of `root` differs from what the server read.
/// `plan_file` is the file that holds the plan itself, which is no source.
pub(super) async fn ensure_synced(
    client: &Client,
    root: &Path,
    plan: &api::WorkspaceEditPlan,
    plan_file: Option<&Path>,
) -> Result<()> {
    let Some(native) = &plan.native_plan else {
        bail!(unsynced(
            "the server did not name the files that the plan read"
        ));
    };
    let mut read: HashMap<&str, &str> = native
        .sources
        .iter()
        .map(|source| (source.path.as_str(), source.source_hash.as_str()))
        .collect();
    let mut differing = Vec::new();
    let mut unread = Vec::new();
    for file in sync::local_manifest(root).await? {
        match read.remove(file.path.as_str()) {
            Some(hash) if hash.eq_ignore_ascii_case(&file.hash) => {}
            Some(_) => differing.push(file.path),
            None => unread.push(file.path),
        }
    }
    // What remains was read by the server and is not in the checkout.
    differing.extend(read.into_keys().map(str::to_owned));
    if let Some(own) = plan_file.and_then(|path| path.canonicalize().ok()) {
        unread.retain(|path| root.join(path) != own);
    }
    if !unread.is_empty() {
        differing.extend(new_sources(client, root, plan, unread).await?);
    }
    differing.sort_unstable();
    let shown = differing[..differing.len().min(SHOWN_PATHS)].join(", ");
    ensure!(
        differing.is_empty(),
        unsynced(format!(
            "{} files differ from the index that the plan read: {shown}{}; plan again after \
             the sync ends",
            differing.len(),
            if differing.len() > SHOWN_PATHS {
                ", ..."
            } else {
                ""
            },
        ))
    );
    Ok(())
}

fn unsynced(reason: impl Into<String>) -> Refusal {
    Refusal::new("unsynced_checkout", reason)
}

/// The files of `unread` that a plan would read. The server skips some synced
/// files, such as build output, and it reads no binary file.
async fn new_sources(
    client: &Client,
    root: &Path,
    plan: &api::WorkspaceEditPlan,
    mut unread: Vec<String>,
) -> Result<Vec<String>> {
    let tree: Vec<api::FileTreeNode> = client
        .get(&format!("/v1/codebases/{}/files/tree", plan.codebase_id))
        .await
        .context("read which files the index skips")?;
    let mut skipped = HashSet::new();
    let mut nodes = tree;
    while let Some(node) = nodes.pop() {
        if node.skip_note().is_some() {
            skipped.insert(node.path);
        }
        nodes.extend(node.children.unwrap_or_default());
    }
    unread.retain(|path| !skipped.contains(path));
    let root = root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        // A file that cannot be read stays in the list, which refuses the plan.
        unread.retain(|path| {
            std::fs::read(root.join(path)).map_or(true, |bytes| {
                !bytes.contains(&0) && std::str::from_utf8(&bytes).is_ok()
            })
        });
        unread
    })
    .await
    .context("read the new files of the checkout")
}
