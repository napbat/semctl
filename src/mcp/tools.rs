//! MCP tool-router definitions for the read and lifecycle tools. The edit
//! tools are in `edit_tools`; [`router`] joins both.

use anyhow::Result;
use rmcp::{
    handler::server::{common::Extension, router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, IntoContents, Meta},
    tool, tool_router,
};

use super::tool_types::{
    AnalysisPageArgs, BatchArgs, CallGraphArgs, CallPathArgs, EmptyArgs, ExpandArgs,
    FileContextArgs, FlowBetweenArgs, FlowFromArgs, FlowToArgs, GrepArgs, IndexCodebaseArgs,
    ListFilesArgs, NoArgs, OutlineArgs, ReadSourceArgs, ReferenceArgs, SearchArgs, SymbolArgs,
    SymbolAtPositionArgs, SymbolSearchArgs, TraceArgs, TypeHierarchyArgs, pattern_needs_regex,
};
use super::{CallBudget, FailureKind, McpServer, ToolError, query, ready_for_codebases};
use crate::query::choices;

/// The result of a query: its text, and its inspector projection as separate
/// metadata that never changes the model-facing content. The completeness
/// evidence of the query goes to the call record for the result renderer.
fn query_result(output: query::QueryOutput, budget: &CallBudget) -> CallToolResult {
    budget.observe_output(&output);
    let result = CallToolResult::success(output.text.into_contents());
    match output.display {
        Some(display) => {
            let mut meta = Meta::new();
            meta.insert("semctlDisplay".to_string(), display);
            result.with_meta(Some(meta))
        }
        None => result,
    }
}

// Tool descriptions come from the registry (`registry.rs`), which embeds
// `docs/tools/<name>.md`: the `#[tool]` macro's `description` is a string
// literal (darling FromMeta) that can't take `include_str!`, so the macro
// leaves it empty and the handler puts the Markdown on each listed tool.
#[tool_router]
impl McpServer {
    #[tool]
    async fn search_codebase(
        &self,
        Parameters(args): Parameters<SearchArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let opts = query::SearchOpts {
            prefer: budget.choice(&choices::PREFER, args.prefer.as_deref()),
            kinds: budget.choices(&choices::CHUNK_KIND, args.kinds.as_deref()),
            expand: args.expand.unwrap_or(false),
            scope: budget.choice(&choices::SCOPE, args.scope.as_deref()),
            codebase_ids: args.codebase_ids.unwrap_or_default(),
        };
        let independent = args
            .codebase
            .as_deref()
            .is_none_or(|selector| selector.trim().is_empty())
            && (opts.scope.is_some() || !opts.codebase_ids.is_empty());
        let client = if independent {
            // An explicit search scope does not require the launch directory to
            // be indexed. A known binding can still identify its own local hits.
            // The launch checkout's freshness does not describe a broader
            // search, so this client is not the subject of the call.
            let client = self.bound_or_base(&budget).await;
            if budget.choice(&choices::COPY, args.copy.as_deref()) == Some("canonical") {
                client.for_canonical()
            } else {
                client
            }
        } else {
            self.client_for_copy(
                "search_codebase",
                args.codebase.as_deref(),
                args.copy.as_deref(),
                &budget,
            )
            .await?
        };
        opts.check_lens()?;
        // Reserve checked registry membership only for the query. A new
        // codebase cannot appear between readiness and scope evaluation.
        let indexes = if opts.scope.is_some() || !opts.codebase_ids.is_empty() {
            Some(
                ready_for_codebases(&self.shared.leases, &opts.codebase_ids, &budget)
                    .await
                    .map_err(|not_ready| not_ready.into_tool_error("search_codebase"))?,
            )
        } else {
            None
        };
        let mut out = query::search(
            &client,
            &args.query,
            args.top_k.unwrap_or(8),
            &args.domains.unwrap_or_default(),
            &opts,
            query::QueryPresentation::Inspector,
        )
        .await?;
        drop(indexes);
        // One-shot ride-along fallback when a newer CLI is published. The
        // SessionStart hook is the primary user-facing notice; consuming this
        // note prevents repeated search results from spending tokens on it.
        if let Some(note) = self.update_note().await {
            out.text.push_str("\n\n");
            out.text.push_str(&note);
        }
        Ok(query_result(out, &budget))
    }

    #[tool]
    async fn find_definition(
        &self,
        Parameters(args): Parameters<SymbolArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for_copy(
                "find_definition",
                args.codebase.as_deref(),
                args.copy.as_deref(),
                &budget,
            )
            .await?;
        query::find_definition(&client, &args.symbol, query::QueryPresentation::Inspector)
            .await
            .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn find_references(
        &self,
        Parameters(args): Parameters<ReferenceArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let namespace = budget.choice(&choices::REFERENCE_NAMESPACE, args.namespace.as_deref());
        let client = self
            .client_for("find_references", args.codebase.as_deref(), &budget)
            .await?;
        query::find_references(
            &client,
            &args.symbol,
            namespace,
            query::QueryPresentation::Inspector,
        )
        .await
        .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn who_calls(
        &self,
        Parameters(args): Parameters<SymbolArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for_copy(
                "who_calls",
                args.codebase.as_deref(),
                args.copy.as_deref(),
                &budget,
            )
            .await?;
        query::who_calls(&client, &args.symbol, query::QueryPresentation::Inspector)
            .await
            .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn file_context(
        &self,
        Parameters(args): Parameters<FileContextArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let include = budget.choices(&choices::FILE_CONTEXT_PART, args.include.as_deref());
        let client = self
            .client_for_copy(
                "file_context",
                args.codebase.as_deref(),
                args.copy.as_deref(),
                &budget,
            )
            .await?;
        let request = query::FileContextRequest::new(&args.targets, &include);
        query::file_context(&client, &request)
            .await
            .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn implementations_of(
        &self,
        Parameters(args): Parameters<SymbolArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for_copy(
                "implementations_of",
                args.codebase.as_deref(),
                args.copy.as_deref(),
                &budget,
            )
            .await?;
        query::implementations_of(&client, &args.symbol, query::QueryPresentation::Inspector)
            .await
            .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn call_path(
        &self,
        Parameters(args): Parameters<CallPathArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for("call_path", args.codebase.as_deref(), &budget)
            .await?;
        query::call_path(
            &client,
            &args.from,
            &args.to,
            query::QueryPresentation::Inspector,
        )
        .await
        .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn reaches(
        &self,
        Parameters(args): Parameters<FlowFromArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for("reaches", args.codebase.as_deref(), &budget)
            .await?;
        query::reaches(&client, &args.from, query::QueryPresentation::Inspector)
            .await
            .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn flows_into(
        &self,
        Parameters(args): Parameters<FlowToArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for("flows_into", args.codebase.as_deref(), &budget)
            .await?;
        query::flows_into(&client, &args.to, query::QueryPresentation::Inspector)
            .await
            .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn flows_between(
        &self,
        Parameters(args): Parameters<FlowBetweenArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for("flows_between", args.codebase.as_deref(), &budget)
            .await?;
        query::flows_between(
            &client,
            &args.from,
            &args.to,
            query::QueryPresentation::Inspector,
        )
        .await
        .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn trace(
        &self,
        Parameters(args): Parameters<TraceArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for_copy(
                "trace",
                args.codebase.as_deref(),
                args.copy.as_deref(),
                &budget,
            )
            .await?;
        query::trace(
            &client,
            &args.symbol,
            args.depth.unwrap_or(1),
            query::QueryPresentation::Inspector,
        )
        .await
        .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn grep(
        &self,
        Parameters(args): Parameters<GrepArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for_copy(
                "grep",
                args.codebase.as_deref(),
                args.copy.as_deref(),
                &budget,
            )
            .await?;
        query::grep(
            &client,
            &args.pattern,
            !args.literal.unwrap_or(false) && pattern_needs_regex(&args.pattern),
            args.ignore_case.unwrap_or(false),
            args.path.as_deref(),
            args.max.unwrap_or(100),
        )
        .await
        .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn file_outline(
        &self,
        Parameters(args): Parameters<OutlineArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for_copy(
                "file_outline",
                args.codebase.as_deref(),
                args.copy.as_deref(),
                &budget,
            )
            .await?;
        query::file_outline(
            &client,
            &args.path,
            args.max_depth,
            &args.kinds.unwrap_or_default(),
            args.include_body.unwrap_or(false),
            query::QueryPresentation::Inspector,
        )
        .await
        .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn expand_chunk(
        &self,
        Parameters(args): Parameters<ExpandArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for("expand_chunk", args.codebase.as_deref(), &budget)
            .await?;
        query::expand_chunk(
            &client,
            &args.path,
            args.line_start,
            args.line_end,
            query::QueryPresentation::Inspector,
        )
        .await
        .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn symbol_at_position(
        &self,
        Parameters(args): Parameters<SymbolAtPositionArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for("symbol_at_position", args.codebase.as_deref(), &budget)
            .await?;
        query::symbol_at_position(
            &client,
            &args.path,
            args.line,
            args.column,
            query::QueryPresentation::Inspector,
        )
        .await
        .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn batch_lookup(
        &self,
        Parameters(args): Parameters<BatchArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for("batch_lookup", args.codebase.as_deref(), &budget)
            .await?;
        query::batch_lookup(
            &client,
            &args.symbols,
            args.references.unwrap_or(false),
            query::QueryPresentation::Inspector,
        )
        .await
        .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn file_tree(
        &self,
        Parameters(args): Parameters<NoArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<String, ToolError> {
        let client = self
            .client_for("file_tree", args.codebase.as_deref(), &budget)
            .await?;
        query::file_tree(&client).await
    }

    #[tool]
    async fn list_files(
        &self,
        Parameters(args): Parameters<ListFilesArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<String, ToolError> {
        let client = self
            .client_for_copy(
                "list_files",
                args.codebase.as_deref(),
                args.copy.as_deref(),
                &budget,
            )
            .await?;
        query::list_files(
            &client,
            args.path.as_deref(),
            args.after.as_deref(),
            args.page_size,
        )
        .await
    }

    #[tool]
    async fn list_projects(
        &self,
        Parameters(args): Parameters<NoArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for("list_projects", args.codebase.as_deref(), &budget)
            .await?;
        query::list_projects(&client, query::QueryPresentation::Inspector)
            .await
            .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn imports(
        &self,
        Parameters(args): Parameters<NoArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for("imports", args.codebase.as_deref(), &budget)
            .await?;
        query::imports(&client, query::QueryPresentation::Inspector)
            .await
            .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn symbol_edges(
        &self,
        Parameters(args): Parameters<NoArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for("symbol_edges", args.codebase.as_deref(), &budget)
            .await?;
        query::symbol_edges(&client, query::QueryPresentation::Inspector)
            .await
            .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn external_links(
        &self,
        Parameters(args): Parameters<NoArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for("external_links", args.codebase.as_deref(), &budget)
            .await?;
        query::external_links(&client, query::QueryPresentation::Inspector)
            .await
            .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn list_domains(
        &self,
        Parameters(_): Parameters<EmptyArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<String, ToolError> {
        // Domains aren't codebase-scoped, and listing them is the natural probe
        // when nothing else works — so always use the plain client.
        query::list_domains(&self.base_for(&budget)).await
    }

    #[tool]
    async fn list_codebases(
        &self,
        Parameters(_): Parameters<EmptyArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<String, ToolError> {
        let client = self.bound_or_base(&budget).await;
        query::list_codebases(&client).await
    }

    #[tool]
    async fn current_context(
        &self,
        Parameters(args): Parameters<NoArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<String, ToolError> {
        let client = self
            .client_for_unchecked("current_context", args.codebase.as_deref(), &budget)
            .await?;
        let status = self.checkout_status(&client).await;
        let watching = status.is_some();
        Ok(query::current_context(
            &client,
            watching,
            status
                .as_ref()
                .and_then(|status| status.last_job_id.as_deref()),
            status.as_ref().and_then(|status| status.refusal.as_ref()),
        )
        .await)
    }

    #[tool]
    async fn read_source(
        &self,
        Parameters(args): Parameters<ReadSourceArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for_copy(
                "read_source",
                args.codebase.as_deref(),
                args.copy.as_deref(),
                &budget,
            )
            .await?;
        let byte_range = match (args.byte_start, args.byte_end) {
            (Some(start), Some(end)) => Some((start, end)),
            (None, None) => None,
            _ => {
                return Err(ToolError::new(
                    "read_source",
                    FailureKind::InvalidArgument,
                    "byte_start and byte_end must be supplied together",
                ));
            }
        };
        let line_range = match (args.line_start, args.line_end) {
            (Some(start), Some(end)) => Some((start, end)),
            (None, None) => None,
            _ => {
                return Err(ToolError::new(
                    "read_source",
                    FailureKind::InvalidArgument,
                    "line_start and line_end must be supplied together",
                ));
            }
        };
        if byte_range.is_some() && line_range.is_some() {
            return Err(ToolError::new(
                "read_source",
                FailureKind::InvalidArgument,
                "request either bytes or lines, not both",
            ));
        }
        query::read_source(
            &client,
            &args.path,
            args.revision.as_deref(),
            byte_range,
            line_range,
            query::QueryPresentation::Inspector,
        )
        .await
        .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn search_symbols(
        &self,
        Parameters(args): Parameters<SymbolSearchArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let mode = budget
            .choice(&choices::SYMBOL_MODE, args.mode.as_deref())
            .unwrap_or("Substring");
        let client = self
            .client_for_copy(
                "search_symbols",
                args.codebase.as_deref(),
                args.copy.as_deref(),
                &budget,
            )
            .await?;
        query::search_symbols(
            &client,
            &query::SymbolSearchOptions {
                query: &args.query,
                mode,
                kinds: &args.kinds.unwrap_or_default(),
                path_prefix: args.path_prefix.as_deref(),
                project: args.project.as_deref(),
                language: args.language.as_deref(),
                limit: args.limit.unwrap_or(50),
            },
            query::QueryPresentation::Inspector,
        )
        .await
        .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn type_hierarchy(
        &self,
        Parameters(args): Parameters<TypeHierarchyArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let direction = budget
            .choice(&choices::HIERARCHY_DIRECTION, args.direction.as_deref())
            .unwrap_or("Both");
        let client = self
            .client_for("type_hierarchy", args.codebase.as_deref(), &budget)
            .await?;
        query::type_hierarchy(
            &client,
            &args.symbol,
            direction,
            args.depth.unwrap_or(4),
            query::QueryPresentation::Inspector,
        )
        .await
        .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn call_graph(
        &self,
        Parameters(args): Parameters<CallGraphArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let direction = budget
            .choice(&choices::CALL_DIRECTION, args.direction.as_deref())
            .unwrap_or("Both");
        let client = self
            .client_for("call_graph", args.codebase.as_deref(), &budget)
            .await?;
        query::call_graph(
            &client,
            &args.symbol,
            args.depth.unwrap_or(2),
            direction,
            query::QueryPresentation::Inspector,
        )
        .await
        .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn cycles(
        &self,
        Parameters(args): Parameters<NoArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for("cycles", args.codebase.as_deref(), &budget)
            .await?;
        query::cycles(&client, query::QueryPresentation::Inspector)
            .await
            .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn unused(
        &self,
        Parameters(args): Parameters<AnalysisPageArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for("unused", args.codebase.as_deref(), &budget)
            .await?;
        query::unused(
            &client,
            args.page.unwrap_or(0),
            args.page_size.unwrap_or(100),
            query::QueryPresentation::Inspector,
        )
        .await
        .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn duplicates(
        &self,
        Parameters(args): Parameters<NoArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for("duplicates", args.codebase.as_deref(), &budget)
            .await?;
        query::duplicates(&client, query::QueryPresentation::Inspector)
            .await
            .map(|out| query_result(out, &budget))
    }

    #[tool]
    async fn index_codebase(
        &self,
        Parameters(args): Parameters<IndexCodebaseArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<String, ToolError> {
        self.index_checkout(args, &budget).await
    }

    #[tool]
    async fn sync_status(
        &self,
        Parameters(args): Parameters<NoArgs>,
        Extension(budget): Extension<CallBudget>,
    ) -> Result<CallToolResult, ToolError> {
        let client = self
            .client_for_unchecked("sync_status", args.codebase.as_deref(), &budget)
            .await?;
        if let Err(e) = client.codebase() {
            return Err(ToolError::from_client("sync_status", &e));
        }
        // Reported from the coordinator that owns this checkout, not from
        // per-session bookkeeping: any session's sync is this index's sync.
        let status = self.checkout_status(&client).await;
        query::sync_status(
            &client,
            status.as_ref(),
            query::QueryPresentation::Inspector,
        )
        .await
        .map(|out| query_result(out, &budget))
    }
}

/// Every tool of the server: the read and lifecycle tools, and the edit tools.
pub(super) fn router() -> ToolRouter<McpServer> {
    McpServer::tool_router() + McpServer::edit_router()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspector_metadata_never_replaces_or_duplicates_plain_content() {
        let text = "original result\n```rs\nfn exact() {}\n```\n";
        let display = serde_json::json!({
            "version": 1, "kind": "source", "text": "inspector-only source"
        });
        let budget = CallBudget::unbounded();
        let result = query_result(
            query::QueryOutput::new(text.to_string(), Some(display.clone())),
            &budget,
        );
        let wire = serde_json::to_value(result).unwrap();
        let plain = serde_json::to_value(CallToolResult::success(text.to_string().into_contents()))
            .unwrap();
        assert_eq!(wire["content"], plain["content"]);
        assert_eq!(wire["isError"], plain["isError"]);
        assert_eq!(wire["_meta"]["semctlDisplay"], display);
        assert!(wire.get("structuredContent").is_none());

        let omitted = serde_json::to_value(query_result(
            query::QueryOutput::new(text.to_string(), None),
            &budget,
        ))
        .unwrap();
        assert_eq!(omitted, plain);
    }
}
