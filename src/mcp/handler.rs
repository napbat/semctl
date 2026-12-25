//! The MCP request handler: `initialize`, `tools/list`, and `tools/call`.
//!
//! Every tool request passes through here, so the call budget and result
//! renderer apply to both `code` and `index_codebase` in the same way.

use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    handler::server::tool::ToolCallContext,
    model::{
        CallToolRequestParams, CallToolResult, Implementation, InitializeRequestParams,
        InitializeResult, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerInfo,
        Tool,
    },
    service::{NotificationContext, RequestContext},
};
use tokio::time::Instant;

use super::budget::{call_budget, deadline_result};
use super::presentation::Presentation;
use super::{McpServer, envelope, registry, steering};
use crate::client::PartialAnswer;

impl McpServer {
    /// How this session shows its tools. See `Shared::presentation`.
    fn presentation(&self) -> &Presentation {
        const UNKNOWN: &Presentation = &Presentation::UNKNOWN;
        self.shared.presentation.get().unwrap_or(UNKNOWN)
    }

    /// Whether the launch checkout has a known index: a pinned codebase, or
    /// the codebase cache entry that `semctl index` recorded. It reads local
    /// state only, so `initialize` never waits on the server.
    async fn index_known(&self) -> bool {
        if self.shared.pinned {
            return true;
        }
        let dir = self.dir().await.clone();
        tokio::task::spawn_blocking(move || {
            crate::config::load().is_ok_and(|config| config.cached_codebase_for(&dir).is_some())
        })
        .await
        .unwrap_or(false)
    }

    fn listed(&self) -> impl Iterator<Item = Tool> + '_ {
        let presentation = self.presentation();
        self.tool_router
            .list_all()
            .into_iter()
            .filter_map(move |tool| {
                if presentation.native_code_tool && tool.name == "code" {
                    return None;
                }
                let spec = registry::spec(&tool.name)?;
                Some(spec.describe(tool, presentation))
            })
    }
}

impl ServerHandler for McpServer {
    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, ErrorData> {
        let client_name = &request.client_info.name;
        let mut presentation = crate::host::presentation_of(client_name);
        // Preloaded schemas and instructions cost context in every session, so
        // only a session whose checkout has an index gets them.
        let costs_context = presentation.preload.is_some() || presentation.reads_instructions;
        if costs_context && !self.index_known().await {
            presentation.preload = None;
            presentation.reads_instructions = false;
        }
        let _ = self.shared.presentation.set(presentation);
        context.peer.set_peer_info(request);
        let mut info = self.get_info();
        if presentation.reads_instructions {
            info.instructions = Some(steering::instructions(presentation.preload));
        }
        Ok(info)
    }

    async fn on_initialized(&self, context: NotificationContext<RoleServer>) {
        if self.presentation().sync_events {
            self.shared.sync_notifications.start(context.peer).await;
        } else {
            self.shared.sync_notifications.stop();
        }
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let spec = registry::spec(&request.name);
        let op = spec.map_or("tool call", |spec| spec.name);
        let tool_deadline = self.shared.context.tool_deadline;
        let budget = call_budget(Instant::now(), tool_deadline);
        context.extensions.insert(budget.clone());
        let call = self
            .tool_router
            .call(ToolCallContext::new(self, request, context));
        let result = match budget.run(call).await {
            Ok(result) => result?,
            Err(_) => deadline_result(op, tool_deadline),
        };
        if result.is_error == Some(true)
            || result
                .meta
                .as_ref()
                .is_some_and(|meta| meta.contains_key("semctlFreshness"))
        {
            return Ok(result);
        }
        let record = budget.take_record();
        let mut partial = budget.take_partial_answers();
        if let Some(subject) = &record.subject
            && partial.iter().any(PartialAnswer::needs_local_sync)
            && let Some(progress) = self
                .checkout_status(subject)
                .await
                .and_then(|status| status.sync_progress)
        {
            for answer in &mut partial {
                answer.set_local_sync(&progress);
            }
        }
        let freshness = match &record.subject {
            Some(subject) if result.is_error != Some(true) => {
                self.freshness(subject, &budget).await
            }
            _ => None,
        };
        Ok(envelope::finish(
            result,
            &record,
            &partial,
            freshness.as_ref(),
        ))
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> + Send + '_ {
        std::future::ready(Ok(ListToolsResult {
            tools: self.listed().collect(),
            meta: None,
            next_cursor: None,
        }))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        let presentation = self.presentation();
        if presentation.native_code_tool && name == "code" {
            return None;
        }
        let spec = registry::spec(name)?;
        self.tool_router
            .get(name)
            .cloned()
            .map(|tool| spec.describe(tool, presentation))
    }

    fn get_info(&self) -> ServerInfo {
        let mut info = ServerInfo::default();
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        info.server_info = Implementation::new("semctx", env!("CARGO_PKG_VERSION"))
            .with_title("semctx code intelligence")
            .with_description("Query and index codebases with semctl.")
            .with_website_url(env!("CARGO_PKG_REPOSITORY"));
        info
    }
}

#[cfg(test)]
mod tests;
