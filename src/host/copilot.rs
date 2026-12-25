//! GitHub Copilot CLI reads `~/.copilot/mcp-config.json`, or the same file under
//! `XDG_CONFIG_HOME` when that is set.

use std::path::PathBuf;

use serde_json::json;

use super::config_file::ConfigFileHost;
use super::mcp_config::ConfigShape;
use super::{Host, Integration};
use crate::commands::hook::event::HookProtocol;
use crate::mcp::presentation::Presentation;

pub(super) static HOST: Host = Host {
    id: "copilot",
    is_client: |name| name.contains("copilot"),
    presentation: Presentation {
        host: "GitHub Copilot CLI",
        ..Presentation::UNKNOWN
    },
    tool_prefix: "",
    hook_environment: None,
    hook_protocol: HookProtocol::HookSpecificOutput,
    integration,
};

/// `{"mcpServers": {"semctx": {"type": "local", "command", "args", "tools"}}}`.
const CONFIG: ConfigShape = ConfigShape {
    entry: || json!({"type": "local", "command": "semctl", "args": ["mcp"], "tools": ["*"]}),
    ..ConfigShape::MCP_SERVERS
};

fn integration() -> Box<dyn Integration> {
    let home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
        .map(|base| base.join(".copilot"));
    Box::new(ConfigFileHost {
        host: &HOST,
        shape: CONFIG,
        file: home.as_ref().map(|home| home.join("mcp-config.json")),
        home,
        program: "copilot",
    })
}
