//! The indexed checkout of a hook's working directory, from local state only.
//!
//! The codebase cache in `config.toml` maps a checkout to its codebase. The
//! hook reads that map and never runs git or asks the server, so this lookup
//! fits the tight budget of a tool event. `SessionStart` resolves through the
//! server and fills the cache, so later events in the session find it.

use std::path::{Path, PathBuf};

/// A checkout that semctl has indexed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LocalCheckout {
    pub(super) codebase: String,
    /// The recorded root of the checkout.
    pub(super) root: PathBuf,
}

impl LocalCheckout {
    /// `path` relative to the root with `/` separators, as the server names
    /// files. A relative `path` is taken relative to `cwd`. `None` when the
    /// path is outside the checkout.
    pub(super) fn relative(&self, cwd: &Path, path: &Path) -> Option<String> {
        crate::codebase::relative_path(&self.root, &cwd.join(path))
    }
}

/// The working directory of a hook event: `cwd`, else the process directory.
pub(super) fn working_dir(cwd: &str) -> Option<PathBuf> {
    if cwd.is_empty() {
        std::env::current_dir().ok()
    } else {
        Some(PathBuf::from(cwd))
    }
}

/// The indexed checkout that holds `cwd`, from the codebase cache.
pub(super) fn local_checkout(cwd: &str) -> Option<LocalCheckout> {
    let dir = working_dir(cwd)?;
    let config = crate::config::load().ok()?;
    let (codebase, _) = config.cached_codebase_for(&dir)?;
    let root = config.codebase_root(&codebase, Some(&dir)).unwrap_or(dir);
    Some(LocalCheckout { codebase, root })
}
