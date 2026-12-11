//! `semctl doctor` — what each agent host gets from this installation.
//!
//! For every host the report shows the integration state, the tool profile
//! that `semctl mcp` selects for that host's MCP client, the source of that
//! choice, and the number of tools the host lists. The selection uses the same
//! resolver as the MCP server, with the `[mcp]` table of `config.toml` and no
//! command-line flags, because the installed integrations start `semctl mcp`
//! without flags.

use std::fmt::Write;

use anyhow::Result;

use super::install::{self, HostStatus};
use crate::mcp::profile::{McpToolFlags, ToolSelection};
use crate::session::CredentialSource;

/// One row of the report.
struct HostRow {
    label: &'static str,
    state: String,
    selection: ToolSelection,
}

pub fn run() -> Result<()> {
    let config = crate::config::load()?;
    let login = match crate::auth::load_tokens(&CredentialSource::Stored) {
        Ok(Some(_)) => "logged in".to_string(),
        Ok(None) => "not logged in — run `semctl auth login`".to_string(),
        Err(error) => format!("credentials unreadable — {error:#}"),
    };
    let flags = McpToolFlags::default();
    let rows: Vec<HostRow> = install::hosts()
        .iter()
        .map(|host| HostRow {
            label: host.label(),
            state: match host.status() {
                Ok(HostStatus::Installed) => "installed".into(),
                Ok(HostStatus::NotInstalled) => "not installed".into(),
                Ok(HostStatus::Unavailable(reason)) => format!("unavailable ({reason})"),
                Err(error) => format!("unknown ({error:#})"),
            },
            selection: ToolSelection::resolve(&config.mcp, &flags, host.client()),
        })
        .collect();
    print!(
        "semctl {}\nserver: {}\nlogin: {login}\n\n{}",
        env!("CARGO_PKG_VERSION"),
        config.server_url(None),
        render(&rows)
    );
    Ok(())
}

fn render(rows: &[HostRow]) -> String {
    let mut out = String::from("| Host | Integration | Profile | Tools | Profile source |\n");
    out.push_str("| --- | --- | --- | --- | --- |\n");
    for row in rows {
        writeln!(
            out,
            "| {} | {} | {} | {} | {} |",
            row.label,
            row.state,
            row.selection.profile,
            row.selection.len(),
            row.selection.source
        )
        .expect("writing to a String cannot fail");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{HostRow, render};
    use crate::config::{McpToolConfig, ToolFilter};
    use crate::mcp::profile::{McpClient, McpToolFlags, ToolSelection};

    #[test]
    fn each_host_row_names_its_profile_and_tool_count() {
        let flags = McpToolFlags::default();
        let config = McpToolConfig {
            profile: None,
            tools: Some(ToolFilter {
                allow: vec!["reaches".into()],
                deny: Vec::new(),
            }),
        };
        let core = ToolSelection::resolve(&config, &flags, McpClient::Codex);
        let standard = ToolSelection::resolve(&config, &flags, McpClient::ClaudeCode);
        let rows = [
            HostRow {
                label: "Codex CLI",
                state: "installed".into(),
                selection: core.clone(),
            },
            HostRow {
                label: "Claude Code",
                state: "not installed".into(),
                selection: standard.clone(),
            },
        ];
        let report = render(&rows);
        assert!(
            report.contains(&format!(
                "| Codex CLI | installed | core | {} |",
                core.len()
            )),
            "{report}"
        );
        assert!(
            report.contains(&format!(
                "| Claude Code | not installed | standard | {} |",
                standard.len()
            )),
            "{report}"
        );
        assert!(standard.len() > core.len());
    }
}
