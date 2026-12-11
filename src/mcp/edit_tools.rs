//! The symbolic edit tools. Each one asks the server for a grammar-validated
//! plan and applies it to the bound checkout in the same call.

use rmcp::handler::server::{common::Extension, wrapper::Parameters};
use rmcp::{tool, tool_router};

use super::budget::CallBudget;
use super::tool_types::{
    InsertSymbolArgs, RenameSymbolArgs, ReplaceBodyArgs, SafeDeleteSymbolArgs, UndoEditArgs,
    applied_edit_text,
};
use super::{FailureKind, McpServer, ToolError, client, query};

#[tool_router(router = edit_router, vis = "pub(super)")]
impl McpServer {
    #[tool]
    async fn rename_symbol(
        &self,
        Parameters(args): Parameters<RenameSymbolArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<String, ToolError> {
        let client = self
            .client_for("rename_symbol", args.codebase.as_deref(), &budget)
            .await?;
        let request = client::api::RenameSymbolRequest {
            target: args.target,
            new_name: args.new_name,
            include_comments: args.include_comments.unwrap_or(false),
            include_strings: args.include_strings.unwrap_or(false),
            include_unresolved_text: args.include_unresolved_text.unwrap_or(false),
            allow_uncertain: args.allow_uncertain.unwrap_or(false),
        };
        let plan = query::plan_rename(&client, &request).await;
        self.apply_planned(&client, plan, args.run_formatter, "rename_symbol")
            .await
    }

    #[tool]
    async fn safe_delete_symbol(
        &self,
        Parameters(args): Parameters<SafeDeleteSymbolArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<String, ToolError> {
        let client = self
            .client_for("safe_delete_symbol", args.codebase.as_deref(), &budget)
            .await?;
        let request = client::api::SafeDeleteSymbolRequest {
            target: args.target,
            allow_uncertain: args.allow_uncertain.unwrap_or(false),
            allow_public_without_known_consumers: args
                .allow_public_without_known_consumers
                .unwrap_or(false),
            reflection_patterns: args.reflection_patterns,
        };
        let plan = query::plan_safe_delete(&client, &request).await;
        self.apply_planned(&client, plan, args.run_formatter, "safe_delete_symbol")
            .await
    }

    #[tool]
    async fn replace_symbol_body(
        &self,
        Parameters(args): Parameters<ReplaceBodyArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<String, ToolError> {
        let client = self
            .client_for("replace_symbol_body", args.codebase.as_deref(), &budget)
            .await?;
        let request = client::api::ReplaceSymbolBodyRequest {
            target: args.target,
            replacement: args.replacement,
        };
        let plan = query::plan_replace_body(&client, &request).await;
        self.apply_planned(&client, plan, args.run_formatter, "replace_symbol_body")
            .await
    }

    #[tool]
    async fn insert_before_symbol(
        &self,
        Parameters(args): Parameters<InsertSymbolArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<String, ToolError> {
        self.execute_insert(args, true, &budget).await
    }

    #[tool]
    async fn insert_after_symbol(
        &self,
        Parameters(args): Parameters<InsertSymbolArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<String, ToolError> {
        self.execute_insert(args, false, &budget).await
    }

    #[tool]
    async fn undo_edit(
        &self,
        Parameters(args): Parameters<UndoEditArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<String, ToolError> {
        let client = self
            .client_for("undo_edit", args.codebase.as_deref(), &budget)
            .await?;
        let watching = self.watcher_active(&client).await;
        match crate::editing::undo(&client, &args.edit_id, watching).await {
            Ok(outcome) => {
                // As in `apply_server_plan`: the bytes changed, so ask for the
                // reconcile rather than waiting for the watcher.
                self.trigger_sync(&client).await;
                Ok(applied_edit_text("undo_edit", &outcome))
            }
            Err(error) => Err(ToolError::new(
                "undo_edit",
                FailureKind::Refused,
                format!("{error:#}"),
            )),
        }
    }
}

impl McpServer {
    /// Apply a planned edit, or report why the server could not plan it.
    async fn apply_planned(
        &self,
        client: &client::Client,
        plan: anyhow::Result<client::api::WorkspaceEditPlan>,
        run_formatter: Option<bool>,
        operation: &'static str,
    ) -> Result<String, ToolError> {
        match plan {
            Ok(plan) => {
                self.apply_server_plan(client, plan, run_formatter.unwrap_or(false), operation)
                    .await
            }
            Err(error) => Err(ToolError::from_client(
                operation,
                &error.context("planning"),
            )),
        }
    }

    /// Apply a server plan to the checkout. A plan that cannot be applied is a
    /// [`FailureKind::Refused`] error.
    pub(super) async fn apply_server_plan(
        &self,
        client: &client::Client,
        plan: client::api::WorkspaceEditPlan,
        run_formatter: bool,
        operation: &'static str,
    ) -> Result<String, ToolError> {
        let watching = self.watcher_active(client).await;
        match crate::editing::apply(client, &plan, run_formatter, watching).await {
            Ok(outcome) => {
                // The edit is on disk. Ask for the sync now instead of waiting
                // for the watcher's debounce; a burst of edits still costs one
                // reconcile, because the coordinator coalesces triggers.
                self.trigger_sync(client).await;
                Ok(applied_edit_text(operation, &outcome))
            }
            Err(error) => Err(ToolError::new(
                operation,
                FailureKind::Refused,
                format!("{error:#}"),
            )),
        }
    }

    async fn execute_insert(
        &self,
        args: InsertSymbolArgs,
        before: bool,
        budget: &CallBudget,
    ) -> Result<String, ToolError> {
        let operation = if before {
            "insert_before_symbol"
        } else {
            "insert_after_symbol"
        };
        let client = self
            .client_for(operation, args.codebase.as_deref(), budget)
            .await?;
        let request = client::api::InsertSymbolRequest {
            target: args.target,
            source: args.source,
        };
        let plan = query::plan_insert(&client, &request, before).await;
        self.apply_planned(&client, plan, args.run_formatter, operation)
            .await
    }
}
