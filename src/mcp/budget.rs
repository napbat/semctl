//! The budget of one MCP tool call: its deadline and its record.
//!
//! `call_tool` builds one [`CallBudget`] per call and puts it in the request's
//! extensions. Each tool receives it and passes it on, explicitly, to the client
//! it builds, to the first-index waits, and to the argument layer. Nothing reads
//! a deadline or a record from ambient state, so a client that a long-lived
//! owner keeps never has a deadline or a record from an earlier call.
//!
//! The record holds what the result renderer reports with the answer: the
//! partial graph answers, the ignored arguments, the codebase the call
//! resolved, and the completeness evidence of the query.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rmcp::model::{CallToolResult, IntoContents};
use tokio::time::{Instant, error::Elapsed};

use super::registry;
use crate::client::{Client, DEADLINE_MARGIN, PartialAnswer, PartialAnswers};
use crate::query::choices::{ChoiceSet, IgnoredArgument};
use crate::query::{Evidence, FailureKind, FollowUp, QueryOutput, ToolError};

/// How long one call may run, as a moment in time, and the record of the call.
/// An unbounded budget has no moment.
///
/// A clone shares the record, so the copy that a tool receives adds to the
/// record that `call_tool` reads.
#[derive(Clone, Debug)]
pub(crate) struct CallBudget {
    deadline: Option<Instant>,
    partial_answers: PartialAnswers,
    record: Arc<Mutex<CallRecord>>,
}

/// What one call learned besides its answer.
#[derive(Default)]
pub(crate) struct CallRecord {
    /// Arguments that the call dropped because no value of theirs is valid.
    pub(crate) ignored: Vec<IgnoredArgument>,
    /// The codebase client that the call answered about, when it resolved one
    /// through the codebase selector. The index freshness describes it.
    pub(crate) subject: Option<Client>,
    /// The completeness evidence of the query.
    pub(crate) evidence: Evidence,
    /// The subject that a graph tool can take next.
    pub(crate) follow_up: Option<FollowUp>,
}

// `Client` has no `Debug`: it holds credentials. The record names only the
// codebase of its subject.
impl std::fmt::Debug for CallRecord {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CallRecord")
            .field("ignored", &self.ignored)
            .field(
                "subject",
                &self.subject.as_ref().and_then(Client::codebase_raw),
            )
            .field("evidence", &self.evidence)
            .field("follow_up", &self.follow_up)
            .finish()
    }
}

impl CallBudget {
    /// A call that must end by `deadline`.
    pub(crate) fn until(deadline: Instant) -> Self {
        Self::with_deadline(Some(deadline))
    }

    /// A call that nothing cuts off. The edit tools use it: they change files,
    /// and a call cut off after the change would report a failure for an edit
    /// that happened.
    pub(crate) fn unbounded() -> Self {
        Self::with_deadline(None)
    }

    fn with_deadline(deadline: Option<Instant>) -> Self {
        Self {
            deadline,
            partial_answers: PartialAnswers::default(),
            record: Arc::default(),
        }
    }

    /// `client` for this call: bounded by the deadline, and with its partial
    /// graph answers put in the record of this call. Never give the result to
    /// an owner that outlives the call.
    pub(crate) fn for_call(&self, client: Client) -> Client {
        client
            .with_deadline(self.deadline)
            .with_partial_answers(self.partial_answers.clone())
    }

    /// The server spelling of an enumerated argument. A value outside `set` is
    /// dropped and recorded, and the result names the valid values.
    pub(crate) fn choice(&self, set: &ChoiceSet, raw: Option<&str>) -> Option<&'static str> {
        set.tolerant(raw, &mut self.lock().ignored)
    }

    /// [`Self::choice`] for a list argument.
    pub(crate) fn choices(&self, set: &ChoiceSet, raw: Option<&[String]>) -> Vec<&'static str> {
        set.tolerant_list(raw.unwrap_or_default(), &mut self.lock().ignored)
    }

    /// Record the codebase client that this call answers about.
    pub(crate) fn observe_subject(&self, client: &Client) {
        self.lock().subject = Some(client.clone());
    }

    /// Record the completeness evidence and the follow-up subject of `output`.
    pub(crate) fn observe_output(&self, output: &QueryOutput) {
        let mut record = self.lock();
        record.evidence = output.evidence;
        record.follow_up.clone_from(&output.follow_up);
    }

    /// Take the record when the call has finished.
    pub(crate) fn take_record(&self) -> CallRecord {
        std::mem::take(&mut *self.lock())
    }

    /// Take the partial graph answers when the call has finished.
    pub(crate) fn take_partial_answers(&self) -> Vec<PartialAnswer> {
        self.partial_answers.take()
    }

    fn lock(&self) -> MutexGuard<'_, CallRecord> {
        // Each change is one assignment or one push, so a panic cannot leave
        // the record half changed. A poisoned lock still holds valid data.
        self.record.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The moment the call must end by, or `None` when it is unbounded, for
    /// tests that check which clients carry it.
    #[cfg(test)]
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// The time left before the deadline, or `None` when the call is
    /// unbounded. A deadline in the past leaves zero.
    pub(crate) fn remaining(&self) -> Option<Duration> {
        self.deadline
            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
    }

    /// The moment a wait that starts now must end by: after `limit`, or when
    /// the deadline leaves no more than [`DEADLINE_MARGIN`], whichever comes
    /// first. `None` when the call is unbounded and the wait has no end.
    ///
    /// The margin keeps the wait from ending at the same moment as the
    /// deadline, so the call reports the wait's own error and not the
    /// deadline's.
    pub(crate) fn wait_until(&self, limit: Duration) -> Option<Instant> {
        let usable = self.remaining()?.saturating_sub(DEADLINE_MARGIN);
        Some(Instant::now() + limit.min(usable))
    }

    /// Run `call`, and drop it at the deadline. This backstop ends work that no
    /// client request bounds, such as a wait for a gate.
    pub(crate) async fn run<F: Future>(&self, call: F) -> Result<F::Output, Elapsed> {
        match self.deadline {
            Some(deadline) => tokio::time::timeout_at(deadline, call).await,
            None => Ok(call.await),
        }
    }
}

/// The budget of a call to `tool` that starts at `now`.
///
/// The edit tools are unbounded (see [`registry::ToolSpec::unbounded`]). Every
/// other tool, and a name that no tool has, has `deadline`.
pub(crate) fn call_budget(tool: &str, now: Instant, deadline: Duration) -> CallBudget {
    if registry::spec(tool).is_some_and(registry::ToolSpec::unbounded) {
        CallBudget::unbounded()
    } else {
        CallBudget::until(now + deadline)
    }
}

/// The result of a call that had no answer at its deadline.
pub(crate) fn deadline_result(op: &'static str, deadline: Duration) -> CallToolResult {
    let error = ToolError::new(
        op,
        FailureKind::Unavailable,
        format!(
            "no answer within the {} s call deadline",
            deadline.as_secs()
        ),
    );
    CallToolResult::error(error.into_contents())
}

#[cfg(test)]
mod tests;
