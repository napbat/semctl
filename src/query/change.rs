//! One symbolic change of a checkout. The `plan` object of `code` and the
//! `refactor` tool name it in this form.

use anyhow::Result;
use rmcp::schemars;
use serde::{Deserialize, Serialize};

use crate::client::{Client, api};

/// Rename one declaration and every reference that the graph binds to it.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent opt-ins of the server protocol"
)]
pub struct RenameChange {
    /// Declaration to rename: its qualified name, or `path:line:column`.
    pub target: String,
    /// New identifier.
    pub to: String,
    /// Also rename the old name in comments.
    #[serde(default)]
    pub include_comments: bool,
    /// Also rename the old name in string literals.
    #[serde(default)]
    pub include_strings: bool,
    /// With `allow_uncertain`, also rename matches that the compiler did not bind.
    #[serde(default)]
    pub include_unresolved_text: bool,
    /// Continue when a site is uncertain. Without it, such a site refuses the change.
    #[serde(default)]
    pub allow_uncertain: bool,
}

/// Delete one declaration that nothing uses.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub struct DeleteChange {
    /// Declaration to delete: its qualified name, or `path:line:column`.
    pub target: String,
    /// Continue when a use is uncertain. Without it, such a use refuses the change.
    #[serde(default)]
    pub allow_uncertain: bool,
    /// Permit a public declaration when no consumer is known.
    #[serde(default)]
    pub allow_public_without_known_consumers: bool,
    /// Name patterns that reflection reaches. A match refuses the change.
    #[serde(default)]
    pub reflection_patterns: Vec<String>,
}

/// A change that the server can plan.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SymbolChange {
    /// See [`RenameChange`].
    Rename(RenameChange),
    /// See [`DeleteChange`].
    Delete(DeleteChange),
}

/// Ask the server for the plan of `change`. The request changes nothing.
pub async fn plan_change(client: &Client, change: &SymbolChange) -> Result<api::WorkspaceEditPlan> {
    match change {
        SymbolChange::Rename(rename) => {
            let request = api::RenameSymbolRequest {
                target: api::SymbolTargetRequest::from_text(&rename.target),
                new_name: rename.to.clone(),
                include_comments: rename.include_comments,
                include_strings: rename.include_strings,
                include_unresolved_text: rename.include_unresolved_text,
                allow_uncertain: rename.allow_uncertain,
            };
            super::plan_rename(client, &request).await
        }
        SymbolChange::Delete(delete) => {
            let request = api::SafeDeleteSymbolRequest {
                target: api::SymbolTargetRequest::from_text(&delete.target),
                allow_uncertain: delete.allow_uncertain,
                allow_public_without_known_consumers: delete.allow_public_without_known_consumers,
                reflection_patterns: (!delete.reflection_patterns.is_empty())
                    .then(|| delete.reflection_patterns.clone()),
            };
            super::plan_safe_delete(client, &request).await
        }
    }
}
