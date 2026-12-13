//! The file counts of a catalog: counted from its rows, or read from its
//! stats answer.

use serde::Deserialize;

use super::{CatalogFileStatus, CodebaseFile};

/// The persisted index state of a catalog, counted from its file statuses. A
/// skipped file is complete: it counts neither as pending nor as failed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CatalogCounts {
    pub embedded: u64,
    pub skipped: u64,
    pub failed: u64,
    pub pending: u64,
}

impl CatalogCounts {
    pub(crate) fn add(&mut self, file: &CodebaseFile) {
        if file.skip_note().is_some() {
            self.skipped += 1;
            return;
        }
        match file.status.as_ref().map(CatalogFileStatus::indexing) {
            Some("ready") => self.embedded += 1,
            Some("failed") => self.failed += 1,
            Some("pending") => self.pending += 1,
            _ => {}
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

/// `GET /v1/codebases/{id}/stats` — the file counts of the catalog. A server
/// older than skipped files sends no `skippedFiles`, read as 0.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodebaseStats {
    #[serde(default, rename = "embeddedFiles")]
    pub embedded: u64,
    #[serde(default, rename = "skippedFiles")]
    pub skipped: u64,
    #[serde(default, rename = "failedFiles")]
    pub failed: u64,
    #[serde(default, rename = "pendingFiles")]
    pub pending: u64,
}

impl CodebaseStats {
    pub(crate) fn counts(&self) -> CatalogCounts {
        CatalogCounts {
            embedded: self.embedded,
            skipped: self.skipped,
            failed: self.failed,
            pending: self.pending,
        }
    }
}
