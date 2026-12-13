//! The path of a file in a local checkout, in the form that the server uses.
//!
//! The codebase cache and the engine record canonical roots. On Windows, a
//! canonical root has the verbatim prefix (`\\?\C:\repo`), while a host or a
//! model names files in the plain form (`C:\repo\src\lib.rs`). A component
//! comparison of the two forms never matches, so this module compares the
//! plain forms of both paths.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf, Prefix, PrefixComponent};

/// `path` relative to `root`, with `/` separators, as the server names files.
/// `None` when `path` is outside `root` or is `root` itself.
///
/// The comparison is lexical: the file that a caller names may not exist, so
/// `canonicalize` cannot be used.
pub(crate) fn relative_path(root: &Path, path: &Path) -> Option<String> {
    let path = normalize(path);
    let root = normalize(root);
    let relative = path.strip_prefix(&root).ok()?;
    let parts: Vec<String> = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Resolve `.` and `..` without the filesystem, and give a Windows prefix its
/// plain form, so that both forms of one path are equal.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(plain_prefix(prefix)),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The plain form of a Windows path prefix: `C:` for `\\?\C:`, and
/// `\\server\share` for `\\?\UNC\server\share`. Other prefixes keep their form.
fn plain_prefix(prefix: PrefixComponent<'_>) -> OsString {
    match prefix.kind() {
        Prefix::VerbatimDisk(drive) => OsString::from(format!("{}:", char::from(drive))),
        Prefix::VerbatimUNC(server, share) => {
            let mut plain = OsString::from(r"\\");
            plain.push(server);
            plain.push(r"\");
            plain.push(share);
            plain
        }
        _ => prefix.as_os_str().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_inside_the_root_becomes_a_slash_separated_relative_path() {
        let root = std::env::temp_dir().join("repo");

        assert_eq!(
            relative_path(&root, &root.join("src").join("lib.rs")).as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(
            relative_path(&root, &root.join("a").join(".").join("b.rs")).as_deref(),
            Some("a/b.rs")
        );
        assert_eq!(
            relative_path(&root, &root.join("src").join("../tests/t.rs")).as_deref(),
            Some("tests/t.rs")
        );
    }

    #[test]
    fn a_path_outside_the_root_or_the_root_itself_has_no_relative_path() {
        let root = std::env::temp_dir().join("repo");

        assert_eq!(relative_path(&root, &root.join("../other/x.rs")), None);
        assert_eq!(relative_path(&root, &root.join(".")), None);
    }

    #[cfg(windows)]
    #[test]
    fn a_plain_path_matches_a_verbatim_root() {
        for (root, path, expected) in [
            (
                r"\\?\C:\Users\dev\repo",
                r"C:\Users\dev\repo\src\lib.rs",
                "src/lib.rs",
            ),
            (
                r"\\?\C:\Users\dev\repo",
                "C:/Users/dev/repo/src/lib.rs",
                "src/lib.rs",
            ),
            (
                r"C:\Users\dev\repo",
                r"\\?\C:\Users\dev\repo\src\lib.rs",
                "src/lib.rs",
            ),
            (
                r"\\?\UNC\server\share\repo",
                r"\\server\share\repo\a.rs",
                "a.rs",
            ),
        ] {
            assert_eq!(
                relative_path(Path::new(root), Path::new(path)).as_deref(),
                Some(expected),
                "{path} under {root}"
            );
        }
    }
}
