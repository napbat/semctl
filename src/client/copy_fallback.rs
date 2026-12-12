//! The copy headers of an answer from another copy of the codebase.
//!
//! A checkout registers its own copy of the codebase. Until that copy has
//! published a snapshot, semctx answers a read from the checkout with the
//! published copy of the project. It reports this in these headers (see
//! `CopyReadHeaders` and `SearchResponseHeaders` in the semctx server):
//!
//! - `X-Semctx-Copy`: the id of the copy that answered.
//! - `X-Semctx-Copy-Fallback`: `checkout-indexing` when the read did not
//!   answer from the copy of the checkout.
//! - `X-Semctx-Checkout-Progress`: the progress of the index job of the
//!   checkout copy, as `embedded/total files`.
//! - `X-Semctx-Result-Unindexed`: on a search, the number of codebases that
//!   the search left out because their copy has no published snapshot.
//!
//! The status stays 200, so only the headers tell the user that the answer
//! does not describe the checkout. The client puts the note in the
//! [`super::PartialAnswers`] record of the call.

use std::fmt;

use reqwest::header::HeaderMap;

use crate::sync::SyncProgress;

const COPY_HEADER: &str = "X-Semctx-Copy";
const FALLBACK_HEADER: &str = "X-Semctx-Copy-Fallback";
const PROGRESS_HEADER: &str = "X-Semctx-Checkout-Progress";
const UNINDEXED_HEADER: &str = "X-Semctx-Result-Unindexed";
const CHECKOUT_INDEXING: &str = "checkout-indexing";

/// Why the copy of the checkout did not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Fallback {
    /// The copy of the checkout has no published snapshot yet.
    CheckoutIndexing,
    /// A value that this client does not know. The client reports it as it is.
    Other(String),
}

/// An answer that does not come from the copy of the checkout, or a search
/// that left out codebases without a published snapshot. Its display text is
/// the note for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CopyFallback {
    fallback: Option<Fallback>,
    /// The copy that answered, as the server named it.
    copy: Option<String>,
    /// The server progress of the checkout copy, such as `12/40 files`.
    progress: Option<String>,
    /// The number of codebases that a search left out.
    unindexed: Option<u32>,
    /// The progress of the local sync of the checkout. Only the caller knows
    /// it, so the caller adds it with [`Self::set_local_sync`].
    local_sync: Option<String>,
}

impl CopyFallback {
    /// Read the headers of a success answer. Returns `None` when the copy of
    /// the checkout answered and the search left out no codebase.
    pub(super) fn from_headers(headers: &HeaderMap) -> Option<Self> {
        let text = |name: &str| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::trim)
                .filter(|value| !value.is_empty())
        };
        let fallback = text(FALLBACK_HEADER).map(|value| {
            if value.eq_ignore_ascii_case(CHECKOUT_INDEXING) {
                Fallback::CheckoutIndexing
            } else {
                Fallback::Other(value.to_owned())
            }
        });
        let unindexed = text(UNINDEXED_HEADER)
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|count| *count > 0);
        if fallback.is_none() && unindexed.is_none() {
            return None;
        }
        Some(Self {
            fallback,
            copy: text(COPY_HEADER).map(str::to_owned),
            progress: text(PROGRESS_HEADER).map(str::to_owned),
            unindexed,
            local_sync: None,
        })
    }

    /// Add the facts of a later answer of the same call, so that one call
    /// shows one note. A later value replaces an earlier one, except that the
    /// first named copy stays: a later request of the call can read without
    /// one copy, such as a search across codebases.
    pub(super) fn merge(&mut self, later: Self) {
        self.fallback = later.fallback.or(self.fallback.take());
        self.copy = self.copy.take().or(later.copy);
        self.progress = later.progress.or(self.progress.take());
        self.unindexed = later.unindexed.max(self.unindexed);
        self.local_sync = later.local_sync.or(self.local_sync.take());
    }

    /// Whether the copy of the checkout did not answer.
    pub(crate) fn is_fallback(&self) -> bool {
        self.fallback.is_some()
    }

    /// Add the progress of the local sync of the checkout.
    pub(crate) fn set_local_sync(&mut self, progress: &SyncProgress) {
        self.local_sync = Some(progress.to_string());
    }
}

impl fmt::Display for CopyFallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Some(fallback) = &self.fallback else {
            // Only a search across codebases sends this header alone.
            let count = self.unindexed.unwrap_or_default();
            let noun = if count == 1 {
                "codebase that has"
            } else {
                "codebases that have"
            };
            return write!(
                f,
                "the search left out {count} {noun} no published index yet"
            );
        };
        match fallback {
            Fallback::CheckoutIndexing => {
                f.write_str("the copy of this checkout is still indexing")?;
            }
            Fallback::Other(value) => {
                write!(f, "the copy of this checkout did not answer ({value})")?;
            }
        }
        let progress: Vec<String> = [
            self.progress
                .as_deref()
                .map(|progress| format!("{progress} indexed on the server")),
            self.local_sync
                .as_deref()
                .map(|local| format!("local sync: {local}")),
        ]
        .into_iter()
        .flatten()
        .collect();
        if !progress.is_empty() {
            write!(f, " ({})", progress.join("; "))?;
        }
        match (&self.unindexed, &self.copy) {
            (Some(_), _) => f.write_str(
                ", and no published copy can answer yet, so the search left it out; \
                 search again when the index is ready",
            ),
            (None, Some(copy)) => write!(f, ", so the answer comes from the published copy {copy}"),
            (None, None) => f.write_str(", so the answer comes from the published copy"),
        }
    }
}

#[cfg(test)]
mod tests;
