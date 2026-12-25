//! Cursor reads its MCP servers from `~/.cursor/mcp.json`.

use super::config_file::ConfigFileHost;
use super::mcp_config::ConfigShape;
use super::{Host, Integration};
use crate::commands::hook::event::HookProtocol;
use crate::mcp::presentation::Presentation;

pub(super) static HOST: Host = Host {
    id: "cursor",
    is_client: |name| name.starts_with("cursor"),
    presentation: Presentation {
        host: "Cursor",
        ..Presentation::UNKNOWN
    },
    tool_prefix: "",
    hook_environment: None,
    hook_protocol: HookProtocol::HookSpecificOutput,
    integration,
};

fn integration() -> Box<dyn Integration> {
    let home = dirs::home_dir().map(|home| home.join(".cursor"));
    Box::new(ConfigFileHost {
        host: &HOST,
        shape: ConfigShape::MCP_SERVERS,
        file: home.as_ref().map(|home| home.join("mcp.json")),
        home,
        program: "cursor",
    })
}
