//! The `semctl daemon status` and `semctl daemon stop` client, and the stop
//! request to the daemons of legacy versions.
//!
//! Every request is one connection, one request line, one answer line. They
//! never elect and never spawn: asking a daemon that is not there is an
//! answer, not a reason to start one.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use tracing::{debug, warn};

use super::VERSION;
use super::status::{DaemonStatus, StopAck};
use crate::engine::coordinator::WatcherState;
use crate::ipc::handshake::{self, Request};
use crate::ipc::{self, Endpoint, Stream};
use crate::sync::SyncProgress;

/// Bound for the advisory daemon status probe used by `SessionStart`.
const CHECKOUT_STATUS_TIMEOUT: Duration = Duration::from_millis(100);

/// The semctl versions whose daemon cannot read the sync owner record (see
/// [`crate::sync::SyncOwner`]), so it cannot stop its own sync when a newer
/// version runs. The shared daemon came with 0.2.0. The list is closed: every
/// later version reads the record.
const LEGACY_VERSIONS: &[&str] = &[
    "0.2.0", "0.2.1", "0.2.2", "0.2.3", "0.2.4", "0.3.0", "0.4.0", "0.4.1", "0.4.2", "0.4.3",
    "0.4.4", "0.4.5", "0.4.6",
];

/// What both commands report when the endpoint has no daemon.
///
/// The endpoint is derived from the configuration directory, the build
/// version, and the user, so "this configuration" is the accurate scope: a
/// daemon may well be running for another one.
const NO_DAEMON: &str = "no daemon is running for this configuration";

/// Print the running daemon's status.
pub(crate) async fn status(json: bool) -> Result<()> {
    let mut stream = open().await?;
    let line = exchange(&mut stream, &Request::status(), "status").await?;
    let report: DaemonStatus =
        serde_json::from_slice(&line).context("decode the daemon status answer")?;
    if json {
        let rendered =
            serde_json::to_string_pretty(&report).context("render the daemon status as JSON")?;
        println!("{rendered}");
    } else {
        print!("{}", report.render());
    }
    Ok(())
}

/// Ask the running daemon to drain and exit.
pub(crate) async fn stop() -> Result<()> {
    let mut stream = open().await?;
    let line = exchange(&mut stream, &Request::stop(), "stop").await?;
    let ack: StopAck = serde_json::from_slice(&line).context("decode the daemon stop answer")?;
    println!(
        "semctl daemon {} (version {}) is stopping",
        ack.pid, ack.version
    );
    Ok(())
}

/// Ask the daemon of each legacy version for this configuration to stop, and
/// return the daemons that acknowledged.
///
/// A legacy daemon syncs with its own file rules until its last session ends,
/// and the server deletes every file that its manifest leaves out. Stopping
/// it also ends its sessions. Their hosts start `semctl mcp` again from the
/// installed executable. Best effort: a version with no daemon answers
/// nothing, and a failed request is logged, because the next sweep asks again.
pub(crate) async fn stop_legacy_daemons() -> Vec<StopAck> {
    match crate::config::config_dir() {
        Ok(config_dir) => stop_daemons_of(&config_dir, LEGACY_VERSIONS).await,
        Err(error) => {
            debug!(
                error = format!("{error:#}"),
                "no configuration directory; no legacy daemon to stop"
            );
            Vec::new()
        }
    }
}

/// Ask the daemon of each of `versions` for `config_dir` to stop. A daemon of
/// this build is never asked.
async fn stop_daemons_of(config_dir: &Path, versions: &[&str]) -> Vec<StopAck> {
    let mut stopped = Vec::new();
    for version in versions.iter().filter(|version| **version != VERSION) {
        match stop_version(config_dir, version).await {
            Ok(Some(ack)) => {
                warn!(
                    pid = ack.pid,
                    version = %ack.version,
                    "stopped the daemon of a legacy semctl version: it cannot stop its own sync, and its file rules delete indexed files"
                );
                stopped.push(ack);
            }
            Ok(None) => {}
            Err(error) => debug!(
                version,
                error = format!("{error:#}"),
                "the legacy daemon did not acknowledge the stop request"
            ),
        }
    }
    stopped
}

/// Ask the daemon of `version` to stop. `None` when no daemon answers.
async fn stop_version(config_dir: &Path, version: &str) -> Result<Option<StopAck>> {
    let endpoint = Endpoint::serving(config_dir, version)?;
    // A failed connection means that no daemon of this version runs, which is
    // the usual answer and not an error.
    let Ok(mut stream) = ipc::connect(&endpoint, Instant::now()).await else {
        return Ok(None);
    };
    let line = exchange(&mut stream, &Request::stop(), "stop").await?;
    serde_json::from_slice(&line)
        .context("decode the daemon stop answer")
        .map(Some)
}

/// The indexable files of the checkout at `root` named `file_name`, from the
/// scan cache of the running daemon. `None` when no daemon runs, when it does
/// not keep that checkout, or when it has not scanned it yet. The caller then
/// asks the server instead. A failure here is an absent answer, never an
/// error: the only caller is an advisory hook.
pub(crate) async fn indexed_paths(root: &Path, file_name: &str) -> Option<Vec<String>> {
    let mut stream = open().await.ok()?;
    let request = Request::indexed_paths(root.to_path_buf(), file_name);
    let line = exchange(&mut stream, &request, "indexed-path")
        .await
        .map_err(|error| debug!(error = format!("{error:#}"), "no indexed-path answer"))
        .ok()?;
    serde_json::from_slice::<handshake::IndexedPaths>(&line)
        .ok()?
        .paths
}

/// The progress of the local sync of the checkout at `root`, from the
/// running daemon. `None` when no daemon runs, when it does not keep that
/// checkout, or when no sync of it runs now. A failure here is an absent
/// answer, never an error: the progress only adds detail to a note.
pub(crate) async fn checkout_sync(root: &Path) -> Option<SyncProgress> {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut stream = open().await.ok()?;
    let line = exchange(&mut stream, &Request::status(), "status")
        .await
        .map_err(|error| debug!(error = format!("{error:#}"), "no status answer"))
        .ok()?;
    serde_json::from_slice::<DaemonStatus>(&line)
        .ok()?
        .coordinators
        .into_iter()
        .find(|coordinator| coordinator.root == root)?
        .sync_progress
}

/// One short status phrase for `root` from the running daemon, for advisory
/// session orientation. Returns `None` when no daemon answers within
/// [`CHECKOUT_STATUS_TIMEOUT`] or when the daemon does not hold `root`.
pub(crate) async fn checkout_status_summary(root: &Path) -> Option<String> {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let probe = async {
        let mut stream = open().await.ok()?;
        let line = exchange(&mut stream, &Request::status(), "status")
            .await
            .ok()?;
        let coordinator = serde_json::from_slice::<DaemonStatus>(&line)
            .ok()?
            .coordinators
            .into_iter()
            .find(|coordinator| coordinator.root == root)?;
        let summary = if coordinator.first_index.is_some() {
            "initial index in progress"
        } else if coordinator.running || coordinator.sync_progress.is_some() {
            "syncing local changes"
        } else if coordinator.last_error.is_some() {
            "last local sync failed; verify edited files locally"
        } else if coordinator.watcher == WatcherState::Active {
            "live-watched and current"
        } else {
            "synced automatically"
        };
        Some(summary.to_owned())
    };
    tokio::time::timeout(CHECKOUT_STATUS_TIMEOUT, probe)
        .await
        .ok()
        .flatten()
}

/// Connect to this configuration's endpoint, without starting a daemon.
///
/// The deadline is now, so the connection is not retried: a control command
/// reports what is running, and waiting for a daemon that may never bind would
/// only delay that answer. The transport error is logged rather than reported,
/// because "the socket is missing", "the socket is stale", and "the pipe is
/// gone" are the same fact for a person: no daemon is there.
async fn open() -> Result<Stream> {
    let endpoint = Endpoint::current().context("locate the local daemon endpoint")?;
    ipc::connect(&endpoint, Instant::now())
        .await
        .map_err(|error| {
            debug!(
                error = format!("{error:#}"),
                "no daemon answered the local endpoint"
            );
            anyhow!(NO_DAEMON)
        })
}

/// Send one control request and read its one answer line.
///
/// A connection that closes before the answer means the daemon was exiting,
/// which is the same fact as no daemon at all.
async fn exchange(stream: &mut Stream, request: &Request, name: &str) -> Result<Vec<u8>> {
    let no_daemon = |error: handshake::HandshakeError, context: String| {
        if ipc::connection_lost(&error) {
            debug!(%error, "the daemon closed the connection before it answered");
            anyhow!(NO_DAEMON)
        } else {
            anyhow::Error::new(error).context(context)
        }
    };
    handshake::write_line_async(stream, request)
        .await
        .map_err(|error| no_daemon(error, format!("send the {name} request")))?;
    handshake::read_answer_async(stream)
        .await
        .map_err(|error| no_daemon(error, format!("read the {name} answer")))
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::{NO_DAEMON, exchange};
    use super::{StopAck, stop_daemons_of};
    #[cfg(unix)]
    use crate::ipc::Stream;
    use crate::ipc::handshake::{self, Request};
    use crate::ipc::{Election, Endpoint, Listener};

    /// The incident: a daemon of an old version keeps syncing after an
    /// upgrade. A legacy daemon cannot read the sync owner record, so a newer
    /// semctl asks it to stop, and only the daemons that answer are reported.
    #[tokio::test]
    async fn the_daemon_of_a_legacy_version_is_asked_to_stop() {
        let config = tempfile::tempdir().expect("a temporary configuration directory");
        let endpoint = Endpoint::serving(config.path(), "0.4.3").expect("the legacy endpoint");
        let Election::Won(listener) = Listener::bind(&endpoint).expect("bind the endpoint") else {
            panic!("no other daemon serves a new temporary endpoint");
        };
        let daemon = tokio::spawn(async move {
            let mut stream = listener.accept().await.expect("accept the stop request");
            let line = handshake::read_line_async(&mut stream)
                .await
                .expect("read the request");
            let request = handshake::decode_request(&line).expect("decode the request");
            let ack = StopAck {
                pid: 7,
                version: "0.4.3".to_string(),
            };
            handshake::write_answer_async(&mut stream, &ack)
                .await
                .expect("answer the request");
            request
        });

        let stopped = stop_daemons_of(config.path(), &["0.4.3", "0.4.4"]).await;

        assert!(matches!(
            daemon.await.expect("the fake daemon"),
            Request::Stop { .. }
        ));
        assert_eq!(stopped.len(), 1, "{stopped:?}");
        assert_eq!((stopped[0].pid, stopped[0].version.as_str()), (7, "0.4.3"));
    }

    /// A daemon that is exiting can accept from its listen queue and then
    /// close. The request write then fails with a broken pipe or the answer
    /// read sees end of file, depending on the platform. Both mean no daemon.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_daemon_that_closes_before_it_answers_is_no_daemon() {
        let (client, daemon) = tokio::net::UnixStream::pair().expect("a socket pair");
        drop(daemon);
        let mut client = Stream::Socket(client);
        let error = exchange(&mut client, &Request::status(), "status")
            .await
            .expect_err("a closed daemon answers nothing");
        assert_eq!(format!("{error:#}"), NO_DAEMON);
    }
}
