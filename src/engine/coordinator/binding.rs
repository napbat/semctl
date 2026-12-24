//! When a checkout's codebase binding needs a new lookup, and when a refused
//! sync may run again.
//!
//! A refused sync cannot succeed until a person acts: the server does not know
//! the codebase for the signed-in account, it refuses the account, or a local
//! file blocks the sync. Retrying on a timer only repeats the refusal. A
//! refused checkout therefore runs again only for a new first index, after the
//! blocking file is gone, or after the local facts its binding depends on
//! change: the stored login, or the codebase that the local cache records for
//! the checkout. Reading those facts sends no request.

use std::fmt;
use std::path::Path;

use super::Trigger;
use crate::config::StateStore;
use crate::sync::{self, SyncRefusal, SyncTarget};

/// Why a reconcile failed, and whether an automatic retry can succeed.
#[derive(Debug)]
pub(crate) enum ReconcileError {
    /// A later attempt can succeed, for example after a gateway failure. The
    /// retry backoff applies.
    Transient(anyhow::Error),
    /// No attempt can succeed until a person acts. Automatic retries stop.
    Refused(SyncRefusal),
}

impl ReconcileError {
    /// Classify a failed sync.
    pub(crate) fn from_sync(error: anyhow::Error) -> Self {
        match sync::refusal(&error) {
            Some(refusal) => Self::Refused(refusal),
            None => Self::Transient(error),
        }
    }

    /// What a person reads: every cause, and for a refusal also the next
    /// step.
    pub(crate) fn report(&self) -> String {
        match self {
            Self::Transient(error) => format!("{error:#}"),
            Self::Refused(refusal) => refusal.to_string(),
        }
    }
}

/// A test fake reports a transient failure as its plain reason.
impl From<String> for ReconcileError {
    fn from(reason: String) -> Self {
        Self::Transient(anyhow::Error::msg(reason))
    }
}

impl fmt::Display for ReconcileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Transient(_) => "the sync failed, and a later attempt can succeed",
            Self::Refused(_) => "the sync is refused until a person acts",
        })
    }
}

impl std::error::Error for ReconcileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transient(error) => Some(error.as_ref()),
            Self::Refused(refusal) => Some(refusal),
        }
    }
}

/// The local facts that a codebase binding depends on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct BindingEvidence {
    /// The generation of the stored login. `None` when the checkout does not
    /// use the stored login, or when the generation cannot be read.
    pub(crate) login: Option<u64>,
    /// The codebase that the local cache records for the checkout root.
    pub(crate) cached: Option<String>,
}

impl BindingEvidence {
    /// Read the evidence for the checkout at `root` from the local state
    /// files. An unreadable file counts as unknown, which a later read can
    /// still change.
    pub(crate) fn read(root: &Path, stored_login: bool) -> Self {
        let login = if stored_login {
            StateStore::configured()
                .and_then(|state| state.generation())
                .ok()
        } else {
            None
        };
        let cached = crate::config::load()
            .ok()
            .and_then(|config| config.cached_codebase_exact(root));
        Self { login, cached }
    }
}

/// Whether one reconcile may run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Admission {
    /// The checkout is refused and nothing changed. Send no request.
    Skip,
    /// Run. `resume` is true when the run ends a refusal because the evidence
    /// changed.
    Run { resume: bool },
}

/// A refused sync, and the evidence that it was refused under.
#[derive(Debug)]
struct Refused {
    refusal: SyncRefusal,
    evidence: BindingEvidence,
}

/// What a coordinator knows about its binding, beyond the codebase id.
#[derive(Debug, Default)]
pub(super) struct BindingState {
    /// The login generation under which the binding was last confirmed.
    confirmed_login: Option<u64>,
    refused: Option<Refused>,
}

impl BindingState {
    /// Whether a reconcile for `trigger` may run now. A refused checkout runs
    /// again only for a new first index (`Startup`), or after its evidence
    /// changed or its blocking file is gone.
    pub(super) fn admit(&mut self, trigger: Trigger, evidence: &BindingEvidence) -> Admission {
        // The binding of a new coordinator was resolved under the login that
        // is current when it first runs.
        if self.confirmed_login.is_none() {
            self.confirmed_login = evidence.login;
        }
        match &self.refused {
            None => Admission::Run { resume: false },
            Some(_) if trigger == Trigger::Startup => Admission::Run { resume: false },
            Some(refused) if refused.evidence == *evidence && !refused.refusal.is_unblocked() => {
                Admission::Skip
            }
            Some(_) => Admission::Run { resume: true },
        }
    }

    /// The target of a reconcile that `admit` let run.
    ///
    /// A new login can belong to another account, and a refusal whose
    /// evidence changed may now resolve elsewhere. Either resolves the
    /// checkout again before the sync.
    pub(super) fn target(
        &self,
        codebase: Option<String>,
        evidence: &BindingEvidence,
        resume: bool,
    ) -> SyncTarget {
        let login_changed = evidence.login.is_some()
            && self.confirmed_login.is_some()
            && evidence.login != self.confirmed_login;
        match codebase {
            None => SyncTarget::Register,
            Some(id) if resume || login_changed => SyncTarget::Rebind(id),
            Some(id) => SyncTarget::Bound(id),
        }
    }

    /// A reconcile succeeded under `evidence`.
    pub(super) fn confirm(&mut self, evidence: &BindingEvidence) {
        self.confirmed_login = evidence.login;
        self.refused = None;
    }

    /// A reconcile was refused. `evidence` is read after the reconcile,
    /// because the reconcile itself drops a refused codebase from the cache.
    pub(super) fn refuse(&mut self, refusal: SyncRefusal, evidence: BindingEvidence) {
        self.refused = Some(Refused { refusal, evidence });
    }

    /// The refusal that stops automatic syncs, if any.
    pub(super) fn refusal(&self) -> Option<&SyncRefusal> {
        self.refused.as_ref().map(|refused| &refused.refusal)
    }
}

#[cfg(test)]
mod tests;
