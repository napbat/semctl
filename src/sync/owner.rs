//! Which semctl version syncs the checkouts of one configuration directory.
//!
//! Each semctl version sends the file set that its own file rules select, and
//! the server treats each manifest as the complete file set of the checkout.
//! Two versions that sync one checkout therefore delete each other's files on
//! every sync. One daemon runs for each version (see [`crate::ipc`]), and an
//! old session keeps an old daemon alive after an upgrade, so two versions can
//! run at the same time. This module makes sure that only one of them syncs.
//!
//! The record `sync-owner.json` in the configuration directory names the
//! version that owns local sync and the executable that it runs from. Before
//! each sync, a process applies these rules, in this order:
//!
//! 1. A process whose executable file was replaced on disk never syncs again.
//!    An installer replaced it, so it is no longer the installed version. This
//!    covers an upgrade and a downgrade in place.
//! 2. A process of the recorded version syncs.
//! 3. A process of a newer version than the record claims the record and
//!    syncs. The newest installed version wins.
//! 4. A process of an older version claims the record only when the recorded
//!    executable is gone, or when it is the file at the recorded path (a
//!    downgrade in place). Otherwise it does not sync while the newer version
//!    stays installed.
//!
//! A process that does not sync keeps serving its sessions. Its status names
//! the owner and the next step. The rules never let a surviving old process
//! take the record back from a newer installed version, because a process of
//! an old session cannot tell itself apart from a deliberate downgrade, and a
//! wrong guess deletes indexed files.

use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use same_file::Handle;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::commands::upgrade::{VersionCmp, compare_versions};

/// The version of this build.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// How often an owner asks the daemons of legacy versions to stop. A legacy
/// daemon cannot read the record, so stopping it is the only way to end its
/// sync. One check probes one local endpoint for each legacy version, which
/// costs a few milliseconds. Five minutes bounds how long a legacy daemon that
/// an old session started again can sync.
const LEGACY_SWEEP_EVERY: Duration = Duration::from_mins(5);

/// The owner of local sync, as the record file stores it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    /// The semctl version that owns local sync.
    version: String,
    /// The canonical path of the executable of the owner. `None` when that
    /// process could not locate its executable.
    executable: Option<PathBuf>,
}

/// Why this process does not sync, and what a person can do about it.
///
/// `semctl daemon status` and `sync_status` report it, so it is also a wire
/// type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SyncPause {
    /// Why this process does not sync, as one line for a person.
    pub(crate) reason: String,
    /// What a person can do about it.
    pub(crate) next: String,
}

impl fmt::Display for SyncPause {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} next: {}", self.reason, self.next)
    }
}

impl std::error::Error for SyncPause {}

/// A sync that the owner rules let run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Admitted {
    /// The caller asks the daemons of legacy versions to stop (see
    /// [`crate::daemon::control::stop_legacy_daemons`]).
    pub(crate) sweep_legacy: bool,
}

/// The facts that decide whether this process syncs.
struct Facts<'a> {
    version: &'a str,
    executable: Option<&'a Path>,
    replaced: bool,
    record: Option<&'a Record>,
    /// Whether the executable of the record still exists. An unknown
    /// executable counts as present.
    owner_installed: bool,
}

/// What this process does, from [`Facts`].
#[derive(Debug, PartialEq, Eq)]
enum Decision {
    Sync,
    Claim,
    Pause(Hold),
}

/// Why a process does not sync.
#[derive(Debug, PartialEq, Eq)]
enum Hold {
    /// The executable of this process was replaced on disk.
    Replaced,
    /// A newer version owns local sync and stays installed.
    Newer(Record),
}

/// The rules of the module documentation, as a pure function.
fn decide(facts: &Facts<'_>) -> Decision {
    if facts.replaced {
        return Decision::Pause(Hold::Replaced);
    }
    let Some(record) = facts.record else {
        return Decision::Claim;
    };
    if record.version == facts.version {
        return Decision::Sync;
    }
    match compare_versions(&record.version, facts.version) {
        VersionCmp::Same => Decision::Sync,
        // An unreadable version is not a known newer owner.
        VersionCmp::Older | VersionCmp::Unknown => Decision::Claim,
        VersionCmp::Newer => {
            let same_install = facts
                .executable
                .is_some_and(|own| record.executable.as_deref() == Some(own));
            if same_install || !facts.owner_installed {
                Decision::Claim
            } else {
                Decision::Pause(Hold::Newer(record.clone()))
            }
        }
    }
}

/// The executable of this process, as it was at the first check.
#[derive(Debug)]
struct Executable {
    /// The path that the process started from.
    path: PathBuf,
    /// The canonical form of `path`, which the record stores.
    canonical: PathBuf,
    /// The identity of the file at the first check. `None` when the file could
    /// not be opened then; such a process cannot detect a replacement.
    identity: Option<Handle>,
}

impl Executable {
    fn capture(path: PathBuf) -> Self {
        let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        let identity = Handle::from_path(&path)
            .inspect_err(|error| {
                warn!(%error, path = %path.display(), "cannot read this executable; a replacement on disk will not stop its sync");
            })
            .ok();
        Self {
            path,
            canonical,
            identity,
        }
    }

    /// Whether the file at the path is no longer the file of the first check.
    /// A file that cannot be opened counts as replaced: it was removed, or a
    /// replacement is in progress.
    fn replaced(&self) -> bool {
        self.identity.as_ref().is_some_and(|original| {
            Handle::from_path(&self.path).map_or(true, |current| current != *original)
        })
    }
}

/// The owner rules for one process. The engine keeps one, and a CLI command
/// that syncs builds one.
#[derive(Debug)]
pub(crate) struct SyncOwner {
    version: String,
    /// The record file, or why its location is unknown.
    record: Result<PathBuf, String>,
    /// The path of the executable of this process, when it is known.
    executable_path: Option<PathBuf>,
    /// Captured at the first check, which is the first sync of the process.
    executable: OnceLock<Option<Executable>>,
    /// When this process last asked the legacy daemons to stop.
    swept: Mutex<Option<Instant>>,
}

impl SyncOwner {
    /// The owner rules of this process: its version, its configuration
    /// directory, and its executable.
    pub(crate) fn for_this_process() -> Self {
        let record = crate::config::sync_owner_path().map_err(|error| format!("{error:#}"));
        let executable = std::env::current_exe()
            .inspect_err(
                |error| warn!(%error, "cannot locate this executable for the sync owner record"),
            )
            .ok();
        Self::new(VERSION.to_string(), record, executable)
    }

    fn new(version: String, record: Result<PathBuf, String>, executable: Option<PathBuf>) -> Self {
        Self {
            version,
            record,
            executable_path: executable,
            executable: OnceLock::new(),
            swept: Mutex::new(None),
        }
    }

    /// Whether this process may sync now. The file work runs on the blocking
    /// pool.
    pub(crate) async fn admit(self: &Arc<Self>) -> Result<Admitted, SyncPause> {
        let owner = self.clone();
        tokio::task::spawn_blocking(move || owner.check())
            .await
            .unwrap_or_else(|error| {
                Err(SyncPause {
                    reason: format!("the sync owner check did not finish: {error}"),
                    next: "Run the sync again.".to_string(),
                })
            })
    }

    /// The blocking body of [`Self::admit`].
    fn check(&self) -> Result<Admitted, SyncPause> {
        let record_path = self.record.as_deref().map_err(|error| SyncPause {
            reason: format!("cannot locate the sync owner record: {error}"),
            next: "Set HOME or XDG_CONFIG_HOME.".to_string(),
        })?;
        let executable = self
            .executable
            .get_or_init(|| self.executable_path.clone().map(Executable::capture))
            .as_ref();
        let record = read_record(record_path).map_err(|error| SyncPause {
            reason: format!("cannot read the sync owner record: {error:#}"),
            next: format!(
                "Correct the access to {}, or remove the file.",
                record_path.display()
            ),
        })?;
        let facts = Facts {
            version: &self.version,
            executable: executable.map(|executable| executable.canonical.as_path()),
            replaced: executable.is_some_and(Executable::replaced),
            record: record.as_ref(),
            owner_installed: record
                .as_ref()
                .and_then(|record| record.executable.as_deref())
                .is_none_or(Path::exists),
        };
        match decide(&facts) {
            Decision::Sync => Ok(Admitted {
                sweep_legacy: self.sweep_due(),
            }),
            Decision::Claim => {
                let claimed = Record {
                    version: self.version.clone(),
                    executable: facts.executable.map(Path::to_path_buf),
                };
                // Continue when the write fails: the rules admit this process
                // either way, and a newer process still claims the record.
                if let Err(error) = write_record(record_path, &claimed) {
                    warn!(
                        error = format!("{error:#}"),
                        "cannot write the sync owner record"
                    );
                }
                info!(
                    version = %self.version,
                    previous = record.as_ref().map_or("(none)", |record| record.version.as_str()),
                    "this semctl now owns local sync for this configuration"
                );
                Ok(Admitted {
                    sweep_legacy: self.sweep_due(),
                })
            }
            Decision::Pause(hold) => Err(self.pause(hold, executable)),
        }
    }

    fn pause(&self, hold: Hold, executable: Option<&Executable>) -> SyncPause {
        match hold {
            Hold::Replaced => SyncPause {
                reason: format!(
                    "The semctl executable {} was replaced on disk, so this semctl {} process no longer syncs local changes.",
                    executable.map_or_else(String::new, |executable| executable
                        .path
                        .display()
                        .to_string()),
                    self.version
                ),
                next: "Restart the agent session so that it runs the installed semctl.".to_string(),
            },
            Hold::Newer(record) => {
                let path = record.executable.as_deref().map_or_else(
                    || "(unknown path)".to_string(),
                    |path| path.display().to_string(),
                );
                SyncPause {
                    reason: format!(
                        "semctl {} ({path}) owns local sync for this configuration, so this semctl {} does not sync: its file rules would delete files that the newer version indexes.",
                        record.version, self.version
                    ),
                    next: format!(
                        "Restart the agent session so that it runs semctl {}, or remove {path} to give local sync back to semctl {}.",
                        record.version, self.version
                    ),
                }
            }
        }
    }

    /// Whether the legacy daemons are due for another stop request. The first
    /// admitted sync of a process is always due.
    fn sweep_due(&self) -> bool {
        let mut swept = self.swept.lock().unwrap_or_else(PoisonError::into_inner);
        let due = swept.is_none_or(|last| last.elapsed() >= LEGACY_SWEEP_EVERY);
        if due {
            *swept = Some(Instant::now());
        }
        due
    }
}

/// Read the record. A missing file is no record. A file that does not parse
/// is no record too: the next claim replaces it.
fn read_record(path: &Path) -> Result<Option<Record>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    match serde_json::from_slice(&bytes) {
        Ok(record) => Ok(Some(record)),
        Err(error) => {
            warn!(%error, path = %path.display(), "ignoring an unreadable sync owner record");
            Ok(None)
        }
    }
}

fn write_record(path: &Path, record: &Record) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let bytes = serde_json::to_vec_pretty(record).context("encode the sync owner record")?;
    crate::config::atomic_write_private(path, &bytes)
}

#[cfg(test)]
mod tests;
