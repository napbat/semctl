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

    /// Shell invocation suffix for `indexed_orientation`, when tools run as
    /// shell commands. Empty for native or MCP tool calls because `server.md`
    /// already covers linked Git worktrees.
    pub(super) fn shell_note(&self) -> String {
        if self.calls.shell {
            format!(
                " Run these tools in the shell as `{}<tool>`.",
                self.calls.prefix()
            )
        } else {
            String::new()
        }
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

/// Maximum symbol names included in a multi-symbol batching suggestion.
const MAX_SUGGESTED_SYMBOLS: usize = 2;

/// Minimum character length for a symbol extracted from a regex alternation so
/// tiny keywords or single-letter captures stay out of example calls.
const MIN_ALTERNATION_SYMBOL_LEN: usize = 3;

/// Common code/grep keywords skipped when extracting symbol names from a regex
/// alternation such as `fn establishes|TransformPass<|ModulePass<`.
const SKIP_KEYWORDS: &[&str] = &[
    "fn",
    "pub",
    "let",
    "mut",
    "const",
    "static",
    "struct",
    "enum",
    "trait",
    "impl",
    "mod",
    "use",
    "type",
    "where",
    "async",
    "await",
    "class",
    "interface",
    "export",
    "import",
    "return",
    "def",
    "todo",
    "fixme",
    "hack",
    "xxx",
];

/// What the (content) search pattern looks like, so both Tier 1 and Tier 2 can
/// suggest a concrete `code` query without fighting local `grep`/`rg`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum QueryKind {
    /// One bare or qualified identifier (`parse_config`, `Client::send`).
    Symbol(String),
    /// Two or more identifiers in a regex alternation (`TransformPass|ModulePass`).
    MultiSymbol(Vec<String>),
    /// Multiple words — a concept for semantic search.
    Concept,
    /// A regex or literal string — an indexed sweep.
    Literal,
    /// No usable pattern — stay concise and generic.
    Unknown,
}

fn classify(pattern: Option<&str>) -> QueryKind {
    let Some(p) = pattern.map(str::trim).filter(|p| !p.is_empty()) else {
        return QueryKind::Unknown;
    };
    if let Some(sym) = clean_symbol(p) {
        return QueryKind::Symbol(sym);
    }
    if p.contains('|') {
        let symbols = extract_alternation_symbols(p);
        if symbols.len() >= 2 {
            return QueryKind::MultiSymbol(symbols);
        }
        return QueryKind::Literal;
    }
    if is_concept_phrase(p) {
        QueryKind::Concept
    } else {
        QueryKind::Literal
    }
}

/// Natural-language concept phrases contain multiple words without code/regex
/// punctuation such as `<`, `>`, `(`, `{`, `::`, or `\` (so `TransformPass<Core> for`
/// stays a literal search rather than suggesting semantic search).
fn is_concept_phrase(p: &str) -> bool {
    p.split_whitespace().count() > 1
        && p.chars().all(|c| {
            c.is_ascii_alphanumeric() || c.is_ascii_whitespace() || matches!(c, '-' | '\'' | '?')
        })
}

/// Strip common regex boundary/call wrappers (`\bFoo\b`, `Foo<`, `Foo\(`) and
/// return the clean identifier if the entire token names one symbol.
fn clean_symbol(raw: &str) -> Option<String> {
    let mut text = raw.trim();
    for prefix in [r"\b", "^"] {
        text = text.strip_prefix(prefix).unwrap_or(text);
    }
    for suffix in [r"\b", "$", r"\(", "<", "::"] {
        text = text.strip_suffix(suffix).unwrap_or(text);
    }
    if is_symbol_name(text) && !is_skip_keyword(text) {
        Some(text.to_owned())
    } else {
        None
    }
}

/// Extract distinct symbol identifiers from a `|` regex alternation (such as
/// `TransformPass<|ModulePass<|fn establishes`).
fn extract_alternation_symbols(pattern: &str) -> Vec<String> {
    let mut found = Vec::new();
    for branch in pattern.split('|') {
        let branch = branch.trim();
        let candidate = clean_symbol(branch).or_else(|| {
            // Handle branches like `fn establishes` or `struct Properties`.
            let mut parts = branch.split_whitespace();
            let first = parts.next()?;
            let second = parts.next()?;
            (parts.next().is_none() && is_skip_keyword(first))
                .then(|| clean_symbol(second))
                .flatten()
        });
        let Some(symbol) = candidate else {
            continue;
        };
        if symbol.len() < MIN_ALTERNATION_SYMBOL_LEN {
            continue;
        }
        // Skip all-caps short tags like TODO/FIXME while keeping real constants
        // with underscores (`MAX_WAIT_MS`) and PascalCase/snake_case symbols.
        let is_short_all_caps = symbol.len() <= 5
            && !symbol.contains('_')
            && symbol.chars().all(|c| c.is_ascii_uppercase());
        if is_short_all_caps {
            continue;
        }
        if !found.contains(&symbol) {
            found.push(symbol);
            if found.len() >= MAX_SUGGESTED_SYMBOLS {
                break;
            }
        }
    }
    found
}

fn is_skip_keyword(text: &str) -> bool {
    SKIP_KEYWORDS.iter().any(|kw| kw.eq_ignore_ascii_case(text))
}

fn is_symbol_name(p: &str) -> bool {
    if p.is_empty() {
        return false;
    }
    p.split("::")
        .all(|segment| segment.split('.').all(is_identifier))
}

fn is_identifier(p: &str) -> bool {
    let mut chars = p.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Tier 1: gentle, pattern-aware shortcut offered after initial grace searches.
/// Never scolds and explicitly permits local grep/read for raw text checks.
pub fn tier1(steer: &Steer, kind: SearchKind, pattern: Option<&str>) -> String {
    let code = steer.qualified("code");
    match kind {
        SearchKind::Filename => format!(
            "semctl — this repository is indexed: {code} lists matching paths and file outlines \
             in one call (for example `repo.files()` or `find(\"dir/\")`). Continue from existing \
             context or local glob/find when a known path or narrow check fits."
        ),
        SearchKind::Content => match classify(pattern) {
            QueryKind::Symbol(sym) => format!(
                "semctl — this repository is indexed: {code} returns compiler-resolved \
                 definitions, callers, impls, and references for {sym} in one call (for example \
                 `find(\"{sym}\"); find(\"{sym}\").callers().not(\"tests\")`). Local read/grep \
                 fits known paths, current bytes, or raw text matches."
            ),
            QueryKind::MultiSymbol(syms) => {
                let (first, second) = (&syms[0], &syms[1]);
                format!(
                    "semctl — this repository is indexed: {code} can batch bodies, impls, and \
                     callers for {first} and {second} in one call (for example \
                     `find(\"{first}\"); find(\"{second}\").callers()`) without follow-up file \
                     reads. Local read/grep fits raw text matches or known paths."
                )
            }
            QueryKind::Concept => format!(
                "semctl — {code} runs ranked semantic search (`find(\"...\")`) alongside exact \
                 compiler graph lookups in one call. Existing context and local read/grep fit \
                 known paths and current bytes."
            ),
            QueryKind::Literal | QueryKind::Unknown => format!(
                "semctl — use existing context when it answers the task; when you need \
                 cross-file symbol definitions, callers, impls, or batched reads, {code} answers \
                 in one call. Local read/grep fits known paths, current bytes, and raw text \
                 sweeps."
            ),
        },
    }
}

/// Tier 2: second gentle reminder later in a long segment, focusing on
/// compiler-graph value beyond raw text search.
pub fn tier2(steer: &Steer, kind: SearchKind, pattern: Option<&str>) -> String {
    let code = steer.qualified("code");
    match kind {
        SearchKind::Filename => format!(
            "semctl — for repository-wide file discovery beyond existing context, {code} lists \
             matching paths, outlines, and symbol definitions in one call. Local glob/find fits a \
             known path or narrow check."
        ),
        SearchKind::Content => match classify(pattern) {
            QueryKind::Symbol(sym) => format!(
                "semctl — for cross-file evidence about {sym} beyond existing context, {code} \
                 returns compiler-resolved declarations, callers, and references in one call \
                 (`find(\"{sym}\").callers()`). Local read/grep fits known paths, current bytes, \
                 or narrow checks."
            ),
            QueryKind::MultiSymbol(syms) => {
                let (first, second) = (&syms[0], &syms[1]);
                format!(
                    "semctl — for multi-symbol cross-file checks beyond existing context, {code} \
                     batches {first} and {second} declarations and graph relations into one call \
                     (`find(\"{first}\"); find(\"{second}\")`). Local read/grep fits raw text \
                     matches, known paths, or current bytes."
                )
            }
            QueryKind::Concept => format!(
                "semctl — for unresolved repository concepts beyond existing context, {code} \
                 combines ranked semantic search with call-graph traversal in one call. Local \
                 read/grep fits known paths and current bytes."
            ),
            QueryKind::Literal | QueryKind::Unknown => format!(
                "semctl — when repository discovery goes beyond raw text matches and existing \
                 context, {code} provides compiler-resolved symbols, callers, impls, and batched \
                 reads in one call. Local read/grep fits known paths, current bytes, and narrow \
                 checks."
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::presentation::DirectoryMark;

    fn t1(kind: SearchKind, pattern: Option<&str>) -> String {
        tier1(&Steer::full(), kind, pattern)
    }

    fn t2(kind: SearchKind, pattern: Option<&str>) -> String {
        tier2(&Steer::full(), kind, pattern)
    }

    #[test]
    fn classify_kinds() {
        assert_eq!(
            classify(Some("parse_config")),
            QueryKind::Symbol("parse_config".into())
        );
        assert_eq!(
            classify(Some(r"\bSimplifyCfg\b")),
            QueryKind::Symbol("SimplifyCfg".into())
        );
        assert_eq!(
            classify(Some("Client::send")),
            QueryKind::Symbol("Client::send".into())
        );
        assert_eq!(
            classify(Some("TransformPass<|ModulePass<|fn establishes")),
            QueryKind::MultiSymbol(vec!["TransformPass".into(), "ModulePass".into()])
        );
        assert_eq!(classify(Some("where is auth handled")), QueryKind::Concept);
        assert_eq!(
            classify(Some("TransformPass<Core> for")),
            QueryKind::Literal
        );
        assert_eq!(classify(Some("fn establishes(")), QueryKind::Literal);
        assert_eq!(classify(Some(r"foo\d+\(")), QueryKind::Literal);
        assert_eq!(classify(Some("TODO|FIXME")), QueryKind::Literal);
        assert_eq!(classify(None), QueryKind::Unknown);
        assert_eq!(classify(Some("   ")), QueryKind::Unknown);
    }

    #[test]
    fn tier1_and_tier2_tailor_single_and_multi_symbol_queries() {
        let single = t1(SearchKind::Content, Some("parse_config"));
        assert!(single.contains("mcp__semctx__code"), "{single}");
        assert!(single.contains(r#"find("parse_config")"#), "{single}");

        let multi = t1(
            SearchKind::Content,
            Some("TransformPass<|ModulePass<|BuildError"),
        );
        assert!(multi.contains("TransformPass"), "{multi}");
        assert!(multi.contains("ModulePass"), "{multi}");
        assert!(multi.contains("batch"), "{multi}");

        let t2_sym = t2(SearchKind::Content, Some("parse_config"));
        assert!(t2_sym.contains("parse_config"), "{t2_sym}");
        assert!(t2_sym.contains("mcp__semctx__code"), "{t2_sym}");
    }

    #[test]
    fn tier2_concept_and_filename_name_code() {
        let concept = t2(SearchKind::Content, Some("how does retry work"));
        assert!(concept.contains("mcp__semctx__code"));
        let filename = t2(SearchKind::Filename, None);
        assert!(filename.contains("mcp__semctx__code"));
        assert!(filename.contains("file discovery"));
    }

    #[test]
    fn messages_do_not_repeat_the_false_grep_claim_or_scold_counts() {
        let all = [
            t1(SearchKind::Content, Some("x")),
            t1(SearchKind::Content, Some("Alpha|Beta")),
            t1(SearchKind::Filename, None),
            t2(SearchKind::Content, Some("x")),
            t2(SearchKind::Content, Some("how does retry work")),
            t2(SearchKind::Filename, None),
        ]
        .join(" ");
        let lc = all.to_lowercase();
        assert!(!lc.contains("unopened"));
        assert!(!lc.contains("already read"));
        assert!(!lc.contains("files you haven't"));
        assert!(!lc.contains("broad built-in searches this segment"));
    }

    #[test]
    fn messages_keep_context_and_local_tools_first_class() {
        let all = [
            t1(SearchKind::Content, Some("parse_config")),
            t1(SearchKind::Content, Some("Alpha|Beta")),
            t1(SearchKind::Content, Some("how retry works")),
            t1(SearchKind::Content, None),
            t1(SearchKind::Filename, None),
            t2(SearchKind::Content, Some("parse_config")),
            t2(SearchKind::Content, Some("Alpha|Beta")),
            t2(SearchKind::Content, Some("how retry works")),
            t2(SearchKind::Content, None),
            t2(SearchKind::Filename, None),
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
                tier1(&steer, SearchKind::Content, Some("parse_config")),
                tier2(&steer, SearchKind::Content, Some("parse_config")),
                tier2(&steer, SearchKind::Filename, None),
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
