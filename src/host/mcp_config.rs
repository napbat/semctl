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
#[derive(Debug, Clone, Copy)]
pub(crate) struct ConfigShape {
    /// The top-level key that holds the server entries.
    pub(super) key: &'static str,
    /// The server entry.
    pub(super) entry: fn() -> Value,
    pub(super) syntax: Syntax,
    /// The value of a top-level `$schema` key.
    pub(super) schema: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Syntax {
    Json,
    Toml,
}

impl ConfigShape {
    /// `{"mcpServers": {"semctx": {"type": "stdio", "command", "args"}}}`: the
    /// form that most hosts read.
    pub(crate) const MCP_SERVERS: Self = Self {
        key: "mcpServers",
        entry: || json!({"type": "stdio", "command": "semctl", "args": ["mcp"]}),
        syntax: Syntax::Json,
        schema: None,
    };

    /// The configuration text that holds only the semctl entry.
    pub(crate) fn snippet(self) -> String {
        if self.syntax == Syntax::Toml {
            return format!(
                "[{}.{SERVER_NAME}]\ncommand = \"semctl\"\nargs = [\"mcp\"]\n",
                self.key
            );
        }
        let mut servers = Map::new();
        servers.insert(SERVER_NAME.into(), (self.entry)());
        let mut root = Map::new();
        if let Some(schema) = self.schema {
            root.insert("$schema".into(), schema.into());
        }
        root.insert(self.key.into(), Value::Object(servers));
        let mut text = serde_json::to_string_pretty(&Value::Object(root))
            .expect("a JSON value of strings, arrays, and objects always serializes");
        text.push('\n');
        text
    }
}
