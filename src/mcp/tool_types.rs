//! Typed MCP tool input schemas for `code` and `index_codebase`.

use rmcp::schemars;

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

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct IndexCodebaseArgs {
    /// Directory to index. Omit for the launch directory.
    pub path: Option<String>,
}
