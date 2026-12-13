//! Command-line surface: the top-level [`Cli`] parser and its [`Command`] enum.
//! Global flags (server URL, tenant, codebase) live on the root and are read by
//! every subcommand; [`Cli::run`] dispatches each command to the matching module
//! under [`crate::commands`].

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use crate::commands;

pub(crate) mod values;

/// Top-level CLI. Subcommands live in [`crate::commands`]; flags shared
/// by every subcommand (server URL, active tenant override) hang off the
/// root struct so users can set them once per invocation.
#[derive(Debug, Parser)]
#[command(
    name = "semctl",
    version,
    about = "Semantic code search — command-line client",
    long_about = None,
)]
pub struct Cli {
    /// Override the configured server base URL for this invocation.
    /// e.g. `--server http://localhost:5200`. Falls back to the
    /// `SEMCTX_SERVER` environment variable, then the value in
    /// ~/.config/semctl/config.toml.
    #[arg(long, env = "SEMCTX_SERVER", global = true, value_parser = values::server)]
    pub server: Option<String>,

    /// Override the active tenant for this invocation. Sent as the
    /// `X-Tenant-Id` header. Either the tenant slug or its Guid is
    /// accepted (the server resolves either).
    #[arg(long, env = "SEMCTX_TENANT", global = true, value_parser = values::tenant)]
    pub tenant: Option<String>,

    /// The codebase the code/graph tools operate on: a codebase id, or the
    /// path of an indexed local directory (such as `.`). Optional — commands
    /// otherwise resolve the codebase from the working directory recorded by
    /// `semctl index`. Set this (or `SEMCTX_CODEBASE`) to override that.
    #[arg(long, env = "SEMCTX_CODEBASE", global = true, value_parser = values::codebase)]
    pub codebase: Option<String>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Account & session: `login`, `logout`, `whoami`, `tenants`.
    #[command(subcommand)]
    Auth(commands::auth::AuthCommand),

    /// Cross-domain semantic search.
    Search(commands::search::SearchArgs),

    /// Register the folder as a local codebase (if needed) and sync its files to
    /// the server for indexing. Run it in a project directory; the codebase is
    /// created as a local working copy and cached so `semctl mcp` resolves it.
    Index(commands::index::IndexArgs),

    /// Exact code intelligence for the current codebase — definitions,
    /// references, callers, implementations, call/value-flow paths, and the
    /// resolution layer (imports / symbol-edges / external-links).
    Graph(commands::graph::GraphArgs),

    /// Grammar-native symbolic edit planning plus verified local apply/undo.
    #[command(subcommand)]
    Edit(commands::edit::EditCommand),

    /// The codebase's file catalog — the directory `tree`, or a filtered `list`.
    #[command(subcommand)]
    Files(commands::files::FilesCommand),

    /// Read-only introspection: the detected `projects` graph, and the `domains`
    /// the server has registered.
    #[command(subcommand)]
    Inspect(commands::inspect::InspectCommand),

    /// Wire semctl into your AI coding tools (Claude Code, Codex CLI, Oh My Pi,
    /// Cursor, VS Code, `OpenCode`, GitHub Copilot CLI). Interactive by default —
    /// the checklist shows the current wiring; check a tool to install it,
    /// uncheck to remove it. Scriptable: `semctl install claude` adds Claude
    /// Code and leaves the other tools as they are; `--only` also removes the
    /// tools not named; `--all` or `--none` sets every tool.
    #[command(alias = "setup")]
    Install(commands::install::InstallArgs),

    /// Agent host helpers: `print-config <host>` prints the MCP server entry for
    /// any MCP host.
    #[command(subcommand)]
    Agents(commands::agents::AgentsCommand),

    /// Check this installation: the login, and for each agent host its
    /// integration state, tool profile, and tool count.
    Doctor,

    /// The agent-context block of AGENTS.md or CLAUDE.md: `write` renders it
    /// from the index.
    #[command(subcommand)]
    Context(commands::context::ContextCommand),

    /// Update the `semctl` binary and refresh each installed agent integration.
    /// Cross-platform (Windows / macOS / Linux). This does not add or remove an
    /// integration; use `semctl install` to change the selected tools.
    #[command(aliases = ["self-update", "update"])]
    Upgrade,

    /// Remove semctl: unwire it from your AI tools, take it off PATH, and delete
    /// the installed binary. Add `--purge` to also delete config + credentials.
    Uninstall(commands::install::UninstallArgs),

    /// Run as an MCP stdio server — exposes the code-retrieval tools to an
    /// editor / agent (Claude Code, etc.). Launched by the host, not run
    /// interactively; reads auth from the credentials file (`semctl auth login`
    /// first). Speaks JSON-RPC over stdin/stdout — don't redirect them. The
    /// tool set follows the client unless `--profile`, `--tools`, or the
    /// `[mcp]` table of config.toml selects one.
    Mcp(crate::mcp::profile::McpToolFlags),

    /// The shared local daemon: `status`, `stop`. One daemon serves every
    /// `semctl mcp` session of this user and configuration directory.
    #[command(subcommand)]
    Daemon(commands::daemon::DaemonCommand),

    /// Claude Code / Codex hook and OMP extension entry point: reads a hook event
    /// as JSON on stdin and emits prompt/session context when the repo is indexed.
    /// Invoked by the packaged integration, not run by hand. `semctl hook stats`
    /// summarizes a `SEMCTX_HOOK_TRACE` file.
    #[command(hide = true)]
    Hook(commands::hook::HookArgs),
}

impl Cli {
    pub async fn run(mut self) -> Result<()> {
        // Take the subcommand out so the remaining `Cli` (which carries
        // the global flags every subcommand reads) can be borrowed
        // immutably alongside the moved subcommand args.
        let command = std::mem::replace(&mut self.command, Command::Upgrade);

        let result = match command {
            Command::Auth(cmd) => commands::auth::run(cmd, &self).await,
            Command::Search(args) => commands::search::run(args, &self).await,
            Command::Index(args) => commands::index::run(args, &self).await,
            Command::Graph(cmd) => commands::graph::run(cmd, &self).await,
            Command::Edit(cmd) => commands::edit::run(cmd, &self).await,
            Command::Files(cmd) => commands::files::run(cmd, &self).await,
            Command::Inspect(cmd) => commands::inspect::run(cmd, &self).await,
            Command::Install(args) => {
                tokio::task::spawn_blocking(move || commands::install::run(&args))
                    .await
                    .context("installation task failed")?
            }
            Command::Agents(cmd) => commands::agents::run(&cmd),
            Command::Doctor => tokio::task::spawn_blocking(commands::doctor::run)
                .await
                .context("doctor task failed")?,
            Command::Context(cmd) => commands::context::run(cmd, &self).await,
            Command::Upgrade => commands::upgrade::run(&self).await,
            Command::Uninstall(args) => {
                tokio::task::spawn_blocking(move || commands::install::run_uninstall(&args))
                    .await
                    .context("uninstallation task failed")?;
                Ok(())
            }
            Command::Mcp(flags) => crate::mcp::run(&self, flags).await,
            Command::Daemon(cmd) => commands::daemon::run(cmd).await,
            Command::Hook(args) => commands::hook::run(args, &self).await,
        };
        result.map_err(crate::client::with_next_step)
    }
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};

    use super::{Cli, Command};

    /// Every subcommand, flag, and positional argument that a person can type
    /// has help text, so `--help` explains each one. Hidden items are for
    /// hosts and scripts, and need none.
    #[test]
    fn every_visible_command_and_argument_has_help_text() {
        fn walk(command: &clap::Command, path: &str, missing: &mut Vec<String>) {
            for argument in command.get_arguments() {
                let id = argument.get_id().as_str();
                if argument.is_hide_set() || id == "help" || id == "version" {
                    continue;
                }
                if argument.get_help().is_none() && argument.get_long_help().is_none() {
                    missing.push(format!("{path} {id}"));
                }
            }
            for sub in command.get_subcommands() {
                if sub.is_hide_set() || sub.get_name() == "help" {
                    continue;
                }
                let sub_path = format!("{path} {}", sub.get_name());
                if sub.get_about().is_none() && sub.get_long_about().is_none() {
                    missing.push(sub_path.clone());
                }
                walk(sub, &sub_path, missing);
            }
        }

        let mut missing = Vec::new();
        walk(&Cli::command(), "semctl", &mut missing);
        assert!(missing.is_empty(), "no help text:\n{}", missing.join("\n"));
    }

    #[test]
    fn update_and_self_update_run_the_upgrade_command() {
        for name in ["upgrade", "update", "self-update"] {
            let cli = Cli::try_parse_from(["semctl", name])
                .unwrap_or_else(|error| panic!("`semctl {name}` must parse: {error}"));
            assert!(
                matches!(cli.command, Command::Upgrade),
                "`semctl {name}` must run the upgrade command"
            );
        }
    }
}
