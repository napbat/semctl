//! The facts that route a repository question to a semctx tool, in one table.
//!
//! A host that defers MCP tool schemas shows the model only the tool names
//! until the model loads a schema. The model then picks the names that match
//! its own tools, such as `grep` and `read_source`, and never sees what the
//! graph tools return. These facts close that gap:
//!
//! - The MCP server sends [`instructions`] to Claude Code for an indexed
//!   checkout. Claude Code shows server instructions once, up to 2 KB.
//! - The `SessionStart` hook names the same routes in its orientation.
//! - A tool result names the graph tools that answer the next question about
//!   its subject ([`follow_up_line`]).

use std::fmt::Write;
use std::sync::atomic::{AtomicBool, Ordering};

use super::profile::ToolSelection;
use super::registry::TOOLS;
use crate::query::FollowUp;

/// One kind of repository question and the tool that answers it.
pub(crate) struct Route {
    /// The question, in a few words.
    pub(crate) need: &'static str,
    /// The tool that answers it.
    pub(crate) tool: &'static str,
    /// What one call returns.
    returns: &'static str,
}

/// The routes, in the order an agent meets the questions.
pub(crate) const ROUTES: &[Route] = &[
    Route {
        need: "concept or unknown location",
        tool: "search_codebase",
        returns: "ranked code locations, each with a 4-line snippet; `expand: true` returns \
                  whole enclosing symbol bodies, so one call can replace a Grep and the Reads \
                  after it",
    },
    Route {
        need: "definition",
        tool: "find_definition",
        returns: "each definition as `path:line:column` with the first lines of its declaration",
    },
    Route {
        need: "uses",
        tool: "find_references",
        returns: "the resolved use sites with read/write marks, without matches in strings or \
                  comments",
    },
    Route {
        need: "callers",
        tool: "who_calls",
        returns: "the calling definitions",
    },
    Route {
        need: "neighbourhood",
        tool: "trace",
        returns: "the definition, its direct callers, and its direct callees",
    },
    Route {
        need: "how A reaches B",
        tool: "call_path",
        returns: "the shortest call chain, in call order",
    },
    Route {
        need: "implementations",
        tool: "implementations_of",
        returns: "the types that implement a trait or an interface",
    },
    Route {
        need: "a file before an edit or an explanation",
        tool: "file_context",
        returns: "its outline, the callers of its top declarations, its imports, and its \
                  importers",
    },
    Route {
        need: "file dependencies",
        tool: "imports",
        returns: "the file-to-file import edges",
    },
    Route {
        need: "repo-wide literal",
        tool: "grep",
        returns: "`path:line: text` rows over every indexed file",
    },
];

/// `a`, `a and b`, or `a, b, and c`.
pub(crate) fn join_clauses(parts: &[String]) -> Option<String> {
    match parts {
        [] => None,
        [one] => Some(one.clone()),
        [first, second] => Some(format!("{first} and {second}")),
        [rest @ .., last] => Some(format!("{}, and {last}", rest.join(", "))),
    }
}

/// The server instructions of a Claude Code session in an indexed checkout,
/// or `None` when the session lists no routed tool.
pub(crate) fn instructions(selection: &ToolSelection) -> Option<String> {
    let routes: Vec<&Route> = ROUTES
        .iter()
        .filter(|route| selection.enables(route.tool))
        .collect();
    if routes.is_empty() {
        return None;
    }
    let mut out = String::from(
        "semctx has indexed this repository. Results name each file by its path relative to \
         the repository root, as `path:line:column`.\n\nOne call answers each question:\n",
    );
    for route in routes {
        writeln!(
            out,
            "- {}: `{}` returns {}.",
            route.need, route.tool, route.returns
        )
        .expect("writing to a String cannot fail");
    }
    let preloaded: Vec<String> = TOOLS
        .iter()
        .filter(|spec| spec.preload && selection.enables(spec.name))
        .map(|spec| format!("`{}`", spec.name))
        .collect();
    if let Some(preloaded) = join_clauses(&preloaded) {
        write!(
            out,
            "\n{preloaded} are loaded with the session. Load another semctx tool through \
             ToolSearch by its name."
        )
        .expect("writing to a String cannot fail");
    }
    out.push_str(
        "\nResults describe the last synced snapshot. Read and Grep show the current bytes of a \
         known file.",
    );
    Some(out)
}

/// The graph tools that answer the next question about a symbol.
const SYMBOL_FOLLOW_UPS: &[(&str, &str)] = &[
    ("find_references", "its uses"),
    ("who_calls", "its callers"),
    ("trace", "its callers and callees"),
];

/// The tools that answer the next question about a file.
const FILE_FOLLOW_UPS: &[(&str, &str)] = &[(
    "file_context",
    "its outline, the callers of its declarations, and its imports",
)];

/// The `next:` line that names the listed tools for `follow_up`, or `None`
/// when the session lists none of them.
pub(crate) fn follow_up_line(follow_up: &FollowUp, selection: &ToolSelection) -> Option<String> {
    let (subject, tools) = match follow_up {
        FollowUp::Symbol(symbol) => (format!("symbol `{symbol}`"), SYMBOL_FOLLOW_UPS),
        FollowUp::File(path) => (format!("file `{path}`"), FILE_FOLLOW_UPS),
    };
    let clauses: Vec<String> = tools
        .iter()
        .filter(|(tool, _)| selection.enables(tool))
        .map(|(tool, returns)| format!("`{tool}` returns {returns}"))
        .collect();
    let clauses = join_clauses(&clauses)?;
    Some(format!("next: for {subject}, {clauses}, in one call each."))
}

/// Which follow-up kinds a session has named. Each kind is named once per
/// session: the tools do not change, and a repeated line costs tokens.
#[derive(Debug, Default)]
pub(crate) struct FollowUpsNamed {
    symbol: AtomicBool,
    file: AtomicBool,
}

impl FollowUpsNamed {
    /// Claim the first naming of the kind of `follow_up`. `false` when this
    /// session has already named it.
    pub(crate) fn claim(&self, follow_up: &FollowUp) -> bool {
        let flag = match follow_up {
            FollowUp::Symbol(_) => &self.symbol,
            FollowUp::File(_) => &self.file,
        };
        !flag.swap(true, Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{McpToolConfig, ToolFilter};
    use crate::mcp::profile::{McpClient, McpToolFlags};

    /// Claude Code shows at most this many characters of server instructions.
    const CLAUDE_CODE_INSTRUCTIONS_CAP: usize = 2048;

    fn claude_code() -> ToolSelection {
        ToolSelection::resolve(
            &McpToolConfig::default(),
            &McpToolFlags::default(),
            McpClient::ClaudeCode,
        )
    }

    #[test]
    fn every_route_names_a_registered_tool_once() {
        let mut seen = std::collections::BTreeSet::new();
        for route in ROUTES {
            assert!(
                TOOLS.iter().any(|spec| spec.name == route.tool),
                "{} is not a registered tool",
                route.tool
            );
            assert!(seen.insert(route.tool), "{} is routed twice", route.tool);
        }
    }

    #[test]
    fn claude_code_instructions_fit_the_host_cap_and_name_the_preloaded_tools() {
        let text = instructions(&claude_code()).expect("Claude Code lists routed tools");
        let chars = text.chars().count();
        assert!(
            chars <= CLAUDE_CODE_INSTRUCTIONS_CAP,
            "{chars} characters: {text}"
        );
        assert!(text.contains("relative to the repository root"), "{text}");
        for route in ROUTES {
            assert!(
                text.contains(&format!("`{}` returns", route.tool)),
                "{text}"
            );
        }
        assert!(
            text.contains(
                "`search_codebase`, `find_definition`, `find_references`, and `who_calls` are \
                 loaded with the session"
            ),
            "{text}"
        );
    }

    #[test]
    fn instructions_leave_out_tools_that_the_session_does_not_list() {
        let config = McpToolConfig {
            tools: Some(ToolFilter {
                deny: vec!["trace".into(), "who_calls".into()],
                ..ToolFilter::default()
            }),
            ..McpToolConfig::default()
        };
        let selection =
            ToolSelection::resolve(&config, &McpToolFlags::default(), McpClient::ClaudeCode);
        let text = instructions(&selection).unwrap();
        assert!(!text.contains("`trace`"), "{text}");
        assert!(!text.contains("`who_calls`"), "{text}");
        assert!(text.contains("`search_codebase`, `find_definition`, and `find_references` are"));
    }

    #[test]
    fn follow_ups_name_the_listed_graph_tools_for_the_subject() {
        let symbol = follow_up_line(&FollowUp::Symbol("dispatch".into()), &claude_code()).unwrap();
        assert_eq!(
            symbol,
            "next: for symbol `dispatch`, `find_references` returns its uses, `who_calls` \
             returns its callers, and `trace` returns its callers and callees, in one call each."
        );
        let file = follow_up_line(&FollowUp::File("src/run.rs".into()), &claude_code()).unwrap();
        assert!(file.starts_with("next: for file `src/run.rs`, `file_context` returns"));

        let core = ToolSelection::resolve(
            &McpToolConfig::default(),
            &McpToolFlags::default(),
            McpClient::Codex,
        );
        let symbol = follow_up_line(&FollowUp::Symbol("dispatch".into()), &core).unwrap();
        assert!(!symbol.contains("`trace`"), "{symbol}");
    }

    #[test]
    fn each_follow_up_kind_is_named_once_per_session() {
        let named = FollowUpsNamed::default();
        assert!(named.claim(&FollowUp::Symbol("a".into())));
        assert!(!named.claim(&FollowUp::Symbol("b".into())));
        assert!(named.claim(&FollowUp::File("a.rs".into())));
        assert!(!named.claim(&FollowUp::File("b.rs".into())));
    }

    #[test]
    fn clauses_join_as_a_list() {
        let parts = |items: &[&str]| items.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(join_clauses(&[]), None);
        assert_eq!(join_clauses(&parts(&["a"])).as_deref(), Some("a"));
        assert_eq!(
            join_clauses(&parts(&["a", "b"])).as_deref(),
            Some("a and b")
        );
        assert_eq!(
            join_clauses(&parts(&["a", "b", "c"])).as_deref(),
            Some("a, b, and c")
        );
    }
}
