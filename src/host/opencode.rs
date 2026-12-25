//! `OpenCode` reads `~/.config/opencode/opencode.json` on every platform.

use std::path::PathBuf;

use serde_json::json;

use super::config_file::ConfigFileHost;
use super::mcp_config::ConfigShape;
use super::{Host, Integration};
use crate::commands::hook::event::HookProtocol;
use crate::mcp::presentation::Presentation;

pub(super) static HOST: Host = Host {
    id: "opencode",
    is_client: |name| name.starts_with("opencode"),
    presentation: Presentation {
        host: "OpenCode",
        ..Presentation::UNKNOWN
    },
    tool_prefix: "",
    hook_environment: None,
    hook_protocol: HookProtocol::HookSpecificOutput,
    integration,
};

/// `{"mcp": {"semctx": {"type": "local", "command": [..], "enabled"}}}`.
const CONFIG: ConfigShape = ConfigShape {
    key: "mcp",
    entry: || json!({"type": "local", "command": ["semctl", "mcp"], "enabled": true}),
    schema: Some("https://opencode.ai/config.json"),
    ..ConfigShape::MCP_SERVERS
};

/// The base of XDG-style configuration: `XDG_CONFIG_HOME`, else `~/.config`.
fn xdg_config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
}

fn integration() -> Box<dyn Integration> {
    let home = xdg_config_home().map(|config| config.join("opencode"));
    Box::new(ConfigFileHost {
        host: &HOST,
        shape: CONFIG,
        file: home.as_ref().map(|home| home.join("opencode.json")),
        home,
        program: "opencode",
    })
}
