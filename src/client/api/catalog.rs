//! The stats answer of a catalog.

use serde::Deserialize;

/// The persisted files of a catalog by index state, and their bytes, from
/// `GET /v1/codebases/{id}/stats`. A skipped file is complete: it counts
/// neither as pending nor as failed.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct CatalogStats {
    #[serde(rename = "embeddedFiles")]
    pub embedded: u64,
    #[serde(rename = "skippedFiles")]
    pub skipped: u64,
    #[serde(rename = "failedFiles")]
    pub failed: u64,
    /// The files that wait for an embedding or for their removal.
    #[serde(rename = "pendingFiles")]
    pub pending: u64,
    #[serde(rename = "indexedBytes")]
    pub bytes: u64,
    /// The index job of the copy that is queued or runs, if any.
    #[serde(rename = "activeJob", default)]
    pub active_job: Option<serde::de::IgnoredAny>,
}

impl CatalogStats {
    /// Every file of the catalog: each one is in exactly one state.
    pub fn files(&self) -> u64 {
        self.embedded + self.skipped + self.failed + self.pending
    }
}

impl std::fmt::Display for CatalogStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "embedded {}; skipped {}; failed {}; pending {}",
            self.embedded, self.skipped, self.failed, self.pending
        )
    }
}
