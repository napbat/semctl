//! Private scratch files of a sync and of a Git probe, in the temporary
//! directory.

use std::fs::File;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::Result;

/// A new owner-only file that the drop removes. Its name is a private path
/// (`policy::is_private_path`), so no manifest and no watcher takes it.
#[derive(Debug)]
pub(crate) struct Scratch {
    pub(crate) path: PathBuf,
    pub(crate) file: File,
}

impl Scratch {
    pub(crate) fn new() -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                ".semctl-{:012x}-{}.tmp",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match crate::config::create_private_new(&path) {
                Ok(file) => return Ok(Self { path, file }),
                // A killed process with the same id left this file.
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|cause| cause.kind() == ErrorKind::AlreadyExists) => {}
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // This private scratch file contains no live state. A failed cleanup
        // only leaves an owner-readable temporary file.
        let _ = std::fs::remove_file(&self.path);
    }
}
