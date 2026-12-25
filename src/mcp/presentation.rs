//! How the host of one MCP session shows the tools, as facts.
//!
//! The server reads these facts and never asks which host it serves. The host
//! layer (`crate::host`) states them for each host that it knows.

/// The facts of one session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Presentation {
    /// The name of the host, for a person.
    pub(crate) host: &'static str,
    /// How the host loads some schemas with the session when it defers the
    /// others. `None` for a host that has no such choice.
    pub(crate) preload: Option<Preload>,
    /// Whether the host shows the server instructions once for each session.
    /// Another host can put them before every tool description.
    pub(crate) reads_instructions: bool,
    /// How the host learns which parameter takes the directory that the agent
    /// works in.
    pub(crate) directory_mark: Option<DirectoryMark>,
    /// Whether the host reads `notifications/semctl/sync_status`.
    pub(crate) sync_events: bool,
    /// Whether the host plugin registers a native `code` tool directly. When
    /// true, the MCP server omits `code` from its tool list so the model does
    /// not see duplicate `code` tools, while keeping `index_codebase`, the
    /// shared daemon, and sync notifications.
    pub(crate) native_code_tool: bool,
    /// Whether the host shows MCP tool schemas to the model directly or hides
    /// them behind a generic wrapper tool.
    pub(crate) tool_schemas: ToolSchemas,
}

/// How a host exposes MCP tool descriptions and input schemas to the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolSchemas {
    /// The host passes MCP tool descriptions and input schemas directly.
    Visible,
    /// The host hides MCP tool schemas behind a generic wrapper tool, so the
    /// session manual appends tool argument shapes and the `code` API.
    Hidden,
}

/// How a host that defers tool schemas loads one of them with the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Preload {
    /// The `_meta` key of a tool whose schema loads with the session.
    pub(crate) key: &'static str,
    /// The tool of the host that loads another schema.
    pub(crate) loader: &'static str,
}

/// A schema entry of the parameter that selects the checkout. The host then
/// passes the directory that the agent works in when a call leaves the parameter
/// out. Without it, a call answers for the directory in which the session
/// started, also after the agent moved to another checkout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DirectoryMark {
    pub(crate) key: &'static str,
    pub(crate) value: &'static str,
}

impl Presentation {
    /// A host that semctl does not know. It gets standard tool schemas with no
    /// host-specific metadata keys.
    pub(crate) const UNKNOWN: Self = Self {
        host: "unknown host",
        preload: None,
        reads_instructions: false,
        directory_mark: None,
        sync_events: false,
        native_code_tool: false,
        tool_schemas: ToolSchemas::Visible,
    };
}
