//! The coding agents that semctl integrates with. Only this module names one.
//!
//! The rest of semctl asks what a host can do, never which host it is. Each
//! child module describes one host as a [`Host`]: how its MCP sessions show the
//! tools, how its lifecycle hooks identify themselves, and how `semctl install`
//! wires it. Rule 7 of `scripts/check_policy.py` keeps host names out of the
//! other modules.
//!
//! To add a host, add one child module with its [`Host`], and put it in
//! [`HOSTS`]. A host that semctl does not know works without that: its MCP
//! sessions get [`Presentation::UNKNOWN`], and its adapter states the facts of a
//! lifecycle event in the payload (see [`lifecycle`]).
//!
//! semctl supports the current release of each host. It keeps no code for an
//! older one.

use anyhow::Result;

use crate::commands::hook::event::HookProtocol;
use crate::mcp::presentation::Presentation;

mod agy;
mod claude;
mod codex;
mod config_file;
mod copilot;
mod cursor;
pub(crate) mod lifecycle;
pub(crate) mod mcp_config;
mod omp;
mod opencode;
mod plugin_cli;
mod vscode;

use mcp_config::ConfigShape;

/// The repository that holds the plugin marketplace of semctl.
const MARKETPLACE_SLUG: &str = "napbat/semctl";
/// The name that the marketplace gives itself.
const MARKETPLACE_NAME: &str = "semctx";
/// The plugin, as `<plugin>@<marketplace>`.
const PLUGIN: &str = "semctx@semctx";

/// Every host that semctl knows, in the order that `semctl install` shows them.
/// A name can match more than one host. The first match wins.
pub(crate) static HOSTS: [&Host; 8] = [
    &claude::HOST,
    &codex::HOST,
    &omp::HOST,
    &agy::HOST,
    &cursor::HOST,
    &vscode::HOST,
    &opencode::HOST,
    &copilot::HOST,
];

/// One host, as facts.
#[derive(Debug)]
pub(crate) struct Host {
    /// The stable id that a person types and that an adapter sends.
    pub(crate) id: &'static str,
    /// Whether a lower-case `clientInfo` name of `initialize` is this host's.
    is_client: fn(&str) -> bool,
    /// How an MCP session of this host shows the tools.
    pub(crate) presentation: Presentation,
    /// What the host puts before the name of a semctx tool, when the packaged
    /// integration mounts the server. Empty when the name stays bare.
    tool_prefix: &'static str,
    /// How the environment of a hook process identifies this host. `None` for a
    /// host that runs no hooks of semctl, or that names itself in the payload.
    hook_environment: Option<HookEnvironment>,
    /// The stdout JSON envelope that the host's hook runner accepts.
    hook_protocol: HookProtocol,
    /// The driver that wires semctl into this host.
    integration: fn() -> Box<dyn Integration>,
}

/// The environment variables of the hook processes of one host.
#[derive(Debug, Clone, Copy)]
struct HookEnvironment {
    /// A variable that the host sets.
    set: &'static str,
    /// A variable that the host does not set, when another host also sets `set`.
    unset: Option<&'static str>,
}

/// How semctl wires itself into one host. Every method takes `&self`, so the
/// set of hosts is object-safe.
pub(crate) trait Integration {
    fn host(&self) -> &'static Host;

    /// Stable machine id, also the positional argument that a person types.
    fn id(&self) -> &'static str {
        self.host().id
    }

    /// Human label for the checklist.
    fn label(&self) -> &'static str {
        self.host().presentation.host
    }

    /// The format of the host's MCP server configuration.
    fn config_shape(&self) -> ConfigShape;

    /// Where the host reads the MCP server configuration, for a person.
    fn config_location(&self) -> String;

    /// Current wiring state. `Unavailable` means that semctl cannot manage the
    /// host on this machine, for example because the CLI of the host is not
    /// installed.
    fn status(&self) -> Result<HostStatus>;

    /// Wire semctl in. The call must be idempotent.
    fn install(&self) -> Result<()>;

    /// Bring an installed integration up to date. Reconcile calls this on every
    /// run for an installed host, so it must be idempotent. The default fits a
    /// host for which "installed" implies "current".
    fn update(&self) -> Result<()> {
        Ok(())
    }

    /// Remove semctl's wiring. Called only when the host reports `Installed`.
    fn uninstall(&self) -> Result<()>;

    /// Manual steps to copy, for a host that is `Unavailable`.
    fn manual_install_hint(&self) -> Option<String> {
        None
    }
}

/// Whether semctl is wired into a host.
#[derive(Debug, Clone)]
pub(crate) enum HostStatus {
    Installed,
    NotInstalled,
    /// semctl cannot manage the host here. The text is a one-line reason.
    Unavailable(String),
}

/// The driver of every host, in the order of [`HOSTS`].
pub(crate) fn integrations() -> Vec<Box<dyn Integration>> {
    HOSTS.iter().map(|host| (host.integration)()).collect()
}

/// The ids of every host, for help text.
pub(crate) fn ids() -> String {
    HOSTS.map(|host| host.id).join(", ")
}

/// How the client that calls itself `client_name` in `initialize` shows the
/// tools.
pub(crate) fn presentation_of(client_name: &str) -> Presentation {
    let name = client_name.trim().to_ascii_lowercase();
    HOSTS
        .iter()
        .find(|host| (host.is_client)(&name))
        .map_or(Presentation::UNKNOWN, |host| host.presentation)
}

/// The client name of a host with the fact `wanted`, for a test of that fact.
#[cfg(test)]
pub(crate) fn client_with(wanted: fn(&Presentation) -> bool) -> &'static str {
    let host = HOSTS.iter().find(|host| wanted(&host.presentation));
    host.expect("a host with the fact").id
}

#[cfg(test)]
mod tests;
