//! The indexed checkout of a hook's working directory, from local state only.
//!
//! The codebase cache in `config.toml` maps a checkout to its codebase. The
//! hook reads that map and never runs git or asks the server, so this lookup
//! fits the tight budget of a tool event. `SessionStart` resolves through the
//! server and fills the cache, so later events in the session find it.

use std::path::{Component, Path, PathBuf};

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
        let absolute = normalize(&cwd.join(path));
        let root = normalize(&self.root);
        let relative = absolute.strip_prefix(&root).ok()?;
        let parts: Vec<String> = relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .collect();
        (!parts.is_empty()).then(|| parts.join("/"))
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

/// Resolve `.` and `..` without touching the filesystem: the file a failed
/// tool call names may not exist, so `canonicalize` cannot be used.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checkout(root: &str) -> LocalCheckout {
        LocalCheckout {
            codebase: "c".into(),
            root: PathBuf::from(root),
        }
    }

    #[test]
    fn a_path_inside_the_root_becomes_a_slash_separated_relative_path() {
        let root = std::env::temp_dir().join("repo");
        let checkout = checkout(&root.to_string_lossy());
        let cwd = root.join("src");

        assert_eq!(
            checkout.relative(&cwd, Path::new("lib.rs")).as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(
            checkout
                .relative(&cwd, &root.join("a").join(".").join("b.rs"))
                .as_deref(),
            Some("a/b.rs")
        );
        assert_eq!(
            checkout
                .relative(&cwd, Path::new("../tests/t.rs"))
                .as_deref(),
            Some("tests/t.rs")
        );
    }

    #[test]
    fn a_path_outside_the_root_or_the_root_itself_has_no_relative_path() {
        let root = std::env::temp_dir().join("repo");
        let checkout = checkout(&root.to_string_lossy());

        assert_eq!(checkout.relative(&root, Path::new("../other/x.rs")), None);
        assert_eq!(checkout.relative(&root, Path::new(".")), None);
    }
}
