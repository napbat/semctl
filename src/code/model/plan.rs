//! The preview of a symbolic change, as `plan.rename` and `plan.delete` of the
//! `code` REPL return it.

use serde::{Deserialize, Serialize};

use crate::client::api;
use crate::editing::{Refusal, refusals};

/// One occurrence that a plan is not certain about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PlanSite {
    /// Codebase-relative path.
    pub(crate) path: String,
    /// First 1-based line.
    pub(crate) line: usize,
    /// Last 1-based line (inclusive).
    pub(crate) end: usize,
    /// The category of the occurrence, and why it is uncertain.
    pub(crate) note: String,
}

/// The preview of one change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PlanData {
    /// Whether the plan can be applied. The apply also checks that the plan
    /// read the checkout as it is.
    pub(crate) applicable: bool,
    /// Why not, when `applicable` is false.
    pub(crate) refusals: Vec<Refusal>,
    /// The occurrences that the plan is not certain about.
    pub(crate) uncertain: Vec<PlanSite>,
    /// The files that the change edits.
    pub(crate) files: Vec<String>,
    /// The change as a unified diff.
    pub(crate) diff: String,
}

impl PlanData {
    /// A preview that `refusal` stops.
    pub(crate) fn refused(refusal: Refusal) -> Self {
        Self {
            refusals: vec![refusal],
            ..Self::default()
        }
    }
}

impl From<api::WorkspaceEditPlan> for PlanData {
    fn from(plan: api::WorkspaceEditPlan) -> Self {
        let refusals = refusals(&plan);
        let uncertain = plan
            .open_sites()
            .filter_map(|site| {
                let range = site.range?;
                Some(PlanSite {
                    path: site.path.clone(),
                    line: range.start.line as usize,
                    end: range.last_line() as usize,
                    note: format!("{}: {}", site.category, site.reason),
                })
            })
            .collect();
        Self {
            applicable: refusals.is_empty(),
            refusals,
            uncertain,
            files: plan.files.into_iter().map(|file| file.path).collect(),
            diff: plan.rendered_diff,
        }
    }
}
