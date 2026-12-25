//! `semctl doctor` — what each agent host gets from this installation.
//!
//! For every host the report shows the integration state and the number of MCP
//! tools that `semctl mcp` serves.

use std::fmt::Write;

use anyhow::Result;

use crate::host::{HostStatus, integrations};
use crate::mcp::registry::TOOLS;
use crate::session::CredentialSource;

/// One row of the report.
struct HostRow {
    label: &'static str,
    state: String,
    tools: usize,
}

pub fn run() -> Result<()> {
    let config = crate::config::load()?;
    let login = match crate::auth::load_tokens(&CredentialSource::Stored) {
        Ok(Some(_)) => "logged in".to_string(),
        Ok(None) => "not logged in — run `semctl auth login`".to_string(),
        Err(error) => format!("credentials unreadable — {error:#}"),
    };
    let rows: Vec<HostRow> = integrations()
        .iter()
        .map(|host| HostRow {
            label: host.label(),
            state: match host.status() {
                Ok(HostStatus::Installed) => "installed".into(),
                Ok(HostStatus::NotInstalled) => "not installed".into(),
                Ok(HostStatus::Unavailable(reason)) => format!("unavailable ({reason})"),
                Err(error) => format!("unknown ({error:#})"),
            },
            tools: TOOLS.len(),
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
    let mut out = String::from("| Host | Integration | Tools |\n");
    out.push_str("| --- | --- | --- |\n");
    for row in rows {
        writeln!(out, "| {} | {} | {} |", row.label, row.state, row.tools)
            .expect("writing to a String cannot fail");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{HostRow, render};

    #[test]
    fn each_host_row_names_its_state_and_tool_count() {
        let rows = [
            HostRow {
                label: "First host",
                state: "installed".into(),
                tools: 2,
            },
            HostRow {
                label: "Second host",
                state: "not installed".into(),
                tools: 2,
            },
        ];
        let report = render(&rows);
        assert!(
            report.contains("| First host | installed | 2 |"),
            "{report}"
        );
        assert!(
            report.contains("| Second host | not installed | 2 |"),
            "{report}"
        );
    }
}
