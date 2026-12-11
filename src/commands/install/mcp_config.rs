//! The MCP server entry that each host configuration holds.
//!
//! One entry starts `semctl mcp` over stdio. Hosts differ only in the key that
//! holds their servers and in the fields of one entry. `semctl agents
//! print-config` prints these entries, and the config-file host drivers write
//! the same values, so the printed text and the installed file never differ.

use serde_json::{Map, Value, json};

/// The name of the server entry in every host configuration.
pub(crate) const SERVER_NAME: &str = "semctx";

/// The configuration format of one host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfigShape {
    /// `{"mcpServers": {"semctx": {"type": "stdio", "command", "args"}}}`:
    /// Claude Code, Cursor, Oh My Pi, and most other hosts.
    McpServers,
    /// `{"servers": {"semctx": {"type": "stdio", "command", "args"}}}`: VS Code.
    VsCode,
    /// `{"mcp": {"semctx": {"type": "local", "command": [..], "enabled"}}}`:
    /// `OpenCode`.
    OpenCode,
    /// `{"mcpServers": {"semctx": {"type": "local", "command", "args",
    /// "tools"}}}`: GitHub Copilot CLI.
    CopilotCli,
    /// `[mcp_servers.semctx]` in `config.toml`: Codex CLI.
    CodexToml,
}

impl ConfigShape {
    /// The top-level key that holds the server entries of a JSON shape.
    pub(crate) fn container_key(self) -> &'static str {
        match self {
            Self::McpServers | Self::CopilotCli => "mcpServers",
            Self::VsCode => "servers",
            Self::OpenCode => "mcp",
            Self::CodexToml => "mcp_servers",
        }
    }

    /// The server entry.
    pub(crate) fn entry(self) -> Value {
        match self {
            Self::McpServers | Self::VsCode | Self::CodexToml => json!({
                "type": "stdio",
                "command": "semctl",
                "args": ["mcp"],
            }),
            Self::OpenCode => json!({
                "type": "local",
                "command": ["semctl", "mcp"],
                "enabled": true,
            }),
            Self::CopilotCli => json!({
                "type": "local",
                "command": "semctl",
                "args": ["mcp"],
                "tools": ["*"],
            }),
        }
    }

    /// The configuration text that holds only the semctl entry.
    pub(crate) fn snippet(self) -> String {
        if self == Self::CodexToml {
            return format!(
                "[{}.{SERVER_NAME}]\ncommand = \"semctl\"\nargs = [\"mcp\"]\n",
                self.container_key()
            );
        }
        let mut servers = Map::new();
        servers.insert(SERVER_NAME.into(), self.entry());
        let mut root = Map::new();
        if self == Self::OpenCode {
            root.insert("$schema".into(), json!("https://opencode.ai/config.json"));
        }
        root.insert(self.container_key().into(), Value::Object(servers));
        let mut text = serde_json::to_string_pretty(&Value::Object(root))
            .expect("a JSON value of strings, arrays, and objects always serializes");
        text.push('\n');
        text
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::{ConfigShape, SERVER_NAME};

    fn parsed(shape: ConfigShape) -> Value {
        serde_json::from_str(&shape.snippet()).expect("a JSON snippet parses")
    }

    #[test]
    fn every_json_snippet_starts_semctl_mcp_over_stdio_under_the_host_key() {
        let claude = parsed(ConfigShape::McpServers);
        assert_eq!(claude["mcpServers"][SERVER_NAME]["command"], "semctl");
        assert_eq!(claude["mcpServers"][SERVER_NAME]["args"][0], "mcp");

        let vscode = parsed(ConfigShape::VsCode);
        assert_eq!(vscode["servers"][SERVER_NAME]["type"], "stdio");

        let opencode = parsed(ConfigShape::OpenCode);
        assert_eq!(
            opencode["mcp"][SERVER_NAME]["command"],
            serde_json::json!(["semctl", "mcp"])
        );
        assert_eq!(opencode["mcp"][SERVER_NAME]["enabled"], true);

        let copilot = parsed(ConfigShape::CopilotCli);
        assert_eq!(copilot["mcpServers"][SERVER_NAME]["type"], "local");
        assert_eq!(copilot["mcpServers"][SERVER_NAME]["tools"][0], "*");
    }

    #[test]
    fn the_codex_snippet_is_a_toml_server_table() {
        let snippet = ConfigShape::CodexToml.snippet();
        let table: toml::Value = toml::from_str(&snippet).expect("the snippet is TOML");
        assert_eq!(
            table["mcp_servers"][SERVER_NAME]["command"].as_str(),
            Some("semctl")
        );
        assert_eq!(
            table["mcp_servers"][SERVER_NAME]["args"][0].as_str(),
            Some("mcp")
        );
    }
}
