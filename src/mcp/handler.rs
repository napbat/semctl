//! The MCP request handler: `initialize`, `tools/list`, and `tools/call`.
//!
//! Every tool request passes through here, so the tool selection of the
//! session, the call budget, and the result renderer apply to every tool in
//! the same way.

use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    handler::server::tool::ToolCallContext,
    model::{
        CallToolRequestParams, CallToolResult, Implementation, InitializeRequestParams,
        InitializeResult, IntoContents, ListToolsResult, PaginatedRequestParams,
        ServerCapabilities, ServerInfo, Tool,
    },
    service::{NotificationContext, RequestContext},
};
use tokio::time::Instant;
use tracing::{info, warn};

use super::budget::{call_budget, deadline_result};
use super::profile::{McpClient, ToolSelection};
use super::{McpServer, envelope, registry, steering};
use crate::client::PartialAnswer;
use crate::query::{FailureKind, ToolError};

impl McpServer {
    /// The tools of this session.
    ///
    /// `initialize` decides the selection. A host cannot reach `tools/list` or
    /// `tools/call` before it, because the transport answers every other
    /// request before `initialize` with an error (see `pre_initialize`). A
    /// test that drives a handler without `initialize` gets every tool.
    fn selection(&self) -> &ToolSelection {
        self.shared.selection.get_or_init(ToolSelection::full)
    }

    /// Decide the tools of this session from the configuration file, the
    /// command-line flags, and the client that `initialize` names.
    async fn select_tools(&self, client_name: &str) {
        let client = McpClient::from_client_name(client_name);
        let config = match self.shared.context.tool_config.load().await {
            Ok(config) => config,
            Err(error) => {
                // A broken config file must not stop the session; the flags
                // and the client default still apply.
                warn!(
                    error = format!("{error:#}"),
                    "ignoring the [mcp] table of an unreadable config"
                );
                crate::config::McpToolConfig::default()
            }
        };
        let selection = ToolSelection::resolve(&config, &self.shared.context.tool_flags, client);
        info!(
            client = client_name,
            profile = %selection.profile,
            source = %selection.source,
            tools = selection.len(),
            "selected the MCP tools of this session"
        );
        // A second `initialize` on one session is a host error; the first
        // selection stays, so the listed tools never change under the host.
        let _ = self.shared.selection.set(selection);
    }

    /// Whether `tools/list` marks the preloaded tools. See `Shared::preload`.
    fn preload(&self) -> bool {
        self.shared.preload.get().copied().unwrap_or(false)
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
        // An unknown index state keeps every schema deferred, which is the
        // behavior of a session without an index.
        .unwrap_or(false)
    }

    /// `tool` as this session's host sees it.
    fn present(&self, spec: &registry::ToolSpec, tool: Tool) -> Tool {
        let tool = spec.describe(tool, self.preload());
        if self.shared.client.get() == Some(&McpClient::Omp) {
            registry::follow_shell_directory(tool)
        } else {
            tool
        }
    }

    fn listed(&self) -> impl Iterator<Item = Tool> + '_ {
        let selection = self.selection();
        self.tool_router
            .list_all()
            .into_iter()
            .filter_map(move |tool| {
                let spec = registry::spec(&tool.name)?;
                selection
                    .enables(spec.name)
                    .then(|| self.present(spec, tool))
            })
    }
}

impl ServerHandler for McpServer {
    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, ErrorData> {
        let client = McpClient::from_client_name(&request.client_info.name);
        self.select_tools(&request.client_info.name).await;
        // A second `initialize` keeps the first host, as for the selection.
        let _ = self.shared.client.set(client);
        let preload = client == McpClient::ClaudeCode && self.index_known().await;
        // A second `initialize` on one session is a host error; the first
        // decision stays, as for the selection.
        let _ = self.shared.preload.set(preload);
        context.peer.set_peer_info(request);
        let mut info = self.get_info();
        // Claude Code shows server instructions once per session. Other hosts
        // can prepend them to every tool description, so they get none, and
        // the session hook delivers the manual instead.
        if preload {
            info.instructions = steering::instructions(self.selection());
        }
        Ok(info)
    }

    async fn on_initialized(&self, context: NotificationContext<RoleServer>) {
        // Only the OMP adapter reads `notifications/semctl/sync_status`. Another
        // client gets no stream of custom notifications that it cannot use.
        let omp = context.peer.peer_info().is_some_and(|info| {
            McpClient::from_client_name(&info.client_info.name) == McpClient::Omp
        });
        if omp {
            self.shared.sync_notifications.start(context.peer).await;
        } else {
            self.shared.sync_notifications.stop();
        }
    }

    // `call_tool` gives every call its time budget and its record, refuses a
    // tool outside the session's selection, and finishes every result through
    // the one renderer.
    //
    // The budget goes to the tool through its `Extension<CallBudget>`
    // parameter, and the tool passes it on explicitly. The timeout here is the
    // backstop for work that no client request bounds, such as a wait for a
    // gate. A client request fails earlier and says why. Edit tools have an
    // unbounded budget and are never cut off.
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let spec = registry::spec(&request.name);
        if let Some(spec) = spec
            && !self.selection().enables(spec.name)
        {
            let error = ToolError::new(
                spec.name,
                FailureKind::InvalidArgument,
                self.selection().disabled_reason(spec.name),
            );
            return Ok(CallToolResult::error(error.into_contents()));
        }
        let op = spec.map_or("tool call", |spec| spec.name);
        let tool_deadline = self.shared.context.tool_deadline;
        let budget = call_budget(&request.name, Instant::now(), tool_deadline);
        context.extensions.insert(budget.clone());
        let call = self
            .tool_router
            .call(ToolCallContext::new(self, request, context));
        let result = match budget.run(call).await {
            Ok(result) => result?,
            Err(_) => deadline_result(op, tool_deadline),
        };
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
        // A result names the graph tools for its subject once per session.
        let follow_up = record
            .follow_up
            .as_ref()
            .filter(|_| result.is_error != Some(true))
            .and_then(|follow_up| {
                let line = steering::follow_up_line(follow_up, self.selection())?;
                self.shared.follow_ups.claim(follow_up).then_some(line)
            });
        Ok(envelope::finish(
            result,
            &record,
            &partial,
            follow_up.as_deref(),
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
        let spec = registry::spec(name)?;
        if !self.selection().enables(spec.name) {
            return None;
        }
        self.tool_router
            .get(name)
            .cloned()
            .map(|tool| self.present(spec, tool))
    }

    fn get_info(&self) -> ServerInfo {
        // ServerInfo is #[non_exhaustive] — start from default, then set
        // the fields we care about.
        let mut info = ServerInfo::default();
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        info.server_info = Implementation::new("semctx", env!("CARGO_PKG_VERSION"))
            .with_title("semctx code intelligence")
            .with_description("Search, navigate, and edit indexed code with semctl.")
            .with_website_url(env!("CARGO_PKG_REPOSITORY"));
        // Hosts can prepend server instructions to every tool description.
        // The session hook delivers server.md once per context segment instead.
        info
    }
}

#[cfg(test)]
mod tests;
