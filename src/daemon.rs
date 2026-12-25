//! The shared local daemon: one process that serves every MCP session and
//! `semctl code` invocation of one operating-system user and one configuration
//! directory.
//!
//! Three roles share this binary, and [`run_role`] picks one before any Tokio
//! runtime exists. That order matters: the client role must not pay for a
//! runtime it does not use, and the daemon role needs a bounded one.
//!
//! | Role | Entry | Runtime |
//! | --- | --- | --- |
//! | Client ([`client`]) | `semctl mcp` or `semctl code` with a daemon mode | One current thread |
//! | Daemon ([`serve`]) | `semctl daemon run` | Multi-thread, bounded worker count |
//! | Standalone | everything else, and the client's fallback | Multi-thread, the default settings |
//!
//! The other child modules are the session path ([`session`]), the one-shot
//! `code` RPC ([`code`]), the daemon spawn ([`spawn`]), the status shape
//! ([`status`]), and the two control commands ([`control`]).
//!
//! The daemon never reads its own environment or working directory for a
//! per-session value. Everything a session needs arrives in its request body
//! (see [`crate::session::SessionContext::from_handshake`]).

mod client;
mod code;
pub(crate) mod control;
pub(crate) mod serve;
mod session;
mod spawn;
mod status;

use anyhow::{Context, Result};
use tracing::warn;

use crate::cli::{Cli, Command};
use crate::commands::code::{read_program_source, run_with_source};
use crate::commands::daemon::DaemonCommand;

use client::{ClientOutcome, CodeClientOutcome, DaemonMode};

/// The version this build speaks, in the handshake and in the status line.
///
/// The endpoint identity already includes it, so a client of another version
/// reaches another endpoint. The attach check is the second line of defense,
/// for a client that reaches this endpoint some other way.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Which role this invocation takes.
enum Role {
    /// Serve the local endpoint, started by a client or by hand.
    Daemon(serve::Launch),
    /// Attach an MCP session to the daemon, with this mode's failure policy.
    Client(DaemonMode),
    /// Run a one-shot `code` request through the daemon, with this mode's
    /// failure policy.
    CodeClient(DaemonMode),
    /// Run the command in this process, as every earlier version did.
    Standalone,
}

/// Choose the role, reading the daemon mode at most once.
fn select(command: &Command) -> Role {
    match command {
        Command::Daemon(DaemonCommand::Run { require_detached }) => {
            Role::Daemon(serve::Launch::from_require_detached(*require_detached))
        }
        Command::Mcp => match DaemonMode::from_environment() {
            DaemonMode::Off => Role::Standalone,
            mode => Role::Client(mode),
        },
        Command::Code(_) => match DaemonMode::from_environment() {
            DaemonMode::Off => Role::Standalone,
            mode => Role::CodeClient(mode),
        },
        _ => Role::Standalone,
    }
}

/// Run the role this invocation asks for.
///
/// This is everything `main` does after it parses the command line and
/// installs the log subscriber.
pub(crate) fn run_role(cli: Cli) -> Result<()> {
    match select(&cli.command) {
        Role::Daemon(launch) => serve::run(launch),
        Role::Client(mode) => match client::run_client_role(&cli, mode) {
            ClientOutcome::Exited(0) => Ok(()),
            // The pump is finished and the runtime is already shut down in
            // the background. Nothing is left to unwind, and the host needs
            // this exact status.
            ClientOutcome::Exited(code) => std::process::exit(code),
            ClientOutcome::FallBack(reason) => {
                // One warning, then serve the session here. The host gets a
                // working session either way, which is what `auto` promises.
                warn!(
                    %reason,
                    "the shared daemon is unavailable; serving this session in this process"
                );
                standalone(cli)
            }
        },
        Role::CodeClient(mode) => run_code_client(cli, mode),
        Role::Standalone => standalone(cli),
    }
}

/// Read the program source before any daemon spawn, send `Request::Code` to
/// the shared daemon, and fall back to standalone execution when `auto` cannot
/// reach a daemon.
fn run_code_client(cli: Cli, mode: DaemonMode) -> Result<()> {
    let (budget, json, fixture, simulate_rtt_ms, raw_js) = match &cli.command {
        Command::Code(args) => (
            args.budget,
            args.json,
            args.fixture.clone(),
            args.simulate_rtt_ms,
            args.js.as_str(),
        ),
        _ => return standalone(cli),
    };
    // Read stdin before `spawn_daemon`, which shields standard handles on
    // Windows, and before any fallback can retry in-process.
    let js = read_program_source(raw_js)?;
    match client::run_code_role(&cli, &js, budget, json, mode) {
        CodeClientOutcome::Handled(result) => result,
        CodeClientOutcome::FallBack(reason) => {
            warn!(
                %reason,
                "the shared daemon is unavailable; running `semctl code` in this process"
            );
            standalone_code(&cli, js, budget, json, fixture.as_deref(), simulate_rtt_ms)
        }
    }
}

/// Run `semctl code` in this process with an already-read program source.
fn standalone_code(
    cli: &Cli,
    js: String,
    budget: Option<u32>,
    json: bool,
    fixture: Option<&std::path::Path>,
    simulate_rtt_ms: u64,
) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("build the runtime")?;
    runtime
        .block_on(run_with_source(
            js,
            budget,
            json,
            fixture,
            simulate_rtt_ms,
            cli,
        ))
        .map_err(crate::client::with_next_step)
}

/// Run the command in this process.
///
/// The runtime is the one every earlier version of `semctl` used, so a
/// standalone invocation behaves exactly as it did before the daemon existed.
fn standalone(cli: Cli) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("build the runtime")?;
    runtime.block_on(cli.run())
}
