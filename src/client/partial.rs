//! The record of the answers of one call that may lack something.
//!
//! [`super::Client::send`] reads the headers of each success answer. A partial
//! graph answer ([`GraphPartial`]) and an answer from another copy of the
//! codebase ([`CopyFallback`]) go into the [`PartialAnswers`] record of the
//! call. The caller shows each recorded answer to the user: the CLI on stderr,
//! the MCP server in the tool result. A client without a record writes the
//! answer to the log.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use reqwest::header::HeaderMap;
use tracing::warn;

use super::copy_fallback::CopyFallback;
use super::graph_state::GraphPartial;
use crate::sync::SyncProgress;

/// The most partial answers that one record keeps. The record keeps each
/// distinct answer once, and the server sends only a small set of values, so
/// a normal call stays far below this bound. The bound keeps the memory of a
/// record small when a server sends unexpected values.
const MAX_RECORDED: usize = 8;

/// One answer that may lack something. Its display text is the warning for
/// the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PartialAnswer {
    /// The server could not build the complete graph answer.
    Graph(GraphPartial),
    /// The answer comes from another copy than the copy of the checkout.
    Copy(CopyFallback),
}

impl PartialAnswer {
    /// Read the headers of a success answer: at most one answer of each kind.
    fn from_headers(headers: &HeaderMap) -> impl Iterator<Item = Self> {
        let graph = GraphPartial::from_headers(headers).map(Self::Graph);
        let copy = CopyFallback::from_headers(headers).map(Self::Copy);
        graph.into_iter().chain(copy)
    }

    /// Parse partial answers from HTTP headers in unit tests.
    #[cfg(test)]
    pub(crate) fn from_test_headers(headers: &HeaderMap) -> Vec<Self> {
        Self::from_headers(headers).collect()
    }

    /// Whether the copy of the checkout did not answer, so the progress of
    /// its local sync helps the user.
    pub(crate) fn needs_local_sync(&self) -> bool {
        matches!(self, Self::Copy(copy) if copy.is_fallback())
    }

    /// Add the progress of the local sync of the checkout to an answer from
    /// another copy. Another answer stays as it is.
    pub(crate) fn set_local_sync(&mut self, progress: &SyncProgress) {
        if let Self::Copy(copy) = self {
            copy.set_local_sync(progress);
        }
    }
}

impl fmt::Display for PartialAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Graph(graph) => fmt::Display::fmt(graph, f),
            Self::Copy(copy) => fmt::Display::fmt(copy, f),
        }
    }
}

/// The partial answers of one call.
///
/// The caller makes one record for one call and gives it to the client with
/// [`super::Client::with_partial_answers`]. Every clone of that client adds to
/// the same record. After the call, the caller reads the record and shows each
/// answer to the user. A client that a long-lived owner keeps never has a
/// record, so a later call does not show the answers of an earlier one.
#[derive(Clone, Debug, Default)]
pub(crate) struct PartialAnswers(Arc<Mutex<Vec<PartialAnswer>>>);

impl PartialAnswers {
    /// Add `answer`, unless the record has it already or is full. The record
    /// keeps one answer from another copy: a later one adds its facts to it.
    fn record(&self, answer: PartialAnswer) {
        let mut answers = self.lock();
        if let PartialAnswer::Copy(later) = answer {
            if let Some(PartialAnswer::Copy(copy)) = answers
                .iter_mut()
                .find(|recorded| matches!(recorded, PartialAnswer::Copy(_)))
            {
                copy.merge(later);
                return;
            }
            answers.push(PartialAnswer::Copy(later));
            return;
        }
        if answers.len() < MAX_RECORDED && !answers.contains(&answer) {
            answers.push(answer);
        }
    }

    /// Take the recorded answers when the call has finished.
    pub(crate) fn take(&self) -> Vec<PartialAnswer> {
        std::mem::take(&mut *self.lock())
    }

    /// The recorded answers, each distinct answer once, in the order in which
    /// they arrived.
    #[cfg(test)]
    pub(crate) fn answers(&self) -> Vec<PartialAnswer> {
        self.lock().clone()
    }

    fn lock(&self) -> MutexGuard<'_, Vec<PartialAnswer>> {
        // A panic cannot leave the list half changed, so a poisoned lock
        // still holds valid data.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Look at the headers of a success answer. Put each partial answer in
/// `record`, or write it to the log when the caller keeps no record. The
/// answer itself stays as the server sent it.
pub(super) fn observe(
    method: &str,
    url: &str,
    headers: &HeaderMap,
    record: Option<&PartialAnswers>,
) {
    for answer in PartialAnswer::from_headers(headers) {
        if let Some(record) = record {
            record.record(answer);
        } else {
            // No caller shows this answer to a user, so the log is its only
            // place.
            warn!("{method} {url}: {answer}");
        }
    }
}

#[cfg(test)]
mod tests;
