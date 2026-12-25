//! The daemon role: own the endpoint, serve one session per connection, and
//! exit when nothing needs this process any more.
//!
//! The loop is deliberately small. It accepts, it reaps finished session
//! tasks, and it watches four reasons to stop: an operating-system signal, a
//! `stop` control request, an idle period, and a replaced executable with no
//! session attached (see [`rollover`]). Everything a connection does
//! happens in its own task, so one slow session cannot hold up the accept
//! loop or another session.
//!
//! Ownership and cancellation:
//!
//! - Every connection is one task in one [`JoinSet`]. The task owns its
//!   [`Stream`], so ending the task closes that connection.
//! - Every task holds a connection guard, and an attached session holds a
//!   session guard as well. The guards are what the status line reports and
//!   what the idle exit decides on, and a dropped guard is also correct for a
//!   task that was aborted.
//! - The drain aborts every task, which closes every connection. A connected
//!   client observes end of file, which is the same event as a daemon that
//!   went away, and its host reconnects if it wants another session.

mod rollover;

use std::io;
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex as StdMutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tracing::{debug, info, warn};

use super::{VERSION, session, status};
use crate::engine::{Engine, EngineSettings};
use crate::ipc::handshake::{self, HandshakeError, PROTOCOL, Request, Response};
use crate::ipc::{Election, Endpoint, Listener, Stream};
use crate::session::PER_SESSION_VARS;

/// How long the daemon stays alive after its last session.
const IDLE_SECS_VAR: &str = "SEMCTX_DAEMON_IDLE_SECS";

/// Idle delay when `SEMCTX_DAEMON_IDLE_SECS` is unset or unreadable.
const DEFAULT_IDLE: Duration = Duration::from_mins(10);

/// Shortest time a daemon that has served no session stays alive.
///
/// A daemon is started by a client that is still connecting. The idle delay
/// may be shorter than that — `SEMCTX_DAEMON_IDLE_SECS=0` means "exit with the
/// last session" — so the first deadline never depends on it. The grace ends
/// with the first session: from then on the configured idle delay applies.
const STARTUP_GRACE: Duration = Duration::from_secs(30);

/// First wait after an accept failure.
const FIRST_ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// Longest wait after an accept failure.
const LAST_ACCEPT_BACKOFF: Duration = Duration::from_secs(2);

/// Longest the drain waits for the session tasks it aborted.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Worker threads of the daemon runtime. Two keep a small machine serving
/// while one worker waits; eight bound the cost on a large one.
const WORKER_RANGE: RangeInclusive<usize> = 2..=8;

/// Blocking threads of the daemon runtime. Every tree scan, policy load, and
/// watch registration runs on one of these.
const MAX_BLOCKING_THREADS: usize = 64;

/// How this daemon process was started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Launch {
    /// A `semctl mcp` client started this daemon. The daemon must not share a
    /// Windows job with that client, so it checks job membership before it
    /// binds the endpoint.
    Automatic,
    /// A user ran `semctl daemon run`. The user owns this daemon's lifetime,
    /// so no job check applies.
    Manual,
}

impl Launch {
    /// Map the hidden `--require-detached` flag, which only a client passes.
    pub(crate) fn from_require_detached(require_detached: bool) -> Self {
        if require_detached {
            Self::Automatic
        } else {
            Self::Manual
        }
    }
}

/// Run the daemon role, including its own runtime.
///
/// `main` calls this before it builds any other runtime: this runtime is
/// bounded on purpose, because one daemon serves every session of this user
/// and must not size itself as if it served one.
pub(crate) fn run(launch: Launch) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads(std::thread::available_parallelism().ok()))
        .max_blocking_threads(MAX_BLOCKING_THREADS)
        .enable_all()
        .build()
        .context("build the daemon runtime")?;
    runtime.block_on(serve(launch))
}

/// How many worker threads the daemon runtime gets.
fn worker_threads(parallelism: Option<std::num::NonZero<usize>>) -> usize {
    parallelism
        .map_or(*WORKER_RANGE.start(), std::num::NonZero::get)
        .clamp(*WORKER_RANGE.start(), *WORKER_RANGE.end())
}

/// Serve the local endpoint until this daemon drains.
///
/// A lost election is a normal outcome and not an error: another daemon
/// already serves this endpoint, so this process has nothing to do and exits
/// with status 0.
///
/// Call this inside a Tokio runtime. [`run`] builds the daemon's own; the
/// command dispatcher in [`crate::commands::daemon`] reaches this function
/// when a runtime already exists.
pub(crate) async fn serve(launch: Launch) -> Result<()> {
    if launch == Launch::Automatic {
        // Check before binding: no other client may attach to a daemon whose
        // lifetime still belongs to its launching host's Windows job.
        super::spawn::ensure_detached()?;
    }
    let endpoint = Endpoint::current().context("locate the local daemon endpoint")?;
    let listener = match Listener::bind(&endpoint).context("bind the local daemon endpoint")? {
        Election::Lost => {
            info!(
                endpoint = endpoint.id(),
                "another semctl daemon already serves this endpoint; exiting"
            );
            return Ok(());
        }
        Election::Won(listener) => listener,
    };
    warn_about_session_environment();

    let idle_after = idle_after(std::env::var(IDLE_SECS_VAR).ok().as_deref());
    let daemon = Arc::new(Daemon {
        engine: Engine::new(EngineSettings::from_environment()).context("build the engine")?,
        sessions: Arc::new(Sessions::new()),
        stop: Notify::new(),
        started: Instant::now(),
        pid: std::process::id(),
    });
    let rollover = rollover::Rollover::from_environment().await;
    info!(
        endpoint = endpoint.id(),
        pid = daemon.pid,
        version = VERSION,
        idle_secs = idle_after.as_secs(),
        auto_update = rollover.is_some(),
        "semctl daemon serves the local endpoint"
    );

    let mut tasks = JoinSet::new();
    let reason = accept_loop(&listener, &daemon, &mut tasks, idle_after, rollover).await;
    drain(listener, tasks, daemon, reason).await;
    Ok(())
}

/// Warn once about a per-session variable in the daemon's own environment.
///
/// A client removes these before it spawns a daemon, so one that is present
/// came from a daemon started by hand. The daemon never reads them: every
/// session is described by its own attach body.
fn warn_about_session_environment() {
    for name in PER_SESSION_VARS {
        if std::env::var_os(name).is_some() {
            warn!(
                variable = name,
                "this daemon ignores the per-session variable in its own environment; \
                 every session is described by its attach request"
            );
        }
    }
}

/// The idle delay. An absent or unreadable value keeps the default, which is
/// the rule every other environment key in this program follows.
///
/// `0` means "exit as soon as the last session ends", which is what a test
/// that measures the idle exit asks for.
fn idle_after(raw: Option<&str>) -> Duration {
    raw.and_then(|value| value.trim().parse().ok())
        .map_or(DEFAULT_IDLE, Duration::from_secs)
}

/// Everything one daemon shares across its connections.
pub(super) struct Daemon {
    /// The shared engine. Every session holds a clone, so a second session on
    /// one checkout adds a lease and nothing else.
    engine: Arc<Engine>,
    /// What the status line reports and what the idle exit decides on.
    sessions: Arc<Sessions>,
    /// Notified by a `stop` control request, after its answer is on the wire.
    stop: Notify,
    /// When this daemon won its election.
    started: Instant,
    /// This daemon's process id. It names every session of this daemon.
    pid: u32,
}

impl Daemon {
    pub(super) fn engine(&self) -> &Arc<Engine> {
        &self.engine
    }

    pub(super) fn sessions(&self) -> &Arc<Sessions> {
        &self.sessions
    }

    /// Seconds since this daemon won its election.
    pub(super) fn uptime_secs(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    pub(super) fn pid(&self) -> u32 {
        self.pid
    }

    #[cfg(all(test, unix))]
    pub(super) fn for_test(engine: Arc<Engine>) -> Arc<Self> {
        Arc::new(Self {
            engine,
            sessions: Arc::new(Sessions::new()),
            stop: Notify::new(),
            started: Instant::now(),
            pid: 42,
        })
    }
}

/// Why the accept loop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrainReason {
    /// The operating system asked this process to stop.
    Signal,
    /// A client sent a `stop` control request.
    Stop,
    /// No session was served for the idle delay.
    Idle,
    /// The executable was replaced and no session was attached.
    Superseded,
}

/// Accept connections until something asks this daemon to stop.
///
/// An accept failure never ends the loop. `EMFILE`, `ENFILE`, `ECONNABORTED`,
/// and `ENOBUFS` are transient, and draining every session because one
/// connection could not be accepted would turn a momentary resource shortage
/// into a lost session for every other client. The loop waits with a backoff
/// instead, which also keeps a repeating failure from spinning a worker. The
/// wait delays the other stop reasons by at most [`LAST_ACCEPT_BACKOFF`]: a
/// signal stays pending, a `stop` request holds its notification, and the idle
/// and replacement checks read state that the wait does not change.
async fn accept_loop(
    listener: &Listener,
    daemon: &Arc<Daemon>,
    tasks: &mut JoinSet<()>,
    idle_after: Duration,
    rollover: Option<rollover::Rollover>,
) -> DrainReason {
    // Built once and polled across every iteration: the signal handler must be
    // installed before the first connection, and a signal that arrives while
    // another branch is running must not be lost.
    let mut shutdown = std::pin::pin!(shutdown_signal());
    // Built once for the same reason: a replacement it has seen must survive
    // every accepted connection.
    let mut superseded = std::pin::pin!(rollover::superseded(rollover, &daemon.sessions));
    let mut backoff = FIRST_ACCEPT_BACKOFF;
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(stream) => {
                    // Reap what finished since the last connection, so a
                    // long-lived daemon keeps no entry per session it served.
                    // Reaping here rather than in its own branch keeps one
                    // mutable borrow of the set in one place.
                    while let Some(finished) = tasks.try_join_next() {
                        if let Err(error) = finished
                            && !error.is_cancelled()
                        {
                            warn!(%error, "a session task ended unexpectedly");
                        }
                    }
                    // The guard is taken here, not in the task: a connection
                    // that is accepted but not yet running must already hold
                    // the daemon open.
                    let connection = Sessions::connect(daemon.sessions.clone());
                    let daemon = daemon.clone();
                    tasks.spawn(handle(daemon, stream, connection));
                    backoff = FIRST_ACCEPT_BACKOFF;
                }
                Err(error) => {
                    warn!(
                        error = format!("{error:#}"),
                        backoff_ms = backoff.as_millis(),
                        "could not accept a connection; this daemon keeps accepting"
                    );
                    tokio::time::sleep(backoff).await;
                    backoff = next_accept_backoff(backoff);
                }
            },
            () = shutdown.as_mut() => return DrainReason::Signal,
            () = daemon.stop.notified() => return DrainReason::Stop,
            () = daemon.sessions.wait_idle_for(idle_after) => return DrainReason::Idle,
            () = superseded.as_mut() => return DrainReason::Superseded,
        }
    }
}

/// The wait after the next accept failure in a row.
fn next_accept_backoff(current: Duration) -> Duration {
    current.saturating_mul(2).min(LAST_ACCEPT_BACKOFF)
}

/// Resolve when the operating system asks this daemon to stop.
///
/// Unix listens for `SIGTERM` as well as the console interrupt, because a
/// service manager and `semctl daemon stop`'s neighbors both use it. Windows
/// has no `SIGTERM`; its console control events arrive through `ctrl_c`.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    outcome = tokio::signal::ctrl_c() => await_interrupt(outcome).await,
                    _ = terminate.recv() => {}
                }
                return;
            }
            Err(error) => warn!(
                %error,
                "cannot listen for SIGTERM; this daemon still stops on an interrupt, \
                 on a stop request, and when idle"
            ),
        }
    }
    await_interrupt(tokio::signal::ctrl_c().await).await;
}

/// Treat a failed handler installation as "no interrupt will arrive".
///
/// Returning would look like a signal and drain a healthy daemon at once. The
/// other two stop reasons still work.
async fn await_interrupt(outcome: io::Result<()>) {
    if let Err(error) = outcome {
        warn!(
            %error,
            "cannot listen for the interrupt signal; this daemon still stops on a \
             stop request and when idle"
        );
        std::future::pending::<()>().await;
    }
}

/// Stop serving, in this order:
///
/// 1. Drop the listener. The daemon stops accepting, and on Unix the socket
///    file goes with it, so the next client starts a new daemon instead of
///    connecting to one that is leaving.
/// 2. Abort every connection task. Each task owns its connection, so every
///    connected client observes end of file.
/// 3. Release the engine, which cancels every coordinator, releases every
///    watch registration, and drops the shared transport.
///
/// The whole drain is bounded by [`DRAIN_TIMEOUT`]. A session that cannot be
/// aborted inside it — one inside blocking work, which is not a cancellation
/// point — keeps its handle on the engine, and process exit releases the rest.
async fn drain(
    listener: Listener,
    mut tasks: JoinSet<()>,
    daemon: Arc<Daemon>,
    reason: DrainReason,
) {
    info!(
        ?reason,
        sessions = daemon.sessions.session_count(),
        "semctl daemon is draining"
    );
    drop(listener);
    tasks.abort_all();
    let joined = tokio::time::timeout(DRAIN_TIMEOUT, async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    if joined.is_err() {
        warn!("a session did not end inside the drain timeout; exiting anyway");
    }
    let checkouts = daemon.engine.registry().len();
    // The last strong handle, unless a task outlived the timeout above.
    drop(daemon);
    info!(?reason, checkouts, "semctl daemon stopped");
}

/// Read one handshake line from a new connection and do what it asks.
///
/// A connection whose first line is absent, too long, malformed, or late is
/// closed without an answer beyond the protocol case below. That is a probe or
/// a broken client, not an event a person needs to see, so it is logged at
/// debug level.
async fn handle(daemon: Arc<Daemon>, mut stream: Stream, connection: ConnectionGuard) {
    // `read_line_async` bounds the read with the handshake exchange timeout.
    let line = match handshake::read_line_async(&mut stream).await {
        Ok(line) => line,
        Err(error) => {
            debug!(%error, "closing a connection that sent no usable handshake");
            return;
        }
    };
    let request = match handshake::decode_request(&line) {
        Ok(request) => request,
        // A peer that speaks another wire version deserves a reason: its
        // endpoint name matched, so the mismatch is worth reporting.
        Err(error @ HandshakeError::ProtocolMismatch { .. }) => {
            reject(&mut stream, &error.to_string()).await;
            return;
        }
        Err(error) => {
            debug!(%error, "closing a connection with an unusable handshake");
            return;
        }
    };
    match request {
        Request::Attach {
            protocol,
            version,
            session,
        } => {
            if let Some(reason) = version_mismatch(protocol, &version) {
                reject(&mut stream, &reason).await;
                return;
            }
            session::serve(&daemon, stream, *session, connection).await;
        }
        Request::Status { .. } => answer_status(&daemon, &mut stream).await,
        Request::Stop { .. } => answer_stop(&daemon, &mut stream).await,
        Request::IndexedPaths {
            root, file_name, ..
        } => answer_indexed_paths(&daemon, &mut stream, &root, &file_name).await,
        Request::Code {
            protocol,
            version,
            session,
            js,
            budget,
            codebase,
        } => {
            let input = crate::code::service::CodeInput {
                js,
                budget,
                codebase,
            };
            super::code::serve(
                &daemon, stream, protocol, &version, *session, input, connection,
            )
            .await;
        }
    }
}

/// Why this daemon cannot serve a client of another build.
///
/// The endpoint identity already carries the version, so a mismatch here means
/// the client reached this endpoint some other way. One process cannot serve
/// two protocol versions, so it says so instead of guessing.
pub(super) fn version_mismatch(protocol: u32, version: &str) -> Option<String> {
    if protocol != PROTOCOL {
        return Some(format!(
            "this daemon speaks handshake protocol {PROTOCOL}, not {protocol}"
        ));
    }
    if version != VERSION {
        return Some(format!(
            "this daemon is semctl {VERSION}; a semctl {version} client needs its own daemon"
        ));
    }
    None
}

/// Refuse a connection with a reason the client can print.
///
/// Best effort: a client that already went away cannot be told anything, and
/// the connection closes either way.
async fn reject(stream: &mut Stream, reason: &str) {
    debug!(reason, "refusing a connection");
    if let Err(error) =
        handshake::write_line_async(stream, &Response::rejected(VERSION, reason)).await
    {
        debug!(%error, "could not deliver the refusal");
    }
}

/// Answer one `status` request with one JSON line, then close.
async fn answer_status(daemon: &Arc<Daemon>, stream: &mut Stream) {
    let report = status::snapshot(daemon).await;
    // One line per checkout: the answer outgrows a handshake line long before
    // the daemon outgrows the scale it serves.
    if let Err(error) = handshake::write_answer_async(stream, &report).await {
        debug!(%error, "could not deliver the status line");
    }
}

/// The most paths one indexed-path answer carries. A hook names one file, so
/// a long list is no answer the hook can use.
const MAX_INDEXED_PATHS: usize = 16;

/// Answer one indexed-path request from the scan cache of the coordinator of
/// `root`. The answer has no paths when no coordinator of this daemon keeps
/// that checkout, or when it has not finished a scan.
async fn answer_indexed_paths(
    daemon: &Arc<Daemon>,
    stream: &mut Stream,
    root: &std::path::Path,
    file_name: &str,
) {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let paths = daemon
        .engine
        .registry()
        .coordinators()
        .iter()
        .filter(|coordinator| coordinator.root() == root)
        .find_map(|coordinator| coordinator.indexable_named(file_name, MAX_INDEXED_PATHS));
    let answer = handshake::IndexedPaths { paths };
    if let Err(error) = handshake::write_answer_async(stream, &answer).await {
        debug!(%error, "could not deliver the indexed-path line");
    }
}

/// Answer one `stop` request, then start the drain.
///
/// The answer goes out first. The drain aborts this task, so a client that was
/// told nothing would see only end of file and could not report the daemon it
/// stopped.
async fn answer_stop(daemon: &Arc<Daemon>, stream: &mut Stream) {
    let ack = status::StopAck {
        pid: daemon.pid,
        version: VERSION.to_string(),
    };
    if let Err(error) = handshake::write_answer_async(stream, &ack).await {
        debug!(%error, "could not acknowledge the stop request");
    }
    info!("a client asked this daemon to stop");
    daemon.stop.notify_one();
}

/// What one daemon has open, and when it last had no session.
///
/// Three pieces of state, because the idle exit is three different questions.
///
/// - `attached` is what a person asked about: the MCP sessions this daemon
///   serves. It is also what the idle clock follows.
/// - `idle_since` is when the last session ended, or when the daemon started.
///   The deadline is an absolute instant, so watching a daemon cannot keep it
///   alive: `semctl daemon status` in a loop must not stop an unused daemon
///   from exiting. Before the first session the deadline is also held back to
///   [`STARTUP_GRACE`] after the start, so a daemon cannot exit while the
///   client that started it is still connecting.
/// - `in_flight` is every open connection, including one still in its
///   handshake. It never moves the deadline. It only defers the decision at
///   the instant the deadline passes, so a client that is attaching right then
///   is not cut off.
pub(super) struct Sessions {
    attached: AtomicUsize,
    in_flight: AtomicUsize,
    /// `Some` while no session is attached: the instant that became true.
    idle_since: StdMutex<Option<Instant>>,
    /// Session ids issued so far. It only ever grows, so no two sessions of
    /// one daemon share an id. A value of zero also means that this daemon has
    /// never served a session, which is what the startup grace applies to.
    issued: AtomicU64,
    /// When this daemon started counting, for the startup grace.
    started: Instant,
    /// Notified after every change to any of the above.
    changed: Notify,
}

impl Sessions {
    fn new() -> Self {
        Self {
            attached: AtomicUsize::new(0),
            in_flight: AtomicUsize::new(0),
            // A daemon nothing ever uses exits after one idle delay.
            idle_since: StdMutex::new(Some(Instant::now())),
            issued: AtomicU64::new(0),
            started: Instant::now(),
            changed: Notify::new(),
        }
    }

    /// When an idle wait that started at `since` may end.
    ///
    /// A daemon that has served no session yet was started by a client that is
    /// still connecting. Its first deadline is therefore never earlier than
    /// the startup grace, whatever the idle delay is: with
    /// `SEMCTX_DAEMON_IDLE_SECS=0` the daemon would otherwise drain before its
    /// own client attached, and with any other value a connection waiting in
    /// the backlog would be closed with no answer.
    fn deadline(&self, since: Instant, idle: Duration) -> Instant {
        let deadline = since + idle;
        if self.issued.load(Ordering::Acquire) == 0 {
            return deadline.max(self.started + STARTUP_GRACE);
        }
        deadline
    }

    /// How many MCP sessions this daemon serves.
    pub(super) fn session_count(&self) -> usize {
        self.attached.load(Ordering::Acquire)
    }

    /// Count one open connection until the guard drops.
    pub(super) fn connect(sessions: Arc<Self>) -> ConnectionGuard {
        sessions.in_flight.fetch_add(1, Ordering::AcqRel);
        sessions.changed.notify_waiters();
        ConnectionGuard { sessions }
    }

    /// Count one attached session until the guard drops, and name it.
    ///
    /// The id is `{pid}-{counter}`: the pid tells two daemons apart in a log,
    /// and the counter tells two sessions of one daemon apart.
    pub(super) fn attach(sessions: Arc<Self>, pid: u32) -> SessionGuard {
        let ordinal = sessions.issued.fetch_add(1, Ordering::AcqRel) + 1;
        sessions.attached.fetch_add(1, Ordering::AcqRel);
        // The daemon is in use. The clock starts again when the last session
        // ends, not when this one began.
        *lock(&sessions.idle_since) = None;
        sessions.changed.notify_waiters();
        SessionGuard {
            id: format!("{pid}-{ordinal}"),
            sessions,
        }
    }

    /// Record one-shot RPC activity so active `Request::Code` traffic keeps
    /// the daemon warm when no MCP session is attached.
    pub(super) fn record_activity(&self) {
        self.issued.fetch_add(1, Ordering::AcqRel);
        if self.attached.load(Ordering::Acquire) == 0 {
            *lock(&self.idle_since) = Some(Instant::now());
        }
        self.changed.notify_waiters();
    }

    /// Resolve once this daemon has served no session for `idle`.
    ///
    /// The caller re-creates this future on every turn of its accept loop.
    /// That is safe because the deadline is absolute: only the end of the last
    /// session moves it.
    ///
    /// `idle` of zero resolves as soon as nothing is attached and nothing is
    /// connected, except before the first session: see [`Self::deadline`].
    async fn wait_idle_for(&self, idle: Duration) {
        loop {
            let changed = self.changed.notified();
            let mut changed = std::pin::pin!(changed);
            // Register before the state is read. A session that arrives
            // between the read and the wait would otherwise be missed.
            changed.as_mut().enable();
            let idle_since = *lock(&self.idle_since);
            match idle_since {
                // Nothing to wait for on the clock: a session is attached, or
                // a connection is being handled right now. The next change
                // decides.
                None => changed.as_mut().await,
                Some(_) if self.in_flight.load(Ordering::Acquire) > 0 => {
                    changed.as_mut().await;
                }
                Some(since) => {
                    tokio::select! {
                        () = tokio::time::sleep_until(self.deadline(since, idle)) => {
                            // Re-read under the deadline: a client may have
                            // connected while the timer ran.
                            if self.in_flight.load(Ordering::Acquire) == 0
                                && self.attached.load(Ordering::Acquire) == 0
                            {
                                return;
                            }
                        }
                        () = changed.as_mut() => {}
                    }
                }
            }
        }
    }

    /// Record that the state changed, so a waiter reads it again.
    fn changed(&self) {
        self.changed.notify_waiters();
    }
}

/// A poisoned idle lock means a previous holder panicked while it held one
/// instant. Recovering keeps the idle exit working; refusing would make the
/// daemon unable to decide that it is idle.
fn lock<T>(value: &StdMutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One open connection, counted while the daemon decides that it is idle.
pub(super) struct ConnectionGuard {
    sessions: Arc<Sessions>,
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.sessions.in_flight.fetch_sub(1, Ordering::AcqRel);
        self.sessions.changed();
    }
}

/// One attached MCP session, counted for the status line.
pub(super) struct SessionGuard {
    id: String,
    sessions: Arc<Sessions>,
}

impl SessionGuard {
    /// The opaque identifier this session is named by.
    pub(super) fn id(&self) -> &str {
        &self.id
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        if self.sessions.attached.fetch_sub(1, Ordering::AcqRel) == 1 {
            // The last session ended. The idle clock starts here.
            *lock(&self.sessions.idle_since) = Some(Instant::now());
        }
        self.sessions.changed();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::{
        DEFAULT_IDLE, FIRST_ACCEPT_BACKOFF, LAST_ACCEPT_BACKOFF, PROTOCOL, STARTUP_GRACE, Sessions,
        VERSION, idle_after, next_accept_backoff, version_mismatch, worker_threads,
    };

    #[test]
    fn the_idle_delay_falls_back_to_the_default() {
        assert_eq!(idle_after(Some("30")), Duration::from_secs(30));
        assert_eq!(idle_after(Some("  30\n")), Duration::from_secs(30));
        assert_eq!(idle_after(Some("0")), Duration::ZERO);
        assert_eq!(idle_after(None), DEFAULT_IDLE);
        assert_eq!(idle_after(Some("")), DEFAULT_IDLE);
        assert_eq!(idle_after(Some("soon")), DEFAULT_IDLE);
        assert_eq!(idle_after(Some("-5")), DEFAULT_IDLE);
    }

    #[test]
    fn the_worker_count_stays_inside_the_documented_bounds() {
        assert_eq!(worker_threads(None), 2, "an unknown machine still serves");
        assert_eq!(worker_threads(std::num::NonZero::new(1)), 2);
        assert_eq!(worker_threads(std::num::NonZero::new(4)), 4);
        assert_eq!(worker_threads(std::num::NonZero::new(64)), 8);
    }

    #[test]
    fn a_client_of_this_build_is_accepted() {
        assert_eq!(version_mismatch(PROTOCOL, VERSION), None);
    }

    #[test]
    fn another_protocol_or_version_is_refused_with_a_reason() {
        let protocol = version_mismatch(PROTOCOL + 1, VERSION).expect("a protocol mismatch");
        assert!(protocol.contains("handshake protocol"), "{protocol}");
        let version = version_mismatch(PROTOCOL, "0.0.1").expect("a version mismatch");
        assert!(version.contains("0.0.1"), "{version}");
        assert!(version.contains(VERSION), "{version}");
    }

    #[test]
    fn session_ids_carry_the_daemon_pid_and_never_repeat() {
        let sessions = Arc::new(Sessions::new());
        let first = Sessions::attach(sessions.clone(), 42);
        let second = Sessions::attach(sessions.clone(), 42);

        assert_eq!(first.id(), "42-1");
        assert_eq!(second.id(), "42-2");
        assert_eq!(sessions.session_count(), 2);
    }

    #[test]
    fn a_dropped_guard_leaves_no_session_behind() {
        let sessions = Arc::new(Sessions::new());
        {
            let _session = Sessions::attach(sessions.clone(), 1);
            let _connection = Sessions::connect(sessions.clone());
            assert_eq!(sessions.session_count(), 1);
        }
        assert_eq!(sessions.session_count(), 0);
    }

    /// A daemon that is serving a session must not exit.
    #[tokio::test(start_paused = true)]
    async fn the_idle_wait_never_ends_while_a_session_is_attached() {
        let sessions = Arc::new(Sessions::new());
        let _session = Sessions::attach(sessions.clone(), 1);

        assert!(
            tokio::time::timeout(
                Duration::from_mins(10),
                sessions.wait_idle_for(Duration::from_secs(5))
            )
            .await
            .is_err(),
            "an attached session must keep the daemon alive"
        );
    }

    /// The clock starts when the last session ends.
    #[tokio::test(start_paused = true)]
    async fn the_idle_wait_ends_after_the_last_session_leaves() {
        let sessions = Arc::new(Sessions::new());
        let session = Sessions::attach(sessions.clone(), 1);
        tokio::time::sleep(Duration::from_secs(30)).await;
        drop(session);

        let started = tokio::time::Instant::now();
        tokio::time::timeout(
            Duration::from_mins(10),
            sessions.wait_idle_for(Duration::from_secs(5)),
        )
        .await
        .expect("the idle wait must end after the last session");
        assert_eq!(started.elapsed(), Duration::from_secs(5));
    }

    /// Watching a daemon must not keep it alive. A control connection —
    /// `semctl daemon status` in a loop — is not a session, and it must not
    /// move the deadline.
    #[tokio::test(start_paused = true)]
    async fn a_control_connection_does_not_move_the_idle_deadline() {
        let sessions = Arc::new(Sessions::new());
        drop(Sessions::attach(sessions.clone(), 1));
        let started = tokio::time::Instant::now();

        let waiting = tokio::spawn({
            let sessions = sessions.clone();
            async move { sessions.wait_idle_for(Duration::from_secs(5)).await }
        });
        for _ in 0..8 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            drop(Sessions::connect(sessions.clone()));
        }

        waiting.await.expect("the idle wait task finished");
        assert!(
            started.elapsed() < Duration::from_secs(6),
            "the deadline moved to {:?}",
            started.elapsed()
        );
    }

    /// A fresh daemon was started by a client that is still connecting. It
    /// must not exit before that client attaches, whatever the idle delay is.
    #[tokio::test(start_paused = true)]
    async fn a_fresh_daemon_outlives_its_startup_grace() {
        let sessions = Arc::new(Sessions::new());
        let started = tokio::time::Instant::now();

        tokio::time::timeout(
            STARTUP_GRACE + Duration::from_mins(1),
            sessions.wait_idle_for(Duration::ZERO),
        )
        .await
        .expect("a daemon nothing ever used still exits");

        assert_eq!(
            started.elapsed(),
            STARTUP_GRACE,
            "an idle delay of zero must not drain a daemon before its client attaches"
        );
    }

    /// The grace covers the start only. Once a session has been served, the
    /// configured idle delay decides.
    #[tokio::test(start_paused = true)]
    async fn the_configured_idle_delay_applies_after_the_first_session() {
        let sessions = Arc::new(Sessions::new());
        drop(Sessions::attach(sessions.clone(), 1));
        let started = tokio::time::Instant::now();

        tokio::time::timeout(
            STARTUP_GRACE + Duration::from_mins(1),
            sessions.wait_idle_for(Duration::ZERO),
        )
        .await
        .expect("the last session ended");

        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    /// `EMFILE` and its neighbors are transient. The wait grows to a bound, so
    /// a repeating failure costs neither a worker nor every session.
    #[test]
    fn the_accept_backoff_doubles_up_to_its_bound() {
        let mut backoff = FIRST_ACCEPT_BACKOFF;
        let mut waits = vec![backoff];
        for _ in 0..6 {
            backoff = next_accept_backoff(backoff);
            waits.push(backoff);
        }

        assert_eq!(
            waits,
            vec![
                Duration::from_millis(100),
                Duration::from_millis(200),
                Duration::from_millis(400),
                Duration::from_millis(800),
                Duration::from_millis(1600),
                LAST_ACCEPT_BACKOFF,
                LAST_ACCEPT_BACKOFF,
            ]
        );
    }

    /// A connection that is attaching right when the deadline passes must not
    /// be cut off.
    #[tokio::test(start_paused = true)]
    async fn an_arriving_connection_defers_the_idle_exit() {
        let sessions = Arc::new(Sessions::new());
        let connection = Sessions::connect(sessions.clone());

        assert!(
            tokio::time::timeout(
                Duration::from_mins(1),
                sessions.wait_idle_for(Duration::from_secs(1))
            )
            .await
            .is_err(),
            "a connection in its handshake must defer the exit"
        );

        drop(connection);
        tokio::time::timeout(
            Duration::from_mins(1),
            sessions.wait_idle_for(Duration::from_secs(1)),
        )
        .await
        .expect("the exit follows once the connection is gone");
    }
}
