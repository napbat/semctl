//! `PostToolUseFailure`: name the indexed file when a file tool missed a path.
//!
//! An agent often guesses a path from a file name it has seen. When a read or
//! an edit fails because the path does not exist, the hook looks up the file
//! name among the indexed files of the checkout and names the match. It asks
//! the running daemon first, which answers from the scan cache of the
//! checkout without network. Only when no daemon keeps the checkout does it
//! read the server's file catalog.

use std::path::Path;
use std::time::Duration;

use super::checkout::{LocalCheckout, local_checkout, working_dir};
use super::trace::{Outcome, Paths, path_hash};
use super::{Handled, HookInput};
use crate::cli::Cli;
use crate::client;

/// The file tools whose failure can be a missing path. A write creates its
/// file, so a write failure is never a wrong path.
const FILE_TOOLS: &[&str] = &["Read", "Edit", "MultiEdit", "NotebookEdit"];
/// The most indexed files that one rescue lists.
const MAX_LISTED: usize = 3;
/// The most catalog pages that the server fallback reads.
const MAX_CATALOG_PAGES: u32 = 5;
/// The bound of the server fallback, inside the event budget.
const CATALOG_TIMEOUT: Duration = Duration::from_millis(2_500);

/// Answer one `PostToolUseFailure` event.
pub(super) async fn path_rescue(cli: &Cli, input: &HookInput) -> Handled {
    let Some(given) = missing_path(input) else {
        return Handled::outcome(Outcome::NotPathFailure);
    };
    let Some(checkout) = local_checkout(&input.cwd) else {
        return Handled::outcome(Outcome::NotIndexed);
    };
    let Some(cwd) = working_dir(&input.cwd) else {
        return Handled::outcome(Outcome::NotIndexed);
    };
    let Some(relative) = checkout.relative(&cwd, Path::new(given)) else {
        return Handled::outcome(Outcome::OutsideRepo);
    };
    let target = Some(path_hash(&relative));
    let Some(file_name) = relative.rsplit('/').next().map(str::to_string) else {
        return Handled::outcome(Outcome::NotPathFailure);
    };
    let Some(indexed) = indexed_named(cli, &checkout, &file_name).await else {
        return Handled {
            paths: Paths {
                target,
                suggested: None,
            },
            ..Handled::outcome(Outcome::Unavailable)
        };
    };
    // Suggest only files that exist now: the index can lag a delete.
    let candidates: Vec<String> = indexed
        .into_iter()
        .filter(|path| *path != relative && checkout.root.join(path).is_file())
        .collect();
    let (outcome, context) = match candidates.as_slice() {
        [] => (Outcome::NoIndexedMatch, None),
        found if found.len() > MAX_LISTED => (Outcome::Ambiguous, None),
        found => (
            Outcome::PathRescued,
            Some(rescue_text(given, &file_name, found)),
        ),
    };
    let suggested = match candidates.as_slice() {
        [one] if context.is_some() => Some(path_hash(one)),
        _ => None,
    };
    Handled {
        context,
        outcome: Some(outcome),
        paths: Paths { target, suggested },
    }
}

/// The path of a file tool call that failed because the path is missing.
fn missing_path(input: &HookInput) -> Option<&str> {
    if !FILE_TOOLS.contains(&input.tool_name.as_str()) || !is_missing_path_error(&input.error) {
        return None;
    }
    ["file_path", "notebook_path", "path"]
        .iter()
        .find_map(|key| input.tool_input.get(key)?.as_str())
        .filter(|path| !path.trim().is_empty())
}

/// Whether a tool error says that a path does not exist.
fn is_missing_path_error(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    [
        "does not exist",
        "no such file",
        "not found",
        "enoent",
        "cannot find",
    ]
    .iter()
    .any(|marker| error.contains(marker))
}

/// The indexed paths named `file_name`: from the daemon's scan cache, else
/// from the server catalog. `None` when neither answers.
async fn indexed_named(
    cli: &Cli,
    checkout: &LocalCheckout,
    file_name: &str,
) -> Option<Vec<String>> {
    if let Some(paths) = crate::daemon::control::indexed_paths(&checkout.root, file_name).await {
        return Some(paths);
    }
    let client = client::from_cli(cli)
        .ok()?
        .with_codebase(checkout.codebase.clone());
    let lookup = crate::query::catalog_paths_named(&client, file_name, MAX_CATALOG_PAGES);
    tokio::time::timeout(CATALOG_TIMEOUT, lookup)
        .await
        .ok()?
        .ok()
}

fn rescue_text(given: &str, file_name: &str, found: &[String]) -> String {
    match found {
        [one] => format!(
            "semctl — `{given}` does not exist. The indexed file named `{file_name}` is \
             `{one}` (relative to the checkout root)."
        ),
        many => {
            let listed: Vec<String> = many.iter().map(|path| format!("`{path}`")).collect();
            format!(
                "semctl — `{given}` does not exist. Indexed files named `{file_name}` \
                 (relative to the checkout root): {}.",
                listed.join(", ")
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn failure(tool: &str, input: serde_json::Value, error: &str) -> HookInput {
        HookInput {
            hook_event_name: "PostToolUseFailure".into(),
            tool_name: tool.into(),
            tool_input: input,
            error: error.into(),
            ..HookInput::default()
        }
    }

    #[test]
    fn a_missing_path_of_a_file_tool_is_found_in_its_input() {
        let read = failure(
            "Read",
            json!({"file_path": "src/lib.rs"}),
            "File does not exist.",
        );
        assert_eq!(missing_path(&read), Some("src/lib.rs"));
        let notebook = failure(
            "NotebookEdit",
            json!({"notebook_path": "a.ipynb"}),
            "ENOENT: no such file or directory",
        );
        assert_eq!(missing_path(&notebook), Some("a.ipynb"));
    }

    #[test]
    fn other_failures_and_other_tools_are_not_rescued() {
        let denied = failure(
            "Read",
            json!({"file_path": "src/lib.rs"}),
            "Permission denied",
        );
        assert_eq!(missing_path(&denied), None);
        let bash = failure("Bash", json!({"command": "cat x"}), "No such file");
        assert_eq!(missing_path(&bash), None);
        let write = failure("Write", json!({"file_path": "x"}), "does not exist");
        assert_eq!(missing_path(&write), None);
        let empty = failure("Read", json!({"file_path": " "}), "does not exist");
        assert_eq!(missing_path(&empty), None);
    }

    #[test]
    fn one_match_is_named_and_several_are_listed() {
        let one = rescue_text("src/cfg.rs", "cfg.rs", &["src/config/cfg.rs".into()]);
        assert!(
            one.contains("The indexed file named `cfg.rs` is `src/config/cfg.rs`"),
            "{one}"
        );
        let two = rescue_text("cfg.rs", "cfg.rs", &["a/cfg.rs".into(), "b/cfg.rs".into()]);
        assert!(two.contains("`a/cfg.rs`, `b/cfg.rs`"), "{two}");
    }
}
