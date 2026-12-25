//! VS Code agent mode (GitHub Copilot) reads the `mcp.json` of the user profile:
//! `Code/User/mcp.json` under the platform configuration directory.

use super::config_file::ConfigFileHost;
use super::mcp_config::ConfigShape;
use super::{Host, Integration};
use crate::commands::hook::event::HookProtocol;
use crate::mcp::presentation::Presentation;

pub(super) static HOST: Host = Host {
    id: "vscode",
    is_client: |name| name.starts_with("visual studio code") || name.starts_with("vscode"),
    presentation: Presentation {
        host: "VS Code (Copilot agent mode)",
        ..Presentation::UNKNOWN
    },
    tool_prefix: "",
    hook_environment: None,
    hook_protocol: HookProtocol::HookSpecificOutput,
    integration,
};

/// `{"servers": {"semctx": {"type": "stdio", "command", "args"}}}`.
const CONFIG: ConfigShape = ConfigShape {
    key: "servers",
    ..ConfigShape::MCP_SERVERS
};

fn integration() -> Box<dyn Integration> {
    let home = dirs::config_dir().map(|config| config.join("Code").join("User"));
    Box::new(ConfigFileHost {
        host: &HOST,
        shape: CONFIG,
        file: home.as_ref().map(|home| home.join("mcp.json")),
        home,
        program: "code",
    })
}
