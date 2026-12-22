//! `semctl agents` — helpers for agent hosts.
//!
//! `print-config <host>` prints the MCP server entry that starts `semctl mcp`,
//! in the format of the host. `generic` prints the `mcpServers` form that most
//! MCP hosts read. The entry is the one that `semctl install` writes, so a
//! host without an install driver gets the same server.

use anyhow::{Result, bail};
use clap::Subcommand;

use crate::host::mcp_config::ConfigShape;
use crate::host::{Integration, integrations};

#[derive(Debug, Subcommand)]
pub enum AgentsCommand {
    /// Print the MCP server entry for a host. The entry goes to stdout; where
    /// to put it goes to stderr.
    PrintConfig {
        #[arg(help = host_help())]
        host: String,
    },
}

/// The id that prints the common `mcpServers` form.
const GENERIC: &str = "generic";

fn host_help() -> String {
    format!(
        "Host id: {}, or {GENERIC} for any other MCP host",
        crate::host::ids()
    )
}

pub fn run(command: &AgentsCommand) -> Result<()> {
    match command {
        AgentsCommand::PrintConfig { host } => {
            let (snippet, location) = print_config(&integrations(), host)?;
            crate::term::print_hint(&format!("Add this to {location}:"));
            print!("{snippet}");
            Ok(())
        }
    }
}

/// The entry for the host `id`, and where the host reads it.
fn print_config(hosts: &[Box<dyn Integration>], id: &str) -> Result<(String, String)> {
    let id = id.trim().to_ascii_lowercase();
    if id == GENERIC {
        return Ok((
            ConfigShape::MCP_SERVERS.snippet(),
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
    use crate::host::integrations;

    #[test]
    fn every_host_prints_an_entry_that_starts_semctl_mcp() {
        let hosts = integrations();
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
        }
    }

    #[test]
    fn an_unknown_host_names_the_known_ids() {
        let error = print_config(&integrations(), "emacs")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("cursor") && error.contains(GENERIC),
            "{error}"
        );
    }
}
