//! `semctl agents` — helpers for agent hosts.
//!
//! `print-config <host>` prints the MCP server entry that starts `semctl mcp`,
//! in the format of the host. `generic` prints the `mcpServers` form that most
//! MCP hosts read. The entry is the one that `semctl install` writes, so a
//! host without an install driver gets the same server.

use anyhow::{Result, bail};
use clap::Subcommand;

use super::install::{self, Host, mcp_config::ConfigShape};

#[derive(Debug, Subcommand)]
pub enum AgentsCommand {
    /// Print the MCP server entry for a host: claude, codex, omp, cursor,
    /// vscode, opencode, copilot, or generic for any other MCP host. The entry
    /// goes to stdout; where to put it goes to stderr.
    PrintConfig {
        /// Host id.
        host: String,
    },
}

/// The id that prints the common `mcpServers` form.
const GENERIC: &str = "generic";

pub fn run(command: &AgentsCommand) -> Result<()> {
    match command {
        AgentsCommand::PrintConfig { host } => {
            let hosts = install::hosts();
            let (snippet, location) = print_config(&hosts, host)?;
            crate::term::print_hint(&format!("Add this to {location}:"));
            print!("{snippet}");
            Ok(())
        }
    }
}

/// The entry for the host `id`, and where the host reads it.
fn print_config(hosts: &[Box<dyn Host>], id: &str) -> Result<(String, String)> {
    let id = id.trim().to_ascii_lowercase();
    if id == GENERIC {
        return Ok((
            ConfigShape::McpServers.snippet(),
            "the MCP server configuration of the host (the `mcpServers` object)".into(),
        ));
    }
    let Some(host) = hosts.iter().find(|host| host.id() == id) else {
        let known: Vec<&str> = hosts.iter().map(|host| host.id()).collect();
        bail!(
            "unknown host {id:?} (known: {}, {GENERIC})",
            known.join(", ")
        )
    };
    Ok((host.config_shape().snippet(), host.config_location()))
}

#[cfg(test)]
mod tests {
    use super::{GENERIC, print_config};
    use crate::commands::install;

    #[test]
    fn every_host_prints_an_entry_that_starts_semctl_mcp() {
        let hosts = install::hosts();
        let mut ids: Vec<&str> = hosts.iter().map(|host| host.id()).collect();
        ids.push(GENERIC);
        for id in ids {
            let (snippet, location) = print_config(&hosts, id).expect(id);
            assert!(!location.is_empty(), "{id}");
            assert!(snippet.contains("semctl"), "{id}: {snippet}");
            assert!(
                snippet.contains("\"mcp\"") || snippet.contains("[\"mcp\"]"),
                "{id}: {snippet}"
            );
            if id == "codex" {
                toml::from_str::<toml::Value>(&snippet).expect("codex prints TOML");
            } else {
                serde_json::from_str::<serde_json::Value>(&snippet).expect("hosts print JSON");
            }
        }
    }

    #[test]
    fn each_host_prints_its_own_key() {
        let hosts = install::hosts();
        let key = |id: &str| print_config(&hosts, id).unwrap().0;
        assert!(key("vscode").contains("\"servers\""));
        assert!(key("opencode").contains("\"mcp\": {"));
        assert!(key("copilot").contains("\"tools\""));
        assert!(key("cursor").contains("\"mcpServers\""));
        assert!(key("codex").starts_with("[mcp_servers.semctx]"));
    }

    #[test]
    fn an_unknown_host_names_the_known_ids() {
        let error = print_config(&install::hosts(), "emacs")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("cursor") && error.contains(GENERIC),
            "{error}"
        );
    }
}
