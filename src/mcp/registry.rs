//! The registry of MCP tools: one row for each tool.
//!
//! `semctl mcp` exposes `code` (read-only programmable code intelligence),
//! `refactor` (the only tool that writes files), and `index_codebase` (explicit
//! opt-in indexing). `list_tools`, `get_tool`, `call_tool`, the call budget, and
//! `semctl doctor` read this single table.

use rmcp::model::{Meta, Tool, ToolAnnotations};

use super::presentation::{DirectoryMark, Preload, Presentation};

/// What a call to a tool changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolEffect {
    /// The tool only reads.
    ReadOnly,
    /// The tool changes source files of the checkout.
    Write,
    /// The tool registers and syncs a local checkout. A repeat is harmless.
    Index,
}

/// One registered tool.
#[derive(Debug)]
pub(crate) struct ToolSpec {
    pub(crate) name: &'static str,
    /// The Markdown description that hosts show the model.
    pub(crate) doc: &'static str,
    pub(crate) title: &'static str,
    pub(crate) effect: ToolEffect,
    /// Whether a host that defers tool schemas loads this one with the session.
    pub(crate) preload: bool,
}

impl ToolSpec {
    /// Put the description, the title, and the safety annotations of this row
    /// onto a tool that the router built, and what `presentation` adds for its
    /// host.
    pub(crate) fn describe(&self, mut tool: Tool, presentation: &Presentation) -> Tool {
        tool.description = Some(self.doc.into());
        tool.title = Some(self.title.into());
        let annotations = match self.effect {
            ToolEffect::ReadOnly => ToolAnnotations::new().read_only(true),
            ToolEffect::Write => ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(false),
            ToolEffect::Index => ToolAnnotations::new()
                .read_only(false)
                .destructive(false)
                .idempotent(true),
        };
        let mut annotations = annotations.open_world(false);
        annotations.title = Some(self.title.into());
        tool.annotations = Some(annotations);
        if let Some(Preload { key, .. }) = presentation.preload
            && self.preload
        {
            let mut meta = Meta::new();
            meta.insert(key.into(), true.into());
            tool.meta = Some(meta);
        }
        if let Some(mark) = presentation.directory_mark {
            self.mark_directory(&mut tool, mark);
        }
        tool
    }

    /// Mark the parameter that selects the checkout, when the tool has one.
    fn mark_directory(&self, tool: &mut Tool, mark: DirectoryMark) {
        let parameter = if self.name == "index_codebase" {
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
            property.insert(mark.key.into(), mark.value.into());
        }
    }
}

/// The row of the tool `name`, or `None` for a name that no tool has.
pub(crate) fn spec(name: &str) -> Option<&'static ToolSpec> {
    TOOLS.iter().find(|spec| spec.name == name)
}

/// Every tool exposed by `semctl mcp`.
pub(crate) static TOOLS: &[ToolSpec] = &[
    ToolSpec {
        name: "code",
        doc: include_str!("docs/tools/code.md"),
        title: "Query code",
        effect: ToolEffect::ReadOnly,
        preload: true,
    },
    ToolSpec {
        name: "refactor",
        doc: include_str!("docs/tools/refactor.md"),
        title: "Refactor code",
        effect: ToolEffect::Write,
        preload: false,
    },
    ToolSpec {
        name: "index_codebase",
        doc: include_str!("docs/tools/index_codebase.md"),
        title: "Index a codebase",
        effect: ToolEffect::Index,
        preload: false,
    },
];

#[cfg(test)]
mod tests;
