//! Why a plan cannot be applied. The preview and the apply use this one rule.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::{MAX_EDITS, MAX_FILES};
use crate::client::api;

/// One reason why a plan cannot be applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Refusal {
    /// Stable cause, such as `uncertain_references`.
    pub(crate) code: String,
    /// The cause as a person reads it.
    pub(crate) reason: String,
}

impl Refusal {
    pub(crate) fn new(code: &str, reason: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            reason: reason.into(),
        }
    }

    /// The server writes a refusal as `code: reason`.
    fn from_server(text: &str) -> Self {
        match text.split_once(": ") {
            Some((code, reason)) if !code.contains(char::is_whitespace) => Self::new(code, reason),
            _ => Self::new("refused", text),
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.reason)
    }
}

/// Every reason why `plan` cannot be applied. Empty for an applicable plan.
pub(crate) fn refusals(plan: &api::WorkspaceEditPlan) -> Vec<Refusal> {
    if !plan.applicable {
        if plan.refusal_reasons.is_empty() {
            return vec![Refusal::new("refused", "the server gave no reason")];
        }
        return plan
            .refusal_reasons
            .iter()
            .map(|text| Refusal::from_server(text))
            .collect();
    }
    let edits: usize = plan.files.iter().map(|file| file.edits.len()).sum();
    [
        (
            !plan.graph_complete,
            "partial_graph",
            "the plan graph is partial".to_owned(),
        ),
        (
            !plan.provider_generations_current,
            "stale_providers",
            "the graph of a dependency, or of this checkout, is not current".to_owned(),
        ),
        (
            plan.files.is_empty(),
            "no_edits",
            "the plan contains no file edits".to_owned(),
        ),
        (
            plan.files.len() > MAX_FILES,
            "plan_limit",
            format!("the plan exceeds {MAX_FILES} files"),
        ),
        (
            edits > MAX_EDITS,
            "plan_limit",
            format!("the plan exceeds {MAX_EDITS} edits"),
        ),
    ]
    .into_iter()
    .filter(|(refused, ..)| *refused)
    .map(|(_, code, reason)| Refusal::new(code, reason))
    .collect()
}
