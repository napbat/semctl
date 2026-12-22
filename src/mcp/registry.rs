//! The registry of MCP tools: one row for each tool.
//!
//! A row holds the tool name, its group, the smallest profile that lists it,
//! its description document, its display title, and its effect. The input
//! schema of a tool comes from its argument type through the `#[tool]` router.
//! `list_tools`, `get_tool`, `call_tool`, the call budget, the profile
//! selection, and `semctl doctor` read this table. No other list of tools
//! exists.

use rmcp::model::{Meta, Tool, ToolAnnotations};

use super::profile::Profile;

/// What a tool is for. The groups decide nothing at run time; they order the
/// registry and name the tools in documents and in `semctl doctor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolGroup {
    Search,
    Navigation,
    Structure,
    Flow,
    Orientation,
    Lifecycle,
    Edit,
}

/// What a call to a tool changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolEffect {
    /// The tool only reads.
    ReadOnly,
    /// The tool registers and syncs a local checkout. A repeat is harmless.
    Index,
    /// The tool changes files in the bound checkout.
    Edit {
        /// A repeat of the same call changes nothing more.
        idempotent: bool,
    },
}

/// One registered tool.
#[derive(Debug)]
pub(crate) struct ToolSpec {
    pub(crate) name: &'static str,
    pub(crate) group: ToolGroup,
    /// The smallest profile that lists the tool. A larger profile lists it too.
    pub(crate) profile: Profile,
    /// The Markdown description that hosts show the model.
    pub(crate) doc: &'static str,
    pub(crate) title: &'static str,
    pub(crate) effect: ToolEffect,
    /// Whether Claude Code loads the schema with the session instead of on
    /// demand. Claude Code defers MCP schemas behind its `ToolSearch` tool, and
    /// a model that sees only a name picks the names that match its own tools
    /// (`grep`, `read_source`). A preloaded schema shows what the tool
    /// returns, at the cost of its schema in every request, so only the few
    /// tools that answer the most common questions are preloaded.
    pub(crate) preload: bool,
}

impl ToolSpec {
    /// Whether a call can run without a deadline. An edit has no deadline: a
    /// call cut off after its commit would report a failure for an applied
    /// edit and lose its `edit_id`.
    pub(crate) fn unbounded(&self) -> bool {
        matches!(self.effect, ToolEffect::Edit { .. })
    }

    /// Put the description, the title, and the safety annotations of this
    /// row onto a tool that the router built. With `preload`, a preloaded row
    /// also gets the `anthropic/alwaysLoad` metadata of Claude Code.
    pub(crate) fn describe(&self, mut tool: Tool, preload: bool) -> Tool {
        tool.description = Some(self.doc.into());
        tool.title = Some(self.title.into());
        let annotations = match self.effect {
            ToolEffect::ReadOnly => ToolAnnotations::new().read_only(true),
            ToolEffect::Index => ToolAnnotations::new()
                .read_only(false)
                .destructive(false)
                .idempotent(true),
            ToolEffect::Edit { idempotent } => ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(idempotent),
        };
        let mut annotations = annotations.open_world(false);
        annotations.title = Some(self.title.into());
        tool.annotations = Some(annotations);
        if preload && self.preload {
            let mut meta = Meta::new();
            meta.insert(ALWAYS_LOAD.into(), true.into());
            tool.meta = Some(meta);
        }
        tool
    }
}

/// The tool metadata key that makes Claude Code load a schema with the session.
pub(crate) const ALWAYS_LOAD: &str = "anthropic/alwaysLoad";

/// The schema key by which Oh My Pi passes the directory of its shell in a
/// parameter that the caller leaves out.
pub(crate) const SHELL_DIRECTORY: &str = "x-omp-path";

/// Let the shell directory select the checkout that `tool` answers for.
///
/// Oh My Pi runs semctx tools as bash commands, but the MCP server keeps the
/// directory in which the session started. Without this mark, a command after
/// `cd <worktree>` answers for the wrong checkout and does not say so. Oh My Pi
/// passes the directory only when it differs from the session's.
pub(crate) fn follow_shell_directory(mut tool: Tool) -> Tool {
    let parameter = if tool.name == "index_codebase" {
        "path"
    } else {
        "codebase"
    };
    let schema = std::sync::Arc::make_mut(&mut tool.input_schema);
    if let Some(property) = schema
        .get_mut("properties")
        .and_then(|properties| properties.get_mut(parameter))
        .and_then(serde_json::Value::as_object_mut)
    {
        property.insert(SHELL_DIRECTORY.into(), "cwd".into());
    }
    tool
}

/// The row of the tool `name`, or `None` for a name that no tool has.
pub(crate) fn spec(name: &str) -> Option<&'static ToolSpec> {
    TOOLS.iter().find(|spec| spec.name == name)
}

macro_rules! tool {
    (preload $name:literal, $group:ident, $profile:ident, $title:literal, $effect:expr) => {
        ToolSpec {
            preload: true,
            ..tool!($name, $group, $profile, $title, $effect)
        }
    };
    ($name:literal, $group:ident, $profile:ident, $title:literal, $effect:expr) => {
        ToolSpec {
            name: $name,
            group: ToolGroup::$group,
            profile: Profile::$profile,
            doc: include_str!(concat!("docs/tools/", $name, ".md")),
            title: $title,
            effect: $effect,
            preload: false,
        }
    };
}

const READ: ToolEffect = ToolEffect::ReadOnly;
const EDIT: ToolEffect = ToolEffect::Edit { idempotent: false };

/// Every tool, in the order of the server instructions.
///
/// The lifecycle tools are in the core profile. The unindexed-repository
/// notice, the first-index wait, and the freshness footer tell the model to
/// call them, so a profile without them would give instructions that the model
/// cannot follow.
pub(crate) static TOOLS: &[ToolSpec] = &[
    tool!(preload "search_codebase", Search, Core, "Search code", READ),
    tool!("search_symbols", Search, Core, "Search symbols", READ),
    tool!("grep", Search, Core, "Search text", READ),
    tool!(
        preload "find_definition",
        Navigation,
        Core,
        "Find definitions",
        READ
    ),
    tool!(
        preload "find_references",
        Navigation,
        Core,
        "Find references",
        READ
    ),
    tool!(preload "who_calls", Navigation, Core, "Find callers", READ),
    tool!("file_outline", Navigation, Core, "Show file outline", READ),
    tool!("read_source", Navigation, Core, "Read indexed source", READ),
    tool!("file_context", Navigation, Core, "Show file context", READ),
    tool!(
        "implementations_of",
        Navigation,
        Standard,
        "Find implementations",
        READ
    ),
    tool!(
        "symbol_at_position",
        Navigation,
        Standard,
        "Find symbol at position",
        READ
    ),
    tool!(
        "batch_lookup",
        Navigation,
        Standard,
        "Look up symbols",
        READ
    ),
    tool!(
        "expand_chunk",
        Navigation,
        Standard,
        "Expand source context",
        READ
    ),
    tool!("call_path", Structure, Standard, "Trace a call path", READ),
    tool!("trace", Structure, Standard, "Trace a symbol", READ),
    tool!("call_graph", Structure, Standard, "Show call graph", READ),
    tool!(
        "type_hierarchy",
        Structure,
        Standard,
        "Show type hierarchy",
        READ
    ),
    tool!("cycles", Structure, Standard, "Find call cycles", READ),
    tool!("unused", Structure, Standard, "Find unused symbols", READ),
    tool!(
        "duplicates",
        Structure,
        Standard,
        "Find duplicate code",
        READ
    ),
    tool!("imports", Structure, Standard, "Show imports", READ),
    tool!(
        "symbol_edges",
        Structure,
        Standard,
        "Show symbol connections",
        READ
    ),
    tool!(
        "external_links",
        Structure,
        Standard,
        "Show external references",
        READ
    ),
    tool!("reaches", Flow, Full, "Trace outgoing data flow", READ),
    tool!("flows_into", Flow, Full, "Trace incoming data flow", READ),
    tool!(
        "flows_between",
        Flow,
        Full,
        "Trace data flow between symbols",
        READ
    ),
    tool!("list_codebases", Orientation, Full, "List codebases", READ),
    tool!(
        "current_context",
        Orientation,
        Full,
        "Show codebase context",
        READ
    ),
    tool!("list_files", Orientation, Full, "List indexed files", READ),
    tool!("file_tree", Orientation, Full, "Show file tree", READ),
    tool!("list_projects", Orientation, Full, "List projects", READ),
    tool!(
        "list_domains",
        Orientation,
        Full,
        "List search domains",
        READ
    ),
    tool!(
        "index_codebase",
        Lifecycle,
        Core,
        "Index a codebase",
        ToolEffect::Index
    ),
    tool!("sync_status", Lifecycle, Core, "Show index status", READ),
    tool!("rename_symbol", Edit, Core, "Rename a symbol", EDIT),
    tool!("safe_delete_symbol", Edit, Core, "Delete a symbol", EDIT),
    tool!(
        "replace_symbol_body",
        Edit,
        Core,
        "Replace a symbol body",
        EDIT
    ),
    tool!(
        "insert_before_symbol",
        Edit,
        Core,
        "Insert before a symbol",
        EDIT
    ),
    tool!(
        "insert_after_symbol",
        Edit,
        Core,
        "Insert after a symbol",
        EDIT
    ),
    tool!(
        "undo_edit",
        Edit,
        Core,
        "Undo a symbol edit",
        ToolEffect::Edit { idempotent: true }
    ),
];

#[cfg(test)]
mod tests;
