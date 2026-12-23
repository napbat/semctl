//! Private scratch files of a sync, in the temporary directory.

use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::Result;

/// A new owner-only file that the drop removes. Its name is a private path
/// (`policy::is_private_path`), so no manifest and no watcher takes it.
pub(super) struct Scratch {
    pub(super) path: PathBuf,
    pub(super) file: File,
}

impl Scratch {
    pub(super) fn new() -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            ".semctl-{:012x}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let file = crate::config::create_private_new(&path)?;
        Ok(Self { path, file })
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // This private scratch file contains no live state. A failed cleanup
        // only leaves an owner-readable temporary file.
        let _ = std::fs::remove_file(&self.path);
    }
}
