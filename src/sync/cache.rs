//! Content hashes and stamps of the files of the last complete checkout scan.

use std::collections::HashMap;
use std::fs;
use std::io::{BufReader, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing::{debug, warn};

use super::stamp::Stamp;

/// The version of the cache file. Version 6 adds the stamp of each file. A
/// cache of another version is not used, so the next scan reads every file.
const SYNC_CACHE_FORMAT_VERSION: u32 = 6;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(super) struct CachedContent {
    /// The hash of the bytes that the last read of the file gave.
    pub(super) hash: String,
    /// Whether those bytes are text, for a server that takes only text.
    pub(super) text: bool,
    /// The stamp of the file at that read. `None` when it proves nothing
    /// (`stamp::settled`): the next scan then reads the file.
    pub(super) stamp: Option<Stamp>,
}

#[derive(Deserialize, Serialize)]
struct StoredSyncCache {
    format_version: u32,
    files: HashMap<String, CachedContent>,
}

#[derive(Serialize)]
struct StoredSyncCacheView<'a> {
    format_version: u32,
    files: &'a HashMap<String, CachedContent>,
}

/// Cache of the content hashes of the last scan. A scan calls a file unchanged
/// when its stamp is the cached one, or when the hash of its current bytes is.
/// The modification time alone proves nothing: an edit can restore it. The
/// `stamp` module states what a stamp proves. Source is never persisted.
///
/// The caller wraps it in a [`Mutex`], which doubles as the lock that serializes
/// concurrent syncs (startup vs watch vs periodic) to a single codebase.
#[derive(Default)]
pub struct SyncCache {
    // The blocking scanner owns this lock. Cancelling its async caller cannot
    // let another scan access the cache before that worker stops.
    pub(super) state: Arc<Mutex<CacheState>>,
    /// The last manifest that the server accepted from a sync with this cache.
    pub(super) accepted: Option<AcceptedManifest>,
}

/// A manifest that the server accepted, and the answer it gave.
///
/// A sync that has nothing new to say does not send the same manifest again
/// (see [`super::ManifestPost::WhenChanged`]). It reports this answer instead.
#[derive(Debug)]
pub(super) struct AcceptedManifest {
    /// The digest of the codebase and the request body of the manifest.
    pub(super) digest: blake3::Hash,
    /// The codebase that accepted the manifest.
    pub(super) codebase_id: String,
    /// The job that the manifest queued.
    pub(super) job_id: String,
    /// When the server accepted it.
    pub(super) at: tokio::time::Instant,
}

#[derive(Default)]
pub(super) struct CacheState {
    pub(super) files: HashMap<String, CachedContent>,
    persist: bool,
    persisted_source_id: Option<String>,
    persistence_path: Option<PathBuf>,
}

impl SyncCache {
    /// The files of the last scan whose file name is `file_name`, at most
    /// `limit` of them, in path order. `None` when no scan has filled the
    /// cache yet, or when a scan holds it now: the caller then cannot tell
    /// "no such file" from "not known yet".
    pub(crate) fn indexable_named(&self, file_name: &str, limit: usize) -> Option<Vec<String>> {
        let state = self.state.try_lock().ok()?;
        if state.files.is_empty() {
            return None;
        }
        let mut paths: Vec<String> = state
            .files
            .keys()
            .filter(|path| path.rsplit('/').next() == Some(file_name))
            .cloned()
            .collect();
        paths.sort_unstable();
        paths.truncate(limit);
        Some(paths)
    }

    /// Create a cache that survives separate CLI processes. Cache failures only
    /// cost performance: indexing retains the content of every file again.
    #[must_use]
    pub fn persistent() -> Self {
        Self {
            state: Arc::new(Mutex::new(CacheState {
                persist: true,
                ..CacheState::default()
            })),
            accepted: None,
        }
    }
}

impl CacheState {
    pub(super) fn load_persistent(&mut self, source_id: &str) {
        if !self.persist || self.persisted_source_id.as_deref() == Some(source_id) {
            return;
        }
        self.files.clear();
        self.persisted_source_id = Some(source_id.to_string());
        self.persistence_path = None;

        let path = match crate::config::sync_cache_dir() {
            Ok(dir) => dir.join(format!("{source_id}.json")),
            Err(error) => {
                warn!(%error, "sync cache unavailable; retaining the content of every file");
                return;
            }
        };
        self.persistence_path = Some(path.clone());
        match read_persistent_cache(&path) {
            Ok(Some(files)) => {
                debug!(path = %path.display(), files = files.len(), "loaded sync cache");
                self.files = files;
            }
            Ok(None) => {}
            Err(error) => {
                warn!(path = %path.display(), %error, "ignoring unreadable sync cache");
            }
        }
    }

    /// Make the next scan read `paths` again. A read for an upload can find
    /// content that no stamp showed (see the `stamp` module). Without this,
    /// each later sync would send the old hash and fail in the same way.
    pub(super) fn distrust(&mut self, paths: &[String]) {
        for path in paths {
            if let Some(content) = self.files.get_mut(path) {
                content.stamp = None;
            }
        }
        self.save_persistent();
    }

    pub(super) fn save_persistent(&self) {
        let Some(path) = self.persistence_path.as_deref() else {
            return;
        };
        if let Err(error) = write_persistent_cache(path, &self.files) {
            warn!(path = %path.display(), %error, "couldn't save sync cache");
        }
    }
}

fn read_persistent_cache(path: &Path) -> Result<Option<HashMap<String, CachedContent>>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let stored: StoredSyncCache = serde_json::from_reader(BufReader::new(file))
        .with_context(|| format!("parse {}", path.display()))?;
    if stored.format_version != SYNC_CACHE_FORMAT_VERSION {
        return Ok(None);
    }
    Ok(Some(stored.files))
}

/// Replace the cache file in one step. A crash during the write leaves the old
/// cache, whose stamps are still correct for the files that they describe.
fn write_persistent_cache(path: &Path, files: &HashMap<String, CachedContent>) -> Result<()> {
    let stored = serde_json::to_vec(&StoredSyncCacheView {
        format_version: SYNC_CACHE_FORMAT_VERSION,
        files,
    })
    .context("serialize sync cache")?;
    crate::config::atomic_write_private(path, &stored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::stamp;

    fn content() -> CachedContent {
        CachedContent {
            hash: "abc123".to_string(),
            text: true,
            stamp: None,
        }
    }

    #[test]
    fn persistent_cache_round_trips_content_hashes_and_stamps() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("source"), "fn main() {}\n").unwrap();
        let path = temp.path().join("sync-cache").join("cache.json");
        let files = HashMap::from([
            ("src/main.rs".to_string(), content()),
            (
                "generated.rs".to_string(),
                CachedContent {
                    hash: "def456".into(),
                    text: false,
                    stamp: stamp::of_file(&fs::File::open(temp.path().join("source")).unwrap()),
                },
            ),
        ]);

        write_persistent_cache(&path, &files).unwrap();

        assert_eq!(read_persistent_cache(&path).unwrap(), Some(files));
    }

    #[test]
    fn scanned_files_are_found_by_file_name_in_path_order() {
        let cache = SyncCache::default();
        assert_eq!(cache.indexable_named("lib.rs", 8), None, "no scan yet");
        {
            let mut state = cache.state.try_lock().expect("an idle cache");
            for path in ["z/lib.rs", "a/lib.rs", "src/mylib.rs", "lib.rs"] {
                state.files.insert(path.to_string(), content());
            }
        }

        assert_eq!(
            cache.indexable_named("lib.rs", 8),
            Some(vec!["a/lib.rs".into(), "lib.rs".into(), "z/lib.rs".into()])
        );
        assert_eq!(
            cache.indexable_named("lib.rs", 1),
            Some(vec!["a/lib.rs".into()])
        );
        assert_eq!(cache.indexable_named("main.rs", 8), Some(Vec::new()));
    }

    #[test]
    fn unknown_cache_format_is_a_clean_miss() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("cache.json");
        let stale = StoredSyncCache {
            format_version: SYNC_CACHE_FORMAT_VERSION + 1,
            files: HashMap::from([("src/main.rs".to_string(), content())]),
        };
        fs::write(&path, serde_json::to_vec(&stale).unwrap()).unwrap();

        assert_eq!(read_persistent_cache(&path).unwrap(), None);
    }

    /// The cache of semctl 0.5.0 holds a hash for each file and no stamp.
    #[test]
    fn a_cache_without_stamps_is_a_miss_that_the_next_write_replaces() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("cache.json");
        fs::write(
            &path,
            r#"{"format_version":5,"files":{"src/main.rs":{"hash":"abc123"}}}"#,
        )
        .unwrap();
        assert!(!matches!(read_persistent_cache(&path), Ok(Some(_))));

        let files = HashMap::from([("src/main.rs".to_string(), content())]);
        write_persistent_cache(&path, &files).unwrap();

        assert_eq!(read_persistent_cache(&path).unwrap(), Some(files));
    }
}
