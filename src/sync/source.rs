//! Checked source-file reads shared by scanning and upload preparation.
//!
//! Each file that a sync reads or sends gets every check of [`read`]. A file
//! that a scan does not read, because its stamp did not change, needs only
//! the checks of its directory: the walk resolves the directory once and
//! refuses one that leaves the checkout root. The directory itself tells that
//! the name is a regular file and not a link.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};

use super::blocking::Cancellation;
use super::stamp::{self, Stamp};
use super::walker::MAX_FILE_BYTES;

/// A manifest path resolved inside the checkout root.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Entry {
    /// A regular file, at its canonical path.
    File(PathBuf),
    /// A symbolic link, which is never followed. Its content is its target, as
    /// Git stores a link.
    Link(PathBuf),
}

/// Resolve a manifest path without allowing an absolute path, a parent
/// component, or a parent directory that leaves the original checkout root.
pub(super) fn checked_path(root: &Path, relative: &str) -> Result<Entry> {
    let path = Path::new(relative);
    ensure!(
        !relative.is_empty()
            && path
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
        "invalid checkout path: {relative}"
    );
    let name = path
        .file_name()
        .with_context(|| format!("invalid checkout path: {relative}"))?;
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => fs::canonicalize(root.join(parent))
            .with_context(|| format!("resolve checkout directory of {relative}"))?,
        _ => root.to_path_buf(),
    };
    ensure!(
        parent.starts_with(root),
        "checkout path escapes its root: {relative}"
    );
    let resolved = parent.join(name);
    let metadata = fs::symlink_metadata(&resolved)
        .with_context(|| format!("resolve checkout file {relative}"))?;
    if metadata.is_symlink() {
        return Ok(Entry::Link(resolved));
    }
    ensure!(
        metadata.is_file(),
        "checkout path is not a file: {relative}"
    );
    let canonical =
        fs::canonicalize(&resolved).with_context(|| format!("resolve checkout file {relative}"))?;
    ensure!(
        canonical.starts_with(root),
        "checkout path escapes its root: {relative}"
    );
    Ok(Entry::File(canonical))
}

/// The exact bytes of a file.
pub(super) struct Content {
    pub(super) bytes: Vec<u8>,
    /// The stamp of the open file before the read. A symbolic link has none.
    pub(super) stamp: Option<Stamp>,
}

/// Read the exact bytes of a bounded file, or the target of a symbolic link.
/// All filesystem failures abort the scan or upload preparation.
pub(super) fn read(root: &Path, relative: &str, cancellation: &Cancellation) -> Result<Content> {
    cancellation.check()?;
    let entry = checked_path(root, relative)?;
    let mut stamp = None;
    let bytes = match &entry {
        Entry::File(path) => {
            let file =
                File::open(path).with_context(|| format!("open checkout file {relative}"))?;
            stamp = stamp::of_file(&file);
            let mut bytes = Vec::new();
            file.take(MAX_FILE_BYTES + 1)
                .read_to_end(&mut bytes)
                .with_context(|| format!("read checkout file {relative}"))?;
            bytes
        }
        Entry::Link(path) => {
            link_target(path).with_context(|| format!("read checkout symbolic link {relative}"))?
        }
    };
    cancellation.check()?;
    ensure!(
        u64::try_from(bytes.len()).unwrap_or(u64::MAX) <= MAX_FILE_BYTES,
        "{relative} exceeded the file size limit during sync"
    );
    ensure!(
        checked_path(root, relative)? == entry,
        "{relative} changed its target during sync"
    );
    Ok(Content { bytes, stamp })
}

/// Text is valid UTF-8 without a NUL byte. All other bytes are binary. The
/// server pull classifies a Git blob with the same rule.
pub(super) fn is_text(bytes: &[u8]) -> bool {
    !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok()
}

/// The target of a symbolic link, in the form that Git stores as its blob.
fn link_target(path: &Path) -> Result<Vec<u8>> {
    let target = fs::read_link(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(target.as_os_str().as_bytes().to_vec())
    }
    #[cfg(not(unix))]
    {
        // Git stores a link target with forward slashes on every platform.
        Ok(target
            .to_str()
            .context("symbolic link target is not UTF-8")?
            .replace('\\', "/")
            .into_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_utf8_without_a_nul_byte() {
        for (name, bytes, text) in [
            ("source", &b"fn main() {}\n"[..], true),
            ("empty", b"", true),
            ("nul", b"a\0b", false),
            ("invalid UTF-8", b"\xff\xfe", false),
        ] {
            assert_eq!(is_text(bytes), text, "{name}");
        }
    }

    /// A link to a file outside the checkout is uploaded as its target path,
    /// as Git stores it. The file it names is never read.
    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_reads_as_its_target() {
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.txt");
        fs::write(&secret, "private\n").unwrap();
        let checkout = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(checkout.path()).unwrap();
        std::os::unix::fs::symlink(&secret, root.join("link")).unwrap();

        let content = read(&root, "link", &Cancellation::default()).unwrap();

        assert_eq!(content.bytes, secret.as_os_str().as_encoded_bytes());
        assert_eq!(content.stamp, None);
    }
}
