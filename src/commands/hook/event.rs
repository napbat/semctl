//! One lifecycle event of an agent session, in the words of semctl.
//!
//! `crate::host::lifecycle` reads the payload of a host into an [`Event`]. The
//! handlers of this module see only the event, so a new host changes no handler.

use std::borrow::Cow;

use super::message::Steer;
use crate::mcp::presentation::Presentation;
use crate::mcp::profile::{McpToolFlags, ToolSelection};
use crate::mcp::registry::TOOLS;

/// One event, and the session that it comes from.
#[derive(Debug, Clone)]
pub(crate) struct Event {
    pub(crate) moment: Moment,
    /// The id of the session. Empty when the host sends none.
    pub(crate) session: String,
    /// The id of the user turn. Empty when the host sends none.
    pub(crate) turn: String,
    /// The working directory. Empty when the host sends none.
    pub(crate) cwd: String,
    /// Whether the session belongs to a subagent.
    pub(crate) subagent: bool,
    /// The id of the host for the trace. Empty for an unknown host.
    pub(crate) host: &'static str,
    /// The host's own name of the tool, for the trace.
    pub(crate) tool: String,
    /// The facts of the MCP session of the same host.
    pub(crate) presentation: Presentation,
    /// How the agent calls a semctx tool. `None` when the session has none.
    pub(crate) calls: Option<ToolCalls>,
}

/// What happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Moment {
    /// A session started, or its context changed. `cleared` tells that the
    /// earlier context is gone, by a clear or a compaction.
    SessionStart { cleared: bool },
    /// The user sent a prompt.
    Prompt(String),
    /// The agent is about to use a tool.
    BeforeTool(ToolUse),
    /// A tool call succeeded.
    AfterTool(ToolUse),
    /// A tool call failed.
    ToolFailed { tool: ToolUse, error: String },
    /// A subagent started.
    SubagentStart,
}

impl Moment {
    /// The name of the event in the hook contract, in the trace, and in
    /// `SEMCTX_HOOK_DISABLE_EVENTS`.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::SessionStart { .. } => "SessionStart",
            Self::Prompt(_) => "UserPromptSubmit",
            Self::BeforeTool(_) => "PreToolUse",
            Self::AfterTool(_) => "PostToolUse",
            Self::ToolFailed { .. } => "PostToolUseFailure",
            Self::SubagentStart => "SubagentStart",
        }
    }
}

/// What one tool call does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ToolUse {
    /// It calls a semctx tool.
    Semctx,
    /// It searches with a search tool of the host.
    Search(Search),
    /// It runs a shell command.
    Shell { command: String, shell: Shell },
    /// It changes files.
    Edit(Vec<EditedFile>),
    /// It works on one file.
    File(String),
    /// Nothing that semctl reacts to.
    Other,
}

/// One search with a search tool of the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Search {
    pub(crate) kind: SearchKind,
    /// The pattern. Never empty.
    pub(crate) pattern: String,
    /// The path that the search is limited to.
    pub(crate) path: Option<String>,
}

/// Whether a search was over file *content* or file *names*. A name search is
/// enumeration, and steering it to a content tool like `grep` is wrong advice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SearchKind {
    Content,
    Filename,
}

/// The language of a shell command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shell {
    /// The default shell of the platform: a POSIX shell, or `PowerShell` on
    /// Windows.
    Platform,
    PowerShell,
}

/// One edited file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EditedFile {
    /// The path as the tool call names it.
    pub(crate) path: String,
    pub(crate) change: Change,
}

/// How one tool call changed a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Change {
    /// The call wrote the whole file.
    Whole,
    /// The new text of each change, as it now stands in the file.
    Snippets(Vec<String>),
}

/// How the agent of one session calls a semctx tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolCalls {
    /// The text before the name of a tool. Empty when the name stays bare.
    prefix: Cow<'static, str>,
    /// Whether a call is a shell command.
    pub(crate) shell: bool,
}

/// The longest tool prefix that an adapter can state.
const MAX_PREFIX_CHARS: usize = 64;

impl ToolCalls {
    pub(crate) const fn new(prefix: &'static str) -> Self {
        Self {
            prefix: Cow::Borrowed(prefix),
            shell: false,
        }
    }

    /// The calls that an adapter states in its payload. The prefix goes into
    /// text for the model, so a prefix that is not the start of a tool or
    /// command name is dropped, and the names stay bare.
    pub(crate) fn stated(prefix: &str, shell: bool) -> Self {
        let is_name = |c: char| c.is_ascii_alphanumeric() || "_-.: ".contains(c);
        let valid = prefix.chars().count() <= MAX_PREFIX_CHARS && prefix.chars().all(is_name);
        Self {
            prefix: Cow::Owned(if valid { prefix } else { "" }.to_string()),
            shell,
        }
    }

    pub(crate) fn prefix(&self) -> &str {
        &self.prefix
    }
}

impl Event {
    /// How guidance names the tools for this session, which calls them with
    /// `calls`. It names only tools that the MCP session lists.
    ///
    /// The packaged configuration starts `semctl mcp` without `--profile` and
    /// `--tools`, so the configuration file and the default of the host decide,
    /// as in the server.
    pub(super) fn steer(&self, calls: &ToolCalls) -> Steer {
        // An unreadable configuration file leaves the default of the host, as in
        // the server (see `crate::mcp::handler`).
        let config = crate::config::load().map_or_else(
            |_| crate::config::McpToolConfig::default(),
            |config| config.mcp,
        );
        let selection =
            ToolSelection::resolve(&config, &McpToolFlags::default(), &self.presentation);
        Steer::new(calls.clone(), selection, &self.presentation)
    }

    /// An event of a host that semctl does not know, in a session with tools.
    #[cfg(test)]
    pub(super) fn for_test(moment: Moment) -> Self {
        Self {
            moment,
            session: "session".into(),
            turn: "turn".into(),
            cwd: String::new(),
            subagent: false,
            host: "",
            tool: String::new(),
            presentation: Presentation::UNKNOWN,
            calls: Some(ToolCalls::new("")),
        }
    }
}

/// Whether `name` is a host's name of a semctx tool. Every host keeps the name
/// of the tool at the end, and the name of the server before it.
pub(crate) fn names_semctx_tool(name: &str) -> bool {
    name.contains(crate::host::mcp_config::SERVER_NAME)
        && TOOLS.iter().any(|tool| name.ends_with(tool.name))
}
