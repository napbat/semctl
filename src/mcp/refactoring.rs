//! The `refactor` tool: the one tool that writes files.
//!
//! A call names the change, never a plan, so an approval prompt shows what
//! changes. The tool makes the plan itself and gives it to [`crate::editing`],
//! which checks the local files and writes all of them or none.

use std::fmt::Write as _;
use std::time::Duration;

use super::budget::CallBudget;
use super::tool_types::{RefactorArgs, RefactorChange};
use super::{FailureKind, McpServer, ToolError};
use crate::client::{Client, api};
use crate::code::model::{CodeRequest, DEFAULT_BUDGET_TOKENS};
use crate::editing::{self, ApplyOutcome};
use crate::engine::coordinator::Trigger;
use crate::query::{SymbolChange, plan_change};

const OP: &str = "refactor";

/// The part of a call that the wait for the sync leaves for the rest: one plan
/// takes 1 to 2 s, can wait for two others on its node, and the apply then
/// scans the checkout.
const PLAN_TIME: Duration = Duration::from_secs(10);

impl McpServer {
    /// Apply or undo the change that `args` names.
    pub(super) async fn refactor_checkout(
        &self,
        args: RefactorArgs,
        budget: &CallBudget,
    ) -> Result<String, ToolError> {
        let client = self
            .client_for(OP, args.codebase.as_deref(), budget)
            .await?;
        let coordinator = self.leased_coordinator(&client).await;
        let watching = coordinator.is_some();
        if let Some(coordinator) = &coordinator
            && !matches!(args.change, RefactorChange::Undo { .. })
        {
            let limit = budget
                .remaining()
                .map_or(Duration::MAX, |left| left.saturating_sub(PLAN_TIME));
            // A wait that ends too early writes nothing wrong: the apply
            // proves that the plan read the checkout as it is.
            let _ = tokio::time::timeout(limit, coordinator.settle()).await;
        }
        let report = match args.change {
            RefactorChange::Rename(rename) => {
                apply(&client, &SymbolChange::Rename(rename), watching).await?
            }
            RefactorChange::Delete(delete) => {
                apply(&client, &SymbolChange::Delete(delete), watching).await?
            }
            RefactorChange::Undo { id } => {
                let outcome = editing::undo(&client, &id, watching)
                    .await
                    .map_err(|error| refused(&error))?;
                outcome_text(&outcome)
            }
        };
        if let Some(coordinator) = coordinator {
            // The bytes are on disk. Do not wait for the debounce of the watcher.
            coordinator.trigger(Trigger::Explicit);
        }
        Ok(report)
    }
}

async fn apply(
    client: &Client,
    change: &SymbolChange,
    watching: bool,
) -> Result<String, ToolError> {
    let plan = plan_change(client, change)
        .await
        .map_err(|error| ToolError::from_client(OP, &error.context("no plan, no file changed")))?;
    let refusals = editing::refusals(&plan);
    if !refusals.is_empty() {
        let mut text = String::from("no file changed.");
        for refusal in refusals {
            write!(text, "\n{refusal}").expect("writing to a String cannot fail");
        }
        text.push_str(&site_lines(&plan));
        return Err(ToolError::new(OP, FailureKind::Refused, text));
    }
    // The server never adds a formatter step. A plan with one is refused.
    let outcome = editing::apply(client, &plan, false, watching, None)
        .await
        .map_err(|error| refused(&error))?;
    Ok(format!(
        "{}\nundo id: {}{}\n{}",
        outcome_text(&outcome),
        outcome.plan_id,
        site_lines(&plan),
        bounded(plan.rendered_diff.trim_end(), "diff"),
    ))
}

fn refused(error: &anyhow::Error) -> ToolError {
    ToolError::new(OP, FailureKind::Refused, format!("{error:#}"))
}

fn outcome_text(outcome: &ApplyOutcome) -> String {
    let repeated = if outcome.already_applied || outcome.already_undone {
        " (already done before this call)"
    } else {
        ""
    };
    let mut text = format!(
        "{}: {} files{repeated}\n",
        outcome.operation,
        outcome.changed_files.len()
    );
    for file in &outcome.changed_files {
        writeln!(text, "  {}", file.path).expect("writing to a String cannot fail");
    }
    text.push_str("sync: ");
    text.push_str(&outcome.sync_state);
    text
}

/// The sites that `plan` is not certain about, on lines of their own.
fn site_lines(plan: &api::WorkspaceEditPlan) -> String {
    let sites: Vec<String> = plan.open_sites().map(|site| format!("  {site}")).collect();
    if sites.is_empty() {
        return String::new();
    }
    format!(
        "\nuncertain sites ({}), check each one:\n{}",
        sites.len(),
        bounded(&sites.join("\n"), "list")
    )
}

/// The first whole lines of `text` that fit the default budget of one `code`
/// answer, with a note when lines are missing.
fn bounded(text: &str, what: &str) -> String {
    let budget = CodeRequest::budget_chars(DEFAULT_BUDGET_TOKENS);
    if text.len() <= budget {
        return text.to_owned();
    }
    let head = &text[..text.floor_char_boundary(budget)];
    let head = head.rfind('\n').map_or(head, |end| &head[..end]);
    format!(
        "{head}\n[{what} cut: {} of {} lines shown]",
        head.lines().count(),
        text.lines().count()
    )
}
