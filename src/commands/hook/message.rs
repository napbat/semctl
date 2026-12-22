//! The nudge copy. Static and local. Tool names are fully qualified so they
//! stay unambiguous against the built-in search tools; the exact prefix is a
//! host contract because Claude Code and OMP namespace plugin MCP servers
//! differently from Codex.
//!
//! The copy names only tools that the host's session lists. [`Steer`] holds
//! the tool selection that `semctl mcp` makes for the host (see
//! `crate::mcp::profile`), and a clause whose tools are all hidden is left
//! out. A message with no clause left is not sent.
//!
//! The message never claims the built-in Grep/Glob "miss unopened files" (they
//! search the working tree). It argues semctl's real edge: the symbol graph,
//! semantic retrieval, ranking, cheaper focused results, indexed literal search,
//! and — for filename enumeration — the indexed file listing.

/// Whether the built-in search was over file *content* or file *names* — a Glob
/// / `find` / `Get-ChildItem -Recurse` is enumeration, and steering it toward a
/// content tool like `grep` would be wrong advice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchKind {
    Content,
    Filename,
}

/// How the host exposes tools from the `semctx` MCP server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ToolNameStyle {
    /// Codex exposes the plugin's server as `mcp__semctx__<tool>`.
    #[default]
    CodexPlugin,
    /// Claude Code qualifies plugin MCP servers with both the plugin and server
    /// names: `mcp__plugin_semctx_semctx__<tool>`.
    ClaudePlugin,
    /// OMP exposes a native package server named `semctx` without a plugin prefix.
    OmpNative,
    /// OMP namespaces a marketplace server as `semctx:semctx`, which its tool
    /// bridge sanitizes to `mcp__semctx_semctx_<tool>`.
    OmpMarketplace,
    /// OMP presents a large native package server as one bash command with a
    /// subcommand for each tool: `mcp-semctx <tool>`.
    OmpNativeCommand,
    /// The same for a marketplace server: `mcp-semctx_semctx <tool>`.
    OmpMarketplaceCommand,
}

impl ToolNameStyle {
    pub(super) const fn prefix(self) -> &'static str {
        match self {
            Self::CodexPlugin => "mcp__semctx__",
            Self::ClaudePlugin => "mcp__plugin_semctx_semctx__",
            Self::OmpNative => "mcp__semctx_",
            Self::OmpMarketplace => "mcp__semctx_semctx_",
            Self::OmpNativeCommand => "mcp-semctx ",
            Self::OmpMarketplaceCommand => "mcp-semctx_semctx ",
        }
    }
}

use crate::mcp::profile::{McpClient, ToolSelection};
use crate::mcp::steering::join_clauses;

/// How the copy names semctx tools for one host session: the host prefix and
/// the tools that the session lists.
#[derive(Debug, Clone)]
pub struct Steer {
    style: ToolNameStyle,
    selection: ToolSelection,
}

impl Steer {
    pub(crate) fn new(style: ToolNameStyle, selection: ToolSelection) -> Self {
        Self { style, selection }
    }

    /// A session that lists every tool.
    #[cfg(test)]
    pub(crate) fn full(style: ToolNameStyle) -> Self {
        Self::new(style, ToolSelection::full())
    }

    /// The MCP client that a host of this naming style reports in
    /// `initialize`, so the hook selects the same tools as the server.
    pub(crate) fn client(style: ToolNameStyle) -> McpClient {
        match style {
            ToolNameStyle::CodexPlugin => McpClient::Codex,
            ToolNameStyle::ClaudePlugin => McpClient::ClaudeCode,
            ToolNameStyle::OmpNative
            | ToolNameStyle::OmpMarketplace
            | ToolNameStyle::OmpNativeCommand
            | ToolNameStyle::OmpMarketplaceCommand => McpClient::Omp,
        }
    }

    /// How the agent of this host reaches a linked worktree of the indexed
    /// repository, and how it calls the tools when they are bash commands.
    pub(crate) fn worktree_note(&self) -> String {
        match self.style {
            ToolNameStyle::OmpNativeCommand | ToolNameStyle::OmpMarketplaceCommand => format!(
                "Run these tools in bash as `{}<tool>`; `--help` after the tool lists its \
                 arguments. A linked Git worktree of this repository is covered too: run the \
                 command after `cd` into the worktree.",
                self.style.prefix()
            ),
            _ => "A linked Git worktree of this repository is covered too: pass its path as \
                  `codebase`."
                .to_string(),
        }
    }

    pub(crate) fn enables(&self, tool: &str) -> bool {
        self.selection.enables(tool)
    }

    /// The listed tools of `tools`, host-qualified, as `` `a` / `b` ``.
    pub(crate) fn qualified(&self, tools: &[&str]) -> Option<String> {
        self.names(tools, self.style.prefix())
    }

    /// The listed tools of `tools` without the host prefix.
    pub(crate) fn bare(&self, tools: &[&str]) -> Option<String> {
        self.names(tools, "")
    }

    fn names(&self, tools: &[&str], prefix: &str) -> Option<String> {
        let listed: Vec<String> = tools
            .iter()
            .filter(|tool| self.enables(tool))
            .map(|tool| format!("`{prefix}{tool}`"))
            .collect();
        (!listed.is_empty()).then(|| listed.join(" / "))
    }

    /// `use A for x, B for y, and C for z`, from the clauses whose tools are
    /// listed. `None` when no clause has a listed tool.
    fn route(&self, clauses: &[(&[&str], &str)]) -> Option<String> {
        let parts: Vec<String> = clauses
            .iter()
            .filter_map(|(tools, purpose)| {
                self.qualified(tools)
                    .map(|names| format!("{names} {purpose}"))
            })
            .collect();
        join_clauses(&parts)
    }
}

const SYMBOL_TOOLS: &[&str] = &["find_definition", "find_references", "who_calls"];
const CONCEPT_TOOLS: &[&str] = &["search_codebase"];
const FILE_TOOLS: &[&str] = &["list_files", "file_tree"];
const LITERAL_TOOLS: &[&str] = &["grep"];

/// What the (content) search pattern looks like, so Tier 2 can name the right tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QueryKind {
    /// A single bare identifier — a symbol.
    Symbol,
    /// Multiple words — a concept for semantic search.
    Concept,
    /// A regex / literal string — an indexed literal sweep.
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
pub fn tier1(steer: &Steer) -> Option<String> {
    let route = steer.route(&[
        (SYMBOL_TOOLS, "for known symbols"),
        (CONCEPT_TOOLS, "for concepts"),
        (FILE_TOOLS, "for repository-wide file discovery"),
        (LITERAL_TOOLS, "for exhaustive indexed literals"),
    ])?;
    Some(format!(
        "semctl — use the freshest relevant evidence already available. When more \
         repository evidence is needed, use {route}. Local Read/Grep/Glob fits current \
         bytes at a known path or a narrow file-scoped check. See the codebase-retrieval skill."
    ))
}

/// Tier 2: balanced, tailored guidance after repeated broad built-in searches.
pub fn tier2(
    steer: &Steer,
    kind: SearchKind,
    eligible_count: u32,
    pattern: Option<&str>,
) -> Option<String> {
    let lead = format!(
        "semctl — {eligible_count} broad built-in searches this segment. Continue \
         from existing context or available tool results when they supply the needed evidence. "
    );
    let tail = match kind {
        SearchKind::Filename => {
            let tools = steer.qualified(FILE_TOOLS)?;
            format!(
                "For unresolved repository-wide file discovery, {tools} provide the \
                 indexed tree directly. Local glob/find fits a known path or narrow check."
            )
        }
        SearchKind::Content => match classify(pattern) {
            QueryKind::Symbol => {
                let sym = pattern.map_or_default(str::trim);
                let tools = steer.qualified(SYMBOL_TOOLS)?;
                format!(
                    "For unresolved cross-file evidence about `{sym}`, {tools} provide \
                     precise graph results. Local reads and file-scoped search fit current \
                     bytes or narrow checks."
                )
            }
            QueryKind::Concept => {
                let tools = steer.qualified(CONCEPT_TOOLS)?;
                format!(
                    "For unresolved repository concepts, {tools} provides ranked, focused \
                     hits across the index. Existing context and known-file reads remain \
                     valid when they supply the needed detail."
                )
            }
            QueryKind::Literal | QueryKind::Unknown => {
                let route = steer.route(&[
                    (CONCEPT_TOOLS, "for concepts"),
                    (SYMBOL_TOOLS, "for known symbols"),
                    (LITERAL_TOOLS, "for an exhaustive indexed literal sweep"),
                ])?;
                format!(
                    "Route missing repository evidence by shape: {route}. Local tools fit \
                     known paths, current bytes, and narrow checks."
                )
            }
        },
    };
    Some(format!("{lead}{tail}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{McpToolConfig, ToolFilter};
    use crate::mcp::profile::McpToolFlags;

    const CODEX: ToolNameStyle = ToolNameStyle::CodexPlugin;

    fn t1(style: ToolNameStyle) -> String {
        tier1(&Steer::full(style)).expect("a full session lists the tier 1 tools")
    }

    fn t2(style: ToolNameStyle, kind: SearchKind, count: u32, pattern: Option<&str>) -> String {
        tier2(&Steer::full(style), kind, count, pattern).expect("a full session lists the tools")
    }

    /// The session that `semctl mcp` gives `style` with this config table.
    fn session(style: ToolNameStyle, config: &McpToolConfig) -> Steer {
        let selection =
            ToolSelection::resolve(config, &McpToolFlags::default(), Steer::client(style));
        Steer::new(style, selection)
    }

    fn denying(tools: &[&str]) -> McpToolConfig {
        McpToolConfig {
            profile: Some("full".into()),
            tools: Some(ToolFilter {
                allow: Vec::new(),
                deny: tools.iter().map(ToString::to_string).collect(),
            }),
        }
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
    fn tier2_symbol_names_the_graph_tools_and_the_symbol() {
        let m = t2(CODEX, SearchKind::Content, 5, Some("parse_config"));
        assert!(m.contains("parse_config"));
        assert!(m.contains("mcp__semctx__find_definition"));
        assert!(m.contains("5 broad built-in searches"));
    }

    #[test]
    fn tier2_concept_names_search_codebase() {
        let m = t2(CODEX, SearchKind::Content, 8, Some("how does retry work"));
        assert!(m.contains("mcp__semctx__search_codebase"));
    }

    #[test]
    fn tier2_filename_routes_to_file_tools_not_grep() {
        let m = t2(CODEX, SearchKind::Filename, 5, None);
        assert!(m.contains("mcp__semctx__list_files"));
        assert!(m.contains("mcp__semctx__file_tree"));
        // A filename nudge must never tell the agent to grep.
        assert!(!m.contains("mcp__semctx__grep"));
    }

    #[test]
    fn tier2_tails_read_as_clean_sentences() {
        // The lead ends "segment. " so each tail must start capitalized.
        for m in [
            t2(CODEX, SearchKind::Content, 5, Some("how does retry work")),
            t2(CODEX, SearchKind::Content, 5, Some(r"foo\(")),
            t2(CODEX, SearchKind::Filename, 5, None),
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
            t1(CODEX),
            t2(CODEX, SearchKind::Content, 5, Some("x")),
            t2(CODEX, SearchKind::Filename, 5, None)
        );
        let lc = all.to_lowercase();
        assert!(!lc.contains("unopened"));
        assert!(!lc.contains("already read"));
        assert!(!lc.contains("files you haven't"));
    }

    #[test]
    fn messages_keep_context_and_local_tools_first_class() {
        let all = [
            t1(CODEX),
            t2(CODEX, SearchKind::Content, 5, Some("x")),
            t2(CODEX, SearchKind::Filename, 5, None),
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

    #[test]
    fn messages_name_only_real_tools() {
        for names in [
            ToolNameStyle::CodexPlugin,
            ToolNameStyle::ClaudePlugin,
            ToolNameStyle::OmpNative,
            ToolNameStyle::OmpMarketplace,
        ] {
            let all = format!(
                "{} {} {}",
                t1(names),
                t2(names, SearchKind::Content, 5, Some("x")),
                t2(names, SearchKind::Filename, 5, None)
            );
            for bare in [
                "find_definition",
                "find_references",
                "who_calls",
                "search_codebase",
                "grep",
                "list_files",
                "file_tree",
            ] {
                assert!(
                    all.contains(&format!("{}{bare}", names.prefix())),
                    "missing {bare} for {names:?}"
                );
            }
        }
    }

    #[test]
    fn omp_native_uses_the_package_server_prefix() {
        let message = t1(ToolNameStyle::OmpNative);
        assert!(message.contains("`mcp__semctx_search_codebase`"));
        assert!(!message.contains("mcp__semctx_semctx_"));
    }

    #[test]
    fn omp_marketplace_uses_namespaced_server_prefix() {
        let message = t1(ToolNameStyle::OmpMarketplace);
        assert!(message.contains("`mcp__semctx_semctx_search_codebase`"));
        assert!(!message.contains("mcp__semctx__"));
    }

    #[test]
    fn claude_plugin_uses_plugin_and_server_names_in_prefix() {
        let message = t1(ToolNameStyle::ClaudePlugin);
        assert!(message.contains("`mcp__plugin_semctx_semctx__search_codebase`"));
        assert!(!message.contains("`mcp__semctx__search_codebase`"));
    }

    /// Every tool that any message names must be listed in the session the
    /// host gets by default, or the message steers to a tool it cannot call.
    #[test]
    fn default_profiles_never_steer_to_a_hidden_tool() {
        for style in [
            ToolNameStyle::CodexPlugin,
            ToolNameStyle::ClaudePlugin,
            ToolNameStyle::OmpNative,
        ] {
            let steer = session(style, &McpToolConfig::default());
            let copy = [
                tier1(&steer),
                tier2(&steer, SearchKind::Content, 5, Some("parse_config")),
                tier2(&steer, SearchKind::Content, 5, Some("how retry works")),
                tier2(&steer, SearchKind::Content, 5, Some("foo|bar")),
                tier2(&steer, SearchKind::Filename, 5, None),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
            for spec in crate::mcp::registry::TOOLS {
                let named = copy.contains(&format!("`{}{}`", style.prefix(), spec.name));
                assert!(
                    !named || steer.enables(spec.name),
                    "{style:?} copy names hidden tool {}: {copy}",
                    spec.name
                );
            }
        }
    }

    #[test]
    fn a_denied_tool_leaves_the_copy_and_a_clause_without_tools_drops_out() {
        let steer = session(CODEX, &denying(&["who_calls", "list_files", "file_tree"]));

        let first = tier1(&steer).expect("other tools stay listed");
        assert!(!first.contains("who_calls"), "{first}");
        assert!(first.contains("`mcp__semctx__find_definition`"), "{first}");
        assert!(!first.contains("file discovery"), "{first}");
        assert!(
            tier2(&steer, SearchKind::Filename, 5, None).is_none(),
            "no file tool is listed, so a filename reminder has nothing to name"
        );
    }

    #[test]
    fn a_session_without_discovery_tools_gets_no_reminder() {
        let steer = session(
            CODEX,
            &denying(&[
                "search_codebase",
                "find_definition",
                "find_references",
                "who_calls",
                "grep",
                "list_files",
                "file_tree",
            ]),
        );

        assert!(tier1(&steer).is_none());
        assert!(tier2(&steer, SearchKind::Content, 5, Some("x")).is_none());
    }
}
