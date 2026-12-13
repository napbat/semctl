//! The codebase selector of a command or a tool: a codebase id, or a local
//! directory path.
//!
//! The command line (`--codebase`, `SEMCTX_CODEBASE`) and the `codebase`
//! argument of the MCP tools read a selector with the same rules. Each surface
//! only writes the next step of a failure in its own terms.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::client::Client;

/// What a selector names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Selector {
    /// A codebase id. The server decides if the id exists.
    Id(String),
    /// A local directory, canonical.
    Directory(PathBuf),
}

/// A directory selector that resolved to an indexed codebase.
#[derive(Debug, Clone)]
pub(crate) struct Selected {
    /// The codebase that holds the directory.
    pub(crate) id: String,
    /// The local checkout of that codebase that holds the directory. It is the
    /// recorded root when one contains the directory, else the directory.
    pub(crate) root: PathBuf,
}

/// Why a selector does not name a usable codebase.
#[derive(Debug)]
pub(crate) enum SelectorError {
    /// The selector looks like a path, but the path does not resolve.
    Unreadable {
        /// The path as the caller gave it.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// The path resolves, but not to a directory.
    NotDirectory(PathBuf),
    /// The selector is not a path, and it cannot be a codebase id: an id is
    /// one segment of a request path.
    InvalidId(String),
    /// The directory has no indexed codebase.
    NotIndexed(PathBuf),
    /// The lookup of the codebase of the directory failed.
    Lookup {
        /// The directory.
        dir: PathBuf,
        /// The cause.
        source: anyhow::Error,
    },
}

impl fmt::Display for SelectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable { path, source } => {
                write!(f, "can't resolve directory {}: {source}", path.display())
            }
            Self::NotDirectory(dir) => write!(f, "{} is not a directory", dir.display()),
            Self::InvalidId(raw) => write!(
                f,
                "codebase `{raw}` is not a codebase id or a local directory path"
            ),
            Self::NotIndexed(dir) => write!(f, "{} isn't indexed", dir.display()),
            Self::Lookup { dir, .. } => {
                write!(f, "can't resolve codebase for {}", dir.display())
            }
        }
    }
}

impl std::error::Error for SelectorError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Unreadable { source, .. } => Some(source),
            Self::Lookup { source, .. } => Some(source.as_ref()),
            Self::NotDirectory(_) | Self::InvalidId(_) | Self::NotIndexed(_) => None,
        }
    }
}

impl Selector {
    /// Read `raw`, which is not blank. A relative path resolves against `cwd`,
    /// the working directory of the session, not of the process: one process
    /// can serve sessions of several directories.
    pub(crate) fn parse(cwd: &Path, raw: &str) -> Result<Self, SelectorError> {
        let raw = raw.trim();
        if is_path_like(cwd, raw) {
            return canonical_directory(cwd, Path::new(raw)).map(Self::Directory);
        }
        if crate::client::header::is_header_token(raw) {
            Ok(Self::Id(raw.to_string()))
        } else {
            Err(SelectorError::InvalidId(raw.to_string()))
        }
    }
}

/// Whether `raw` names a directory rather than a codebase id. A bare name
/// counts as a path when it names a directory in `cwd`.
pub(crate) fn is_path_like(cwd: &Path, raw: &str) -> bool {
    let candidate = Path::new(raw);
    candidate.is_absolute()
        || raw == "."
        || raw == ".."
        || raw.contains('/')
        || raw.contains('\\')
        || cwd.join(candidate).is_dir()
}

/// Resolve `path` against `cwd` to a canonical directory.
pub(crate) fn canonical_directory(cwd: &Path, path: &Path) -> Result<PathBuf, SelectorError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let dir = std::fs::canonicalize(&absolute).map_err(|source| SelectorError::Unreadable {
        path: path.to_path_buf(),
        source,
    })?;
    if !dir.is_dir() {
        return Err(SelectorError::NotDirectory(dir));
    }
    Ok(dir)
}

/// The indexed codebase that holds `dir`, a canonical directory, and the local
/// checkout of that codebase that holds it. This never registers a codebase.
pub(crate) async fn resolve_directory(
    client: &Client,
    dir: &Path,
) -> Result<Selected, SelectorError> {
    let resolved = super::resolve(client, dir)
        .await
        .map_err(|source| SelectorError::Lookup {
            dir: dir.to_path_buf(),
            source,
        })?
        .ok_or_else(|| SelectorError::NotIndexed(dir.to_path_buf()))?;
    // Prefer the recorded root that contains `dir`. An umbrella index or an id
    // with several local checkouts can otherwise bind another checkout.
    let root = crate::config::load()
        .ok()
        .and_then(|config| config.codebase_root(&resolved.id, Some(dir)))
        .unwrap_or_else(|| dir.to_path_buf());
    Ok(Selected {
        id: resolved.id,
        root,
    })
}

#[cfg(test)]
mod tests {
    use super::{Selector, SelectorError};

    #[test]
    fn a_selector_reads_as_a_directory_or_an_id() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = std::fs::canonicalize(temp.path()).unwrap();
        std::fs::create_dir(cwd.join("sub")).unwrap();
        let id = "019ff540-4ff6-77c2-8171-9c0d1d078bcd";
        for (name, raw, expected) in [
            ("dot", ".", Selector::Directory(cwd.clone())),
            (
                "bare subdirectory",
                "sub",
                Selector::Directory(cwd.join("sub")),
            ),
            (
                "absolute",
                cwd.join("sub").to_str().unwrap(),
                Selector::Directory(cwd.join("sub")),
            ),
            ("id", id, Selector::Id(id.to_string())),
        ] {
            assert_eq!(Selector::parse(&cwd, raw).unwrap(), expected, "{name}");
        }
        assert!(matches!(
            Selector::parse(&cwd, "./missing"),
            Err(SelectorError::Unreadable { .. })
        ));
        assert!(matches!(
            Selector::parse(&cwd, "an id"),
            Err(SelectorError::InvalidId(_))
        ));
    }
}
