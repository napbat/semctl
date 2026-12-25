//! MCP tool-router definitions.

use rmcp::{
    handler::server::{common::Extension, router::tool::ToolRouter, wrapper::Parameters},
    model::CallToolResult,
    tool, tool_router,
};

use super::envelope;
use super::tool_types::{CodeArgs, IndexCodebaseArgs, RefactorArgs};
use super::{CallBudget, McpServer, ToolError};
use crate::code::LiveTarget;
use crate::code::model::CodeRequest;
use crate::code::service::{CodeInput, execute_fixture, execute_live_resolved};

// Tool descriptions come from the registry (`registry.rs`), which embeds
// `docs/tools/<name>.md`: the `#[tool]` macro's `description` is a string
// literal that cannot take `include_str!`, so the handler applies the Markdown
// description to each listed tool.
#[tool_router]
impl McpServer {
    #[tool]
    async fn code(
        &self,
        Parameters(args): Parameters<CodeArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let input = CodeInput {
            js: args.js,
            budget: args.budget,
            codebase: args.codebase,
        };
        if self.shared.context.code_fixture.is_some() {
            let execution = execute_fixture(
                &self.shared.context,
                &self.shared.engine,
                &input,
                Some(self.dir().await.clone()),
            )
            .await?;
            return Ok(envelope::finish_execution(execution));
        }

        let (client, dir) = self
            .resolve_client("code", input.codebase.as_deref(), &budget)
            .await?;
        let target = LiveTarget {
            client: client.clone(),
            fallback_root: self.dir().await.clone(),
            coordinator: self.leased_coordinator(&client).await,
            ready: Box::pin(self.await_first_index("code", dir.as_deref(), &client, &budget)),
        };
        let execution = execute_live_resolved(
            &self.shared.context,
            &self.shared.engine,
            &self.shared.base,
            target,
            &budget,
            CodeRequest::new(input.js, input.budget),
        )
        .await?;
        Ok(envelope::finish_execution(execution))
    }

    #[tool]
    async fn refactor(
        &self,
        Parameters(args): Parameters<RefactorArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<String, ToolError> {
        self.refactor_checkout(args, &budget).await
    }

    #[tool]
    async fn index_codebase(
        &self,
        Parameters(args): Parameters<IndexCodebaseArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<String, ToolError> {
        self.index_checkout(args, &budget).await
    }
}

/// Every tool of the server, as [`super::registry::TOOLS`] lists them.
pub(super) fn router() -> ToolRouter<McpServer> {
    McpServer::tool_router()
}
