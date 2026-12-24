//! Which codebase a sync writes to, and what a sync does when the server
//! refuses that codebase.
//!
//! A checkout is bound to a codebase by the local cache, by a source-id match
//! on the server, or by an explicit `--codebase`. The binding can go stale: the
//! server deletes the codebase, or another account signs in and cannot use the
//! codebase that the previous account cached. The server then answers
//! `404 CodebaseNotFound` or `403 CodebaseAccessDenied`.
//!
//! A sync looks a stale binding up again at most once. The lookup registers a
//! codebase only for an explicit request to index the checkout. A sync that
//! cannot complete until a person acts ends with a [`SyncRefusal`], which says
//! what to do next. The coordinator does not retry it automatically.

use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::walker::IGNORE_FILE;
use crate::client::{ApiFailure, Client, api};
use crate::codebase;

/// The codebase that a sync writes to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SyncTarget {
    /// Find the codebase of the checkout, or register one. Only an explicit
    /// request to index the checkout uses this target.
    Register,
    /// The codebase that the caller named with `--codebase` or
    /// `SEMCTX_CODEBASE`. A refusal is final: another codebase is not what the
    /// caller asked for.
    Pinned(String),
    /// The codebase that the checkout is bound to. A refusal looks the
    /// checkout up again once. The lookup never registers a codebase.
    Bound(String),
    /// The codebase that the checkout was bound to under an earlier login. The
    /// new login can belong to another account, so the sync resolves the
    /// checkout again first. The resolution never registers a codebase.
    Rebind(String),
}

/// A sync that another attempt cannot complete until a person acts: signs in,
/// gets access, indexes the checkout, or renames a file. Automatic sync stops
/// on it.
///
/// `semctl daemon status` and `sync_status` report it, so it is also a wire
/// type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SyncRefusal {
    /// The codebase that the server refused, when the sync named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) codebase_id: Option<String>,
    /// The local file that blocks the sync. Automatic sync resumes when it is
    /// gone. `None` for a refusal by the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) blocked_by: Option<PathBuf>,
    /// Why the sync cannot complete, as one line for a person.
    pub(crate) reason: String,
    /// What a person can do about it.
    pub(crate) next: String,
}

/// What starts the automatic sync of a refused checkout again. The
/// coordinator watches for exactly these changes (see
/// `engine::coordinator::binding`).
pub(crate) const REFUSAL_RESUMES: &str = "Automatic sync resumes after a new `semctl auth \
     login`, a new `semctl index` of this checkout, or a call of `index_codebase`.";

impl SyncRefusal {
    /// The folder at `root` has an ignore file under its former name. Its rules
    /// have no effect, so a sync would upload the files that it excludes.
    pub(super) fn former_ignore_file(root: &Path, file: PathBuf) -> Self {
        Self {
            codebase_id: None,
            reason: format!(
                "{} has no effect any more, and a sync would upload the files that it excludes.",
                file.display()
            ),
            next: format!(
                "Rename it to `{IGNORE_FILE}`, then run `semctl index \"{}\"`.",
                root.display()
            ),
            blocked_by: Some(file),
        }
    }

    /// Whether the local file that blocked the sync is gone.
    pub(crate) fn is_unblocked(&self) -> bool {
        self.blocked_by.as_deref().is_some_and(|file| {
            std::fs::symlink_metadata(file)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        })
    }

    /// The signed-in account has no codebase for the checkout at `dir`, and
    /// this sync may not register one.
    fn unbound(dir: &Path, refused: &str) -> Self {
        let path = dir.display();
        Self {
            codebase_id: Some(refused.to_string()),
            blocked_by: None,
            reason: format!("The signed-in account has no codebase for {path}."),
            next: format!(
                "To index this checkout for the signed-in account, run `semctl index \"{path}\"`. \
                 An agent asks the user to opt in first, then calls `index_codebase`."
            ),
        }
    }

    /// The lookup found the same codebase that refused the sync.
    fn still_refused(refused: &str, failure: &ApiFailure) -> Self {
        Self {
            codebase_id: Some(refused.to_string()),
            blocked_by: None,
            reason: format!(
                "The server lists this checkout in codebase {refused}, but refused to sync it \
                 for the signed-in account: {failure}"
            ),
            next: format!(
                "Sign in with the account that indexed this checkout (`semctl auth login`), or \
                 ask the owner of codebase {refused} to give the signed-in account access."
            ),
        }
    }

    /// The server refused the sync for a reason that a lookup cannot change.
    fn refused(codebase: Option<&str>, failure: &ApiFailure) -> Self {
        Self {
            codebase_id: codebase.map(str::to_string),
            blocked_by: None,
            reason: failure.to_string(),
            next: failure.next_step().unwrap_or_else(|| {
                "Ask the owner of the codebase for access, or sign in with an account that may \
                 write to it (`semctl auth login`)."
                    .to_string()
            }),
        }
    }
}

impl fmt::Display for SyncRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}\nnext: {}", self.reason, self.next)
    }
}

impl std::error::Error for SyncRefusal {}

/// The refusal that ends `error`, when another attempt cannot succeed until a
/// person acts: a [`SyncRefusal`], or any API `403` answer, such as a refused
/// upload. `None` for a failure that a later attempt can overcome.
pub(crate) fn refusal(error: &anyhow::Error) -> Option<SyncRefusal> {
    if let Some(refusal) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<SyncRefusal>())
    {
        return Some(refusal.clone());
    }
    forbidden(error).map(|failure| SyncRefusal::refused(None, failure))
}

/// An API `403` answer in `error`. A gateway can send the same status for a
/// reason that is not about the caller, so only the API's answer counts.
fn forbidden(error: &anyhow::Error) -> Option<&ApiFailure> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<ApiFailure>())
        .filter(|failure| failure.is_api_response() && failure.status() == StatusCode::FORBIDDEN)
}

/// What a sync may do when the server refuses its codebase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recovery {
    /// Nothing: the codebase was named, or the one lookup already ran.
    None,
    /// Look the checkout up again. Never register a codebase.
    Lookup,
    /// Look the checkout up again, and register a codebase when the lookup
    /// finds none.
    Register,
}

/// The codebase of one sync, and what the sync may do when the server refuses
/// it.
#[derive(Debug)]
pub(super) struct Binding {
    codebase: String,
    recovery: Recovery,
}

impl Binding {
    /// Resolve `target` for the checkout at `dir`, a working-copy root.
    pub(super) async fn resolve(client: &Client, dir: &Path, target: SyncTarget) -> Result<Self> {
        let (codebase, recovery) = match target {
            SyncTarget::Register => (
                codebase::ensure(client, dir)
                    .await
                    .context("register codebase")?,
                Recovery::Register,
            ),
            SyncTarget::Pinned(id) => (id, Recovery::None),
            SyncTarget::Bound(id) => (id, Recovery::Lookup),
            SyncTarget::Rebind(previous) => match codebase::resolve_exact(client, dir)
                .await
                .context("resolve the codebase after a new login")?
            {
                Some(resolved) => (resolved.id, Recovery::Lookup),
                None => return Err(SyncRefusal::unbound(dir, &previous).into()),
            },
        };
        Ok(Self { codebase, recovery })
    }

    /// The codebase that the sync writes to now.
    pub(super) fn codebase(&self) -> &str {
        &self.codebase
    }

    /// Send the manifest of the checkout at `dir` and return the codebase that
    /// accepted it, with its plan.
    ///
    /// A refused codebase drops the checkout's cached mapping and looks the
    /// checkout up again, once. A different codebase then gets the manifest.
    /// The same codebase, or no codebase, ends the sync with a
    /// [`SyncRefusal`].
    pub(super) async fn plan(
        mut self,
        client: &Client,
        dir: &Path,
        request: &api::SyncManifestRequest,
    ) -> Result<(String, api::SyncPlan)> {
        loop {
            let error = match client
                .post::<_, api::SyncPlan>(&format!("/v1/codebases/{}/sync", self.codebase), request)
                .await
            {
                Ok(plan) => return Ok((self.codebase, plan)),
                Err(error) => error,
            };
            let Some(failure) = codebase::refused_codebase(&error) else {
                return Err(match forbidden(&error) {
                    Some(failure) => SyncRefusal::refused(Some(&self.codebase), failure).into(),
                    None => error.context("sync plan"),
                });
            };
            let found = match self.recovery {
                Recovery::None => {
                    return Err(SyncRefusal::refused(Some(&self.codebase), failure).into());
                }
                Recovery::Lookup => self.look_up(client, dir).await?,
                Recovery::Register => match self.look_up(client, dir).await? {
                    Some(found) => Some(found),
                    None => Some(
                        codebase::register_local(client, dir)
                            .await
                            .context("register codebase")?,
                    ),
                },
            };
            match found {
                Some(found) if found != self.codebase => {
                    info!(refused = %self.codebase, codebase = %found, "the checkout moved to another codebase");
                    if let Err(error) = crate::config::cache_codebase(dir, &found).await {
                        // The server answer is authoritative, and the next
                        // lookup finds the same codebase again.
                        warn!(%error, "could not cache the codebase of the checkout");
                    }
                    self.codebase = found;
                    self.recovery = Recovery::None;
                }
                Some(_) => return Err(SyncRefusal::still_refused(&self.codebase, failure).into()),
                None => return Err(SyncRefusal::unbound(dir, &self.codebase).into()),
            }
        }
    }

    /// Drop the cached mapping of the refused codebase, and ask the server for
    /// the codebase of the checkout. Registers nothing.
    async fn look_up(&self, client: &Client, dir: &Path) -> Result<Option<String>> {
        if let Err(error) = crate::config::uncache_checkout(dir, &self.codebase).await {
            // The refused id stays in the cache. The next lookup of the
            // checkout validates it against the server again.
            warn!(%error, "could not drop the refused codebase from the cache");
        }
        codebase::find_existing(client, dir)
            .await
            .context("look up the codebase of the checkout")
    }
}

#[cfg(test)]
mod tests;
