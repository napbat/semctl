//! The nudge copy. Static and local. A tool name is written as the agent calls
//! it (see [`ToolCalls`]), so it stays unambiguous against the built-in search
//! tools.
//!
//! The message never claims the built-in Grep/Glob "miss unopened files" (they
//! search the working tree). It argues semctl's real edge: the symbol graph,
//! semantic retrieval, ranking, cheaper focused results, and batched queries
//! through `code`.

use super::event::{SearchKind, ToolCalls};
use crate::mcp::presentation::{Presentation, ToolSchemas};
use crate::mcp::steering::manual;

/// How the copy speaks to the agent of one session: how it calls a semctx tool,
/// and whether calls follow the agent's working directory.
#[derive(Debug, Clone)]
pub struct Steer {
    calls: ToolCalls,
    /// Whether a call answers for the directory that the agent works in.
    follows_directory: bool,
    /// Whether the host exposes or hides MCP tool schemas.
    tool_schemas: ToolSchemas,
}

impl Steer {
    pub(crate) fn new(calls: ToolCalls, presentation: &Presentation) -> Self {
        Self {
            calls,
            follows_directory: presentation.directory_mark.is_some(),
            tool_schemas: presentation.tool_schemas,
        }
    }

    /// A session that calls tools as `mcp__semctx__<tool>`.
    #[cfg(test)]
    pub(crate) fn full() -> Self {
        Self::new(ToolCalls::new("mcp__semctx__"), &Presentation::UNKNOWN)
    }

    /// How the agent calls the tools when a call is a shell command, and how it
    /// reaches a linked worktree of the indexed repository.
    pub(super) fn call_note(&self) -> String {
        let shell = if self.calls.shell {
            format!(
                "Run these tools in the shell as `{}<tool>`; `--help` after the tool lists its \
                 arguments. ",
                self.calls.prefix()
            )
        } else {
            String::new()
        };
        let worktree = if self.calls.shell && self.follows_directory {
            "run the command in the directory of the worktree"
        } else {
            "pass its path as `codebase`"
        };
        format!("{shell}A linked Git worktree of this repository is covered too: {worktree}.")
    }

    /// The usage manual of the session.
    pub(super) fn manual(&self) -> String {
        manual(self.tool_schemas == ToolSchemas::Hidden)
    }

    /// The tool `tool`, as the agent calls it: `` `<prefix><tool>` ``.
    pub(crate) fn qualified(&self, tool: &str) -> String {
        format!("`{}{tool}`", self.calls.prefix())
    }

    /// The tool `tool`, by bare name.
    pub(crate) fn bare(&self, tool: &str) -> String {
        let _ = self;
        format!("`{tool}`")
    }
}

/// What the (content) search pattern looks like, so Tier 2 can tailor the hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QueryKind {
    /// A single bare identifier — a symbol.
    Symbol,
    /// Multiple words — a concept for semantic search.
    Concept,
    /// A regex / literal string — an indexed sweep.
    Literal,
    /// No usable pattern (e.g. a shell command) — stay generic.
    Unknown,
}

fn classify(pattern: Option<&str>) -> QueryKind {
    let Some(p) = pattern.map(str::trim).filter(|p| !p.is_empty()) else {
        return QueryKind::Unknown;
    };
    if is_identifier(p) {
        QueryKind::Symbol
    } else if p.split_whitespace().count() > 1 {
        QueryKind::Concept
    } else {
        QueryKind::Literal
    }
}

fn is_identifier(p: &str) -> bool {
    let mut chars = p.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Tier 1: balanced and generic. It names semctx's discovery strengths while
/// keeping existing context and narrow local work first-class.
pub fn tier1(steer: &Steer) -> String {
    let code = steer.qualified("code");
    format!(
        "semctl — use the freshest relevant evidence already available. When more \
         repository evidence is needed, use {code} for symbols, callers, references, \
         file outlines, and concepts in one call. Local Read/Grep/Glob fits current \
         bytes at a known path or a narrow file-scoped check. See the codebase-retrieval skill."
    )
}

/// Tier 2: balanced, tailored guidance after repeated broad built-in searches.
pub fn tier2(
    steer: &Steer,
    kind: SearchKind,
    eligible_count: u32,
    pattern: Option<&str>,
) -> String {
    let code = steer.qualified("code");
    let lead = format!(
        "semctl — {eligible_count} broad built-in searches this segment. Continue \
         from existing context or available tool results when they supply the needed evidence. "
    );
    let tail = match kind {
        SearchKind::Filename => format!(
            "For unresolved repository-wide file discovery, {code} lists matching paths and \
             outlines directly. Local glob/find fits a known path or narrow check."
        ),
        SearchKind::Content => match classify(pattern) {
            QueryKind::Symbol => {
                let sym = pattern.map_or_default(str::trim);
                format!(
                    "For unresolved cross-file evidence about `{sym}`, {code} returns \
                     declarations, callers, and references in one call. Local reads and \
                     file-scoped search fit current bytes or narrow checks."
                )
            }
            QueryKind::Concept => format!(
                "For unresolved repository concepts, {code} provides ranked semantic search \
                 and graph traversal in one call. Existing context and known-file reads remain \
                 valid when they supply the needed detail."
            ),
            QueryKind::Literal | QueryKind::Unknown => format!(
                "Route missing repository evidence through {code} for concepts, symbols, or \
                 regex sweeps in one call. Local tools fit known paths, current bytes, and \
                 narrow checks."
            ),
        },
    };
    format!("{lead}{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::presentation::DirectoryMark;

    fn t1() -> String {
        tier1(&Steer::full())
    }

    fn t2(kind: SearchKind, count: u32, pattern: Option<&str>) -> String {
        tier2(&Steer::full(), kind, count, pattern)
    }

    #[test]
    fn classify_kinds() {
        assert_eq!(classify(Some("parse_config")), QueryKind::Symbol);
        assert_eq!(classify(Some("HttpClient")), QueryKind::Symbol);
        assert_eq!(classify(Some("where is auth handled")), QueryKind::Concept);
        assert_eq!(classify(Some(r"foo\d+\(")), QueryKind::Literal);
        assert_eq!(classify(Some("TODO|FIXME")), QueryKind::Literal);
        assert_eq!(classify(None), QueryKind::Unknown);
        assert_eq!(classify(Some("   ")), QueryKind::Unknown);
    }

    #[test]
    fn tier2_symbol_names_code_and_the_symbol() {
        let m = t2(SearchKind::Content, 5, Some("parse_config"));
        assert!(m.contains("parse_config"));
        assert!(m.contains("mcp__semctx__code"));
        assert!(m.contains("5 broad built-in searches"));
    }

    #[test]
    fn tier2_concept_and_filename_name_code() {
        let concept = t2(SearchKind::Content, 8, Some("how does retry work"));
        assert!(concept.contains("mcp__semctx__code"));
        let filename = t2(SearchKind::Filename, 5, None);
        assert!(filename.contains("mcp__semctx__code"));
        assert!(filename.contains("file discovery"));
    }

    #[test]
    fn tier2_tails_read_as_clean_sentences() {
        for m in [
            t2(SearchKind::Content, 5, Some("how does retry work")),
            t2(SearchKind::Content, 5, Some(r"foo\(")),
            t2(SearchKind::Filename, 5, None),
        ] {
            let after = m.split("segment. ").nth(1).unwrap();
            let first = after.chars().next().unwrap();
            assert!(
                first.is_ascii_uppercase() || first == '`',
                "tail starts with '{first}': {m}"
            );
        }
    }

    #[test]
    fn messages_do_not_repeat_the_false_grep_claim() {
        let all = format!(
            "{} {} {}",
            t1(),
            t2(SearchKind::Content, 5, Some("x")),
            t2(SearchKind::Filename, 5, None)
        );
        let lc = all.to_lowercase();
        assert!(!lc.contains("unopened"));
        assert!(!lc.contains("already read"));
        assert!(!lc.contains("files you haven't"));
    }

    #[test]
    fn messages_keep_context_and_local_tools_first_class() {
        let all = [
            t1(),
            t2(SearchKind::Content, 5, Some("x")),
            t2(SearchKind::Filename, 5, None),
        ]
        .join(" ");
        assert!(all.contains("existing context") || all.contains("already available"));
        assert!(all.contains("known path"));
        assert!(all.contains("Local"));
        assert!(!all.contains("fallback, not the default"));
        for sentence in all.split(['.', '!', '?']) {
            let sentence = sentence.trim_start().to_ascii_lowercase();
            assert!(
                !["do not", "don't", "never", "avoid"]
                    .iter()
                    .any(|prefix| sentence.starts_with(prefix)),
                "instruction starts negatively: {sentence}"
            );
        }
    }

    /// The copy names `code` as the agent calls it, also when that is a bare
    /// name or a shell command.
    #[test]
    fn messages_name_code_as_the_agent_calls_it() {
        for (prefix, shell) in [("mcp__semctx__", false), ("", false), ("mcp-semctx ", true)] {
            let steer = Steer::new(ToolCalls::stated(prefix, shell), &Presentation::UNKNOWN);
            let all = [
                tier1(&steer),
                tier2(&steer, SearchKind::Content, 5, Some("x")),
                tier2(&steer, SearchKind::Filename, 5, None),
            ]
            .join(" ");
            assert!(
                all.contains(&format!("`{prefix}code`")),
                "{prefix:?}: {all}"
            );
        }
    }

    #[test]
    fn the_call_note_says_how_a_call_reaches_a_worktree() {
        let marked = Presentation {
            directory_mark: Some(DirectoryMark {
                key: "test-directory",
                value: "cwd",
            }),
            ..Presentation::UNKNOWN
        };
        let note = |shell, presentation| {
            let calls = ToolCalls::stated("mcp-semctx ", shell);
            Steer::new(calls, presentation).call_note()
        };
        let by_path = "pass its path as `codebase`";
        assert!(note(false, &marked).contains(by_path));
        assert!(note(true, &Presentation::UNKNOWN).contains(by_path));
        let shell = note(true, &marked);
        assert!(shell.contains("`mcp-semctx <tool>`"), "{shell}");
        assert!(
            shell.contains("in the directory of the worktree"),
            "{shell}"
        );
    }

    #[test]
    fn manual_includes_tool_schemas_only_for_hosts_that_hide_them() {
        let plain = Steer::new(ToolCalls::new(""), &Presentation::UNKNOWN).manual();
        assert!(!plain.contains("## Tool arguments"), "{plain}");

        let hidden = Presentation {
            tool_schemas: ToolSchemas::Hidden,
            ..Presentation::UNKNOWN
        };
        let expanded = Steer::new(ToolCalls::new(""), &hidden).manual();
        assert!(expanded.contains("## Tool arguments"), "{expanded}");
        assert!(expanded.contains(r#"{"js": "<program>""#), "{expanded}");
        assert!(expanded.contains("find(...q:"), "{expanded}");
    }
}
