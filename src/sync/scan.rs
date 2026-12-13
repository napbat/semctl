//! Complete filesystem scans and manifest preparation.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tracing::debug;

use super::blocking::Cancellation;
use super::cache::{CacheState, CachedContent, SyncCache};
use super::{blocking, source, walker};
use crate::client::api;

/// Bytes read during the manifest pass, paired with the hash of those exact
/// bytes so upload batching does not hash the file a second time.
pub(super) struct PreparedFile {
    pub(super) bytes: Vec<u8>,
    pub(super) hash: String,
}

impl PreparedFile {
    pub(super) fn new(bytes: Vec<u8>) -> Self {
        let hash = blake3::hash(&bytes).to_hex().to_string();
        Self { bytes, hash }
    }
}

/// The file content that the server takes in an upload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Uploads {
    /// Text only: a server without [`api::CAPABILITY_BINARY_CONTENT`] stores
    /// every upload as text, so a binary file stays out of the manifest.
    Text,
    /// Text and binary content.
    TextAndBinary,
}

pub(super) struct ScanResult {
    pub(super) manifest: Vec<api::ManifestEntry>,
    pub(super) changed: HashMap<String, PreparedFile>,
    pub(super) cached_files: usize,
    pub(super) policy: super::policy::SourcePolicy,
}

// Retain a bounded amount of content to avoid a second read for small syncs.
// Larger syncs reread requested files and verify their manifest hashes.
const RETAINED_CONTENT_BYTES: usize = 4 * 1024 * 1024;

pub(super) async fn run(
    dir: PathBuf,
    source_id: String,
    cache: &SyncCache,
    uploads: Uploads,
) -> Result<ScanResult> {
    let mut state = cache.state.clone().lock_owned().await;
    blocking::run(move |cancellation| {
        state.load_persistent(&source_id);
        scan_directory(&dir, &mut state, uploads, &cancellation)
    })
    .await
    .context("scan checkout")
}

/// Build the desired-state manifest and retain new or changed content for
/// upload. A file is unchanged only when the hash of its current bytes equals
/// the cached hash, so preserved timestamps cannot hide an edit.
fn scan_directory(
    dir: &Path,
    cache: &mut CacheState,
    uploads: Uploads,
    cancellation: &Cancellation,
) -> Result<ScanResult> {
    let root = std::fs::canonicalize(dir).context("resolve scan root")?;
    let walk = walker::walk(&root, walker::WalkOptions::default(), cancellation)?;
    scan_candidates(
        &root,
        cache,
        uploads,
        cancellation,
        walk.candidates,
        walk.policy,
    )
}

fn scan_candidates(
    dir: &Path,
    cache: &mut CacheState,
    uploads: Uploads,
    cancellation: &Cancellation,
    candidates: Vec<walker::Candidate>,
    policy: super::policy::SourcePolicy,
) -> Result<ScanResult> {
    let mut manifest = Vec::with_capacity(candidates.len());
    let mut changed: HashMap<String, PreparedFile> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::with_capacity(candidates.len());
    let mut cached_files = 0usize;
    let mut cache_dirty = false;
    let mut retained_bytes = 0;

    for c in candidates {
        cancellation.check()?;
        seen.insert(c.rel.clone());
        let prepared = PreparedFile::new(source::read_bytes(dir, &c.rel, cancellation)?);
        if uploads == Uploads::Text && !source::is_text(&prepared.bytes) {
            debug!(rel = %c.rel, "skip — the server takes no binary content");
            continue;
        }
        manifest.push(api::ManifestEntry {
            path: c.rel.clone(),
            hash: prepared.hash.clone(),
            size: i64::try_from(prepared.bytes.len())
                .context("source file size exceeds manifest limit")?,
        });
        if cache
            .files
            .get(&c.rel)
            .is_some_and(|stamp| stamp.hash == prepared.hash)
        {
            cached_files += 1;
            continue;
        }
        cache.files.insert(
            c.rel.clone(),
            CachedContent {
                hash: prepared.hash.clone(),
            },
        );
        cache_dirty = true;
        if retained_bytes + prepared.bytes.len() <= RETAINED_CONTENT_BYTES {
            retained_bytes += prepared.bytes.len();
            changed.insert(c.rel, prepared);
        }
    }
    // Drop hashes of files that vanished so the cache can't grow unbounded.
    cancellation.check()?;
    policy.verify(cancellation)?;
    persist_scan_cache(cache, &seen, cache_dirty);
    debug!(files = manifest.len(), changed = changed.len(), "scanned");
    Ok(ScanResult {
        manifest,
        changed,
        cached_files,
        policy,
    })
}

fn persist_scan_cache(cache: &mut CacheState, seen: &HashSet<String>, mut dirty: bool) {
    let cached_before_retain = cache.files.len();
    cache.files.retain(|path, _| seen.contains(path));
    dirty |= cache.files.len() != cached_before_retain;
    if dirty {
        cache.save_persistent();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// Content never decides membership: a blank, a generated, and a binary
    /// file are in the manifest, as they are in a pulled copy of a commit.
    #[test]
    fn a_scan_lists_every_candidate_and_reuses_unchanged_hashes() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("main.rs"), "fn main() {}\n").unwrap();
        fs::write(temp.path().join("blank.txt"), " \n\t").unwrap();
        fs::write(temp.path().join("empty.txt"), "").unwrap();
        fs::write(
            temp.path().join("generated.rs"),
            "// @generated by a test\nstruct Generated;\n",
        )
        .unwrap();
        fs::write(temp.path().join("image.png"), b"\x89PNG\r\n\x1a\n\0").unwrap();
        let mut cache = CacheState::default();
        let cancellation = Cancellation::default();

        let first = scan_directory(
            temp.path(),
            &mut cache,
            Uploads::TextAndBinary,
            &cancellation,
        )
        .unwrap();
        let paths: Vec<_> = first
            .manifest
            .iter()
            .map(|entry| entry.path.as_str())
            .collect();
        assert_eq!(
            paths,
            [
                "blank.txt",
                "empty.txt",
                "generated.rs",
                "image.png",
                "main.rs"
            ]
        );
        assert_eq!(first.changed.len(), 5);
        assert_eq!(first.cached_files, 0);

        let second = scan_directory(
            temp.path(),
            &mut cache,
            Uploads::TextAndBinary,
            &cancellation,
        )
        .unwrap();
        assert_eq!(second.manifest.len(), 5);
        assert!(second.changed.is_empty());
        assert_eq!(second.cached_files, 5);

        let text = scan_directory(temp.path(), &mut cache, Uploads::Text, &cancellation).unwrap();
        assert!(
            text.manifest.iter().all(|entry| entry.path != "image.png"),
            "a server without binary content must not be offered a binary file"
        );
    }

    #[test]
    fn a_file_read_failure_aborts_the_complete_manifest() {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        fs::write(root.join("main.rs"), "fn main() {}\n").unwrap();
        let cancellation = Cancellation::default();
        let walk = walker::walk(&root, walker::WalkOptions::default(), &cancellation).unwrap();
        fs::remove_file(root.join("main.rs")).unwrap();
        let result = scan_candidates(
            &root,
            &mut CacheState::default(),
            Uploads::TextAndBinary,
            &cancellation,
            walk.candidates,
            walk.policy,
        );
        assert!(result.is_err());
    }

    #[test]
    fn retained_scan_content_has_a_fixed_memory_limit() {
        let temp = tempfile::tempdir().unwrap();
        let content = "x\n".repeat(RETAINED_CONTENT_BYTES / 2 + 1);
        fs::write(temp.path().join("large.txt"), content).unwrap();
        let scan = scan_directory(
            temp.path(),
            &mut CacheState::default(),
            Uploads::TextAndBinary,
            &Cancellation::default(),
        )
        .unwrap();
        assert_eq!(scan.manifest.len(), 1);
        assert!(scan.changed.is_empty());
    }
}
