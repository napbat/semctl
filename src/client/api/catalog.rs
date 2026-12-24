//! The file counts of a catalog: counted from its rows, or read from its
//! stats answer.

use serde::Deserialize;

use super::{CatalogFileStatus, CodebaseFile};

/// The persisted index state of a catalog, counted from its file statuses, or
/// the answer of `GET /v1/codebases/{id}/stats`. A skipped file is complete: it
/// counts neither as pending nor as failed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct CatalogCounts {
    #[serde(rename = "embeddedFiles")]
    pub embedded: u64,
    #[serde(rename = "skippedFiles")]
    pub skipped: u64,
    #[serde(rename = "failedFiles")]
    pub failed: u64,
    #[serde(rename = "pendingFiles")]
    pub pending: u64,
}

impl CatalogCounts {
    pub(crate) fn add(&mut self, file: &CodebaseFile) {
        match file.status {
            CatalogFileStatus::Embedded => self.embedded += 1,
            CatalogFileStatus::Skipped => self.skipped += 1,
            CatalogFileStatus::Failed => self.failed += 1,
            CatalogFileStatus::Pending => self.pending += 1,
            CatalogFileStatus::Other => {}
        }
    }
}

impl std::fmt::Display for CatalogCounts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "embedded {}; skipped {}; failed {}; pending {}",
            self.embedded, self.skipped, self.failed, self.pending
        )
    }
}
