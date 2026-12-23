//! Complete filesystem scans and manifest preparation.
//!
//! A scan lists every directory of the file set and reads only the files that
//! are not proven unchanged. The [`stamp`](super::stamp) module states what
//! proves it and which changes it cannot see.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result};
use tracing::debug;

use super::blocking::Cancellation;
use super::cache::{CacheState, CachedContent, SyncCache};
use super::{blocking, parallel, source, stamp, walker};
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

/// A scanned file against the cached content of its path.
enum Content {
    /// The stamp is the cached one, so the file was not read.
    Unread,
    /// The bytes have the cached hash.
    Cached(CachedContent),
    /// The bytes are new. They stay in memory for the upload while they fit
    /// [`RETAINED_CONTENT_BYTES`].
    Changed(CachedContent, Option<PreparedFile>),
}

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
/// upload. A file is unchanged when its stamp or the hash of its current
/// bytes equals the cached one, so preserved timestamps cannot hide an edit.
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
        stamp::clock,
    )
}

fn scan_candidates(
    dir: &Path,
    cache: &mut CacheState,
    uploads: Uploads,
    cancellation: &Cancellation,
    candidates: Vec<walker::Candidate>,
    policy: super::policy::SourcePolicy,
    clock: impl FnOnce() -> Option<i64>,
) -> Result<ScanResult> {
    let known = &cache.files;
    let unchanged = |candidate: &walker::Candidate| {
        known
            .get(&candidate.rel)
            .filter(|content| content.stamp.is_some() && content.stamp == candidate.stamp)
    };
    // Take the clock before the first read: a write that a read cannot see is
    // then newer than the clock. A scan without a read needs no clock.
    let clock = if candidates.iter().all(|c| unchanged(c).is_some()) {
        None
    } else {
        clock()
    };
    let retained_bytes = AtomicUsize::new(0);
    let seen: HashSet<String> = candidates.iter().map(|c| c.rel.clone()).collect();
    let scanned = parallel::map(candidates, |candidate| {
        if let (Some(content), Some(stamp)) = (unchanged(&candidate), candidate.stamp) {
            cancellation.check()?;
            if uploads == Uploads::Text && !content.text {
                return Ok(None);
            }
            let entry = manifest_entry(candidate.rel, &content.hash, stamp.size)?;
            return Ok(Some((entry, Content::Unread)));
        }
        let rel = candidate.rel;
        let read = source::read(dir, &rel, cancellation)?;
        let text = source::is_text(&read.bytes);
        if uploads == Uploads::Text && !text {
            debug!(%rel, "skip — the server takes no binary content");
            return Ok(None);
        }
        let prepared = PreparedFile::new(read.bytes);
        let current = CachedContent {
            hash: prepared.hash.clone(),
            text,
            stamp: stamp::settled(candidate.stamp, read.stamp, clock),
        };
        let entry = manifest_entry(rel, &prepared.hash, prepared.bytes.len() as u64)?;
        if known
            .get(&entry.path)
            .is_some_and(|content| content.hash == prepared.hash)
        {
            return Ok(Some((entry, Content::Cached(current))));
        }
        let fits = retained_bytes
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |held| {
                held.checked_add(prepared.bytes.len())
                    .filter(|held| *held <= RETAINED_CONTENT_BYTES)
            })
            .is_ok();
        Ok(Some((
            entry,
            Content::Changed(current, fits.then_some(prepared)),
        )))
    })?;

    let mut manifest = Vec::with_capacity(scanned.len());
    let mut changed: HashMap<String, PreparedFile> = HashMap::new();
    let mut cached_files = 0usize;
    let mut cache_dirty = false;
    for (entry, content) in scanned.into_iter().flatten() {
        match content {
            Content::Unread => cached_files += 1,
            Content::Cached(current) => {
                cached_files += 1;
                // The hash is equal, but the stamp can be new.
                if cache.files.get(&entry.path) != Some(&current) {
                    cache.files.insert(entry.path.clone(), current);
                    cache_dirty = true;
                }
            }
            Content::Changed(current, retained) => {
                cache.files.insert(entry.path.clone(), current);
                cache_dirty = true;
                if let Some(prepared) = retained {
                    changed.insert(entry.path.clone(), prepared);
                }
            }
        }
        manifest.push(entry);
    }
    // Drop hashes of files that vanished so the cache can't grow unbounded.
    cancellation.check()?;
    persist_scan_cache(cache, &seen, cache_dirty);
    debug!(files = manifest.len(), changed = changed.len(), "scanned");
    Ok(ScanResult {
        manifest,
        changed,
        cached_files,
        policy,
    })
}

fn manifest_entry(path: String, hash: &str, size: u64) -> Result<api::ManifestEntry> {
    Ok(api::ManifestEntry {
        path,
        hash: hash.to_string(),
        size: i64::try_from(size).context("source file size exceeds manifest limit")?,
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
            stamp::clock,
        );
        assert!(result.is_err());
    }

    /// A clock at which every file that exists is settled.
    const LATER: Option<i64> = Some(i64::MAX);

    fn scan_at(
        root: &Path,
        cache: &mut CacheState,
        uploads: Uploads,
        clock: Option<i64>,
    ) -> ScanResult {
        let cancellation = Cancellation::default();
        let root = fs::canonicalize(root).unwrap();
        let walk = walker::walk(&root, walker::WalkOptions::default(), &cancellation).unwrap();
        scan_candidates(
            &root,
            cache,
            uploads,
            &cancellation,
            walk.candidates,
            walk.policy,
            || clock,
        )
        .unwrap()
    }

    /// Replace each cached hash. A later scan shows the marker for a file that
    /// it did not read, and the true hash for a file that it read.
    fn mark(cache: &mut CacheState) {
        for content in cache.files.values_mut() {
            content.hash = "not read".to_string();
        }
    }

    fn read_paths(scan: &ScanResult) -> Vec<&str> {
        scan.manifest
            .iter()
            .filter(|entry| entry.hash != "not read")
            .map(|entry| entry.path.as_str())
            .collect()
    }

    fn restore_mtime(path: &Path, modified: std::time::SystemTime) {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
    }

    /// Every edit keeps the size and restores the modification time.
    #[test]
    fn a_scan_reads_only_the_file_that_changed() {
        type Edit = fn(&Path, &Path);
        let edits: [(&str, Edit); 4] = [
            ("nothing", |_, _| {}),
            ("write in place", |file, _| {
                fs::write(file, "fn b() {}\n").unwrap();
            }),
            ("replace by rename", |file, other| {
                fs::write(other, "fn b() {}\n").unwrap();
                fs::rename(other, file).unwrap();
            }),
            ("remove and create", |file, _| {
                fs::remove_file(file).unwrap();
                fs::write(file, "fn b() {}\n").unwrap();
            }),
        ];
        for (name, edit) in edits {
            let temp = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            let edited = temp.path().join("src/edited.rs");
            fs::create_dir(temp.path().join("src")).unwrap();
            fs::write(&edited, "fn a() {}\n").unwrap();
            fs::write(temp.path().join("src/other.rs"), "fn other() {}\n").unwrap();
            let mut cache = CacheState::default();
            let first = scan_at(temp.path(), &mut cache, Uploads::TextAndBinary, LATER);
            mark(&mut cache);

            let modified = fs::metadata(&edited).unwrap().modified().unwrap();
            edit(&edited, &outside.path().join("replacement"));
            if name != "nothing" {
                restore_mtime(&edited, modified);
            }
            let second = scan_at(temp.path(), &mut cache, Uploads::TextAndBinary, LATER);

            if name == "nothing" {
                assert_eq!(read_paths(&second), Vec::<&str>::new(), "{name}");
                assert!(second.changed.is_empty(), "{name}");
                assert_eq!(second.cached_files, 2, "{name}");
                assert_eq!(second.manifest[0].size, first.manifest[0].size, "{name}");
            } else {
                assert_eq!(read_paths(&second), ["src/edited.rs"], "{name}");
                assert_eq!(second.changed["src/edited.rs"].bytes, b"fn b() {}\n");
            }
        }
    }

    /// A file as young as the scan can change again with the same change time.
    /// The scan keeps its hash and no stamp, so the next scan reads it.
    #[test]
    fn a_file_that_changed_just_before_a_scan_is_read_again() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("main.rs"), "fn main() {}\n").unwrap();
        let mut cache = CacheState::default();
        scan_at(
            temp.path(),
            &mut cache,
            Uploads::TextAndBinary,
            stamp::clock(),
        );
        mark(&mut cache);

        let second = scan_at(temp.path(), &mut cache, Uploads::TextAndBinary, LATER);
        assert_eq!(read_paths(&second), ["main.rs"]);
        mark(&mut cache);

        let third = scan_at(temp.path(), &mut cache, Uploads::TextAndBinary, LATER);
        assert_eq!(read_paths(&third), Vec::<&str>::new());
    }

    /// A Windows directory does not learn of a write through another name.
    #[test]
    fn a_write_through_another_name_of_a_file_is_seen() {
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let file = temp.path().join("main.rs");
        let alias = outside.path().join("alias.rs");
        fs::write(&file, "fn a() {}\n").unwrap();
        let mut cache = CacheState::default();
        scan_at(temp.path(), &mut cache, Uploads::TextAndBinary, LATER);
        fs::hard_link(&file, &alias).unwrap();
        for content in ["fn b() {}\n", "fn c() {}\n"] {
            let mut writer = fs::File::options().write(true).open(&alias).unwrap();
            std::io::Write::write_all(&mut writer, content.as_bytes()).unwrap();
            drop(writer);

            let scan = scan_at(temp.path(), &mut cache, Uploads::TextAndBinary, LATER);

            assert_eq!(
                scan.manifest[0].hash,
                blake3::hash(content.as_bytes()).to_hex().as_str()
            );
        }
    }

    /// A checkout can move from a server with binary content to one without.
    #[test]
    fn an_unread_binary_file_stays_out_of_a_text_manifest() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("image.png"), b"\x89PNG\r\n\x1a\n\0").unwrap();
        fs::write(temp.path().join("main.rs"), "fn main() {}\n").unwrap();
        let mut cache = CacheState::default();
        scan_at(temp.path(), &mut cache, Uploads::TextAndBinary, LATER);
        mark(&mut cache);

        let text = scan_at(temp.path(), &mut cache, Uploads::Text, LATER);

        assert_eq!(read_paths(&text), Vec::<&str>::new());
        assert_eq!(text.manifest.len(), 1);
        assert_eq!(text.manifest[0].path, "main.rs");
    }

    /// The read of an upload can find content that no stamp showed.
    #[test]
    fn a_distrusted_file_is_read_again() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("a.rs"), "fn a() {}\n").unwrap();
        fs::write(temp.path().join("b.rs"), "fn b() {}\n").unwrap();
        let mut cache = CacheState::default();
        scan_at(temp.path(), &mut cache, Uploads::TextAndBinary, LATER);
        mark(&mut cache);

        cache.distrust(&["b.rs".to_string()]);

        let scan = scan_at(temp.path(), &mut cache, Uploads::TextAndBinary, LATER);
        assert_eq!(read_paths(&scan), ["b.rs"]);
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
