//! Typed MCP tool input schemas.

use rmcp::schemars;

use crate::query::{DeleteChange, RenameChange};

// Each tool's arg struct derives JsonSchema (the MCP host reads it to learn
// the parameters) and Deserialize (rmcp fills it from the call). Field-level
// `///` docs become per-parameter descriptions in the schema; struct-level
// notes stay as plain `//` comments.

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct CodeArgs {
    /// Short read-only TypeScript or JavaScript program to evaluate. Each
    /// expression statement prints its result, like a REPL.
    pub js: String,
    /// Approximate output token cap (clamped to 400..=32000; default 3000).
    pub budget: Option<u32>,
    /// Codebase id or indexed local directory path. Omit for the launch
    /// repository.
    pub codebase: Option<String>,
}

// The change is one level down because a host can refuse a schema that has
// `oneOf` at its root.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RefactorArgs {
    /// The change to make.
    pub change: RefactorChange,
    /// Codebase id or indexed local directory path. Omit for the launch
    /// repository.
    pub codebase: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
#[schemars(inline)]
pub enum RefactorChange {
    Rename(RenameChange),
    Delete(DeleteChange),
    /// Restore the files of an earlier call.
    Undo {
        /// The `undo id` of that call.
        id: String,
    },
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct IndexCodebaseArgs {
    /// Directory to index. Omit for the launch directory.
    pub path: Option<String>,
}
