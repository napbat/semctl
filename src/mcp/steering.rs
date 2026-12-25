//! The routing instructions and manual of the MCP surface.

use std::fmt::Write;

use super::presentation::Preload;
use super::registry::TOOLS;

/// The usage manual delivered to hosts without server instructions.
const FULL_MANUAL: &str = include_str!("docs/instructions/server.md");

/// `a`, `a and b`, or `a, b, and c`.
pub(crate) fn join_clauses(parts: &[String]) -> Option<String> {
    match parts {
        [] => None,
        [one] => Some(one.clone()),
        [first, second] => Some(format!("{first} and {second}")),
        [rest @ .., last] => Some(format!("{}, and {last}", rest.join(", "))),
    }
}

/// The server instructions of a session in an indexed checkout.
pub(crate) fn instructions(preload: Option<Preload>) -> String {
    let mut out = String::from(
        "semctx indexes this repository (repository-relative paths). `code` returns \
         compiler-resolved declarations, callers, impls, references, call paths, outlines, \
         and semantic search from one batched TypeScript/JavaScript program. `refactor` renames \
         a declaration with every reference to it, or deletes one that nothing uses.",
    );
    let preloaded: Vec<String> = TOOLS
        .iter()
        .filter(|spec| spec.preload)
        .map(|spec| format!("`{}`", spec.name))
        .collect();
    if let Some(Preload { loader, .. }) = preload
        && let Some(preloaded) = join_clauses(&preloaded)
    {
        write!(
            out,
            "\n{preloaded} is loaded with the session. Load `refactor` through {loader} when you \
             need it, and `index_codebase` only after the user agrees to index an unindexed \
             repository."
        )
        .expect("writing to a String cannot fail");
    }
    out
}

/// The usage manual of a session. When `include_tool_schemas` is true, appends
/// the tool argument shapes and the `code` API reference for hosts that hide
/// MCP tool schemas behind a generic wrapper tool.
pub(crate) fn manual(include_tool_schemas: bool) -> String {
    if !include_tool_schemas {
        return FULL_MANUAL.to_owned();
    }
    let mut out = FULL_MANUAL.trim_end().to_owned();
    out.push_str(
        "\n\n## Tool arguments\n\n\
         - `code` arguments: `{\"js\": \"<program>\", \"budget\"?: number, \"codebase\"?: string}` (the required key is `js`).\n\
         - `refactor` arguments: `{\"change\": {\"op\": \"rename\", \"target\": string, \"to\": string} | {\"op\": \"delete\", \"target\": string} | {\"op\": \"undo\", \"id\": string}, \"codebase\"?: string}`.\n\
         - `index_codebase` arguments: `{\"path\"?: string}`.\n",
    );
    if let Some(code) = super::registry::spec("code") {
        out.push_str("\n## `code` API\n\n");
        out.push_str(code.doc.trim());
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fewest characters of server instructions that a host shows.
    const INSTRUCTIONS_CAP: usize = 2048;

    const PRELOAD: Option<Preload> = Some(Preload {
        key: "test/load",
        loader: "LoadTool",
    });

    #[test]
    fn instructions_name_code_and_stay_compact() {
        let text = instructions(PRELOAD);
        assert!(text.contains("`code`"), "{text}");
        assert!(text.contains("LoadTool"), "{text}");
        assert!(text.len() <= INSTRUCTIONS_CAP, "len={}", text.len());
    }

    #[test]
    fn manual_covers_code_and_index_codebase() {
        let plain = manual(false);
        assert!(plain.contains("`code`"), "{plain}");
        assert!(plain.contains("`index_codebase`"), "{plain}");
        assert!(!plain.contains("## Tool arguments"), "{plain}");

        let expanded = manual(true);
        assert!(expanded.contains("## Tool arguments"), "{expanded}");
        assert!(expanded.contains(r#"{"js": "<program>""#), "{expanded}");
        assert!(expanded.contains("find(...q:"), "{expanded}");
    }
}
