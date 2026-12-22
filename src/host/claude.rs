//! Claude Code: the plugin of the marketplace, with the MCP server, the skill, and
//! the lifecycle hooks.

use anyhow::Result;

use super::mcp_config::ConfigShape;
use super::plugin_cli::{CliStdio, HostCli};
use super::{
    HookEnvironment, Host, HostStatus, Integration, MARKETPLACE_NAME, MARKETPLACE_SLUG, PLUGIN,
};
use crate::mcp::presentation::{Preload, Presentation};
use crate::mcp::profile::Profile;

pub(super) static HOST: Host = Host {
    id: "claude",
    is_client: |name| name.starts_with("claude-code"),
    presentation: Presentation {
        host: "Claude Code",
        // Claude Code defers MCP schemas, so an unused tool costs only its name.
        profile: Profile::Standard,
        preload: Some(Preload {
            key: "anthropic/alwaysLoad",
            loader: "ToolSearch",
        }),
        reads_instructions: true,
        ..Presentation::UNKNOWN
    },
    // Claude Code puts the plugin and the server before the tool.
    tool_prefix: "mcp__plugin_semctx_semctx__",
    // Codex sets this variable too, so that plugins of Claude Code run there.
    hook_environment: Some(HookEnvironment {
        set: "CLAUDE_PLUGIN_ROOT",
        unset: Some("PLUGIN_ROOT"),
    }),
    integration: || Box::new(ClaudeCode),
};

/// Claude Code, wired via its own plugin system so semctl arrives as the full
/// plugin (MCP server + `codebase-retrieval` skill + hooks), not a bare MCP
/// server. We drive the `claude` CLI rather than editing config by hand, so the
/// marketplace auto-update path keeps working. The plugin invokes `semctl` by
/// bare name, so `run` first puts it on PATH (see
/// `semctl install`).
struct ClaudeCode;

const CLAUDE: HostCli = HostCli {
    program: "claude",
    stdio: CliStdio::Captured,
};

impl Integration for ClaudeCode {
    fn host(&self) -> &'static Host {
        &HOST
    }

    fn config_shape(&self) -> ConfigShape {
        ConfigShape::MCP_SERVERS
    }

    fn config_location(&self) -> String {
        "`.mcp.json` in the project, or `claude mcp add semctx -- semctl mcp`".into()
    }

    fn status(&self) -> Result<HostStatus> {
        #[derive(serde::Deserialize)]
        struct Entry {
            id: String,
        }
        let out = match CLAUDE.plugin_list("Claude Code") {
            Ok(out) => out,
            Err(reason) => return Ok(HostStatus::Unavailable(reason)),
        };
        let Ok(entries) = serde_json::from_slice::<Vec<Entry>>(&out) else {
            return Ok(HostStatus::Unavailable(
                "unexpected `claude plugin list --json` output — update Claude Code".into(),
            ));
        };
        Ok(if entries.iter().any(|e| e.id == PLUGIN) {
            HostStatus::Installed
        } else {
            HostStatus::NotInstalled
        })
    }

    fn install(&self) -> Result<()> {
        // `marketplace add` errors if already registered, and is a no-op if the
        // manifest is already on disk (so it won't re-fetch a changed one). Both
        // are fine — tolerate `add`, then force a refresh with `update`.
        CLAUDE.tolerate(&["plugin", "marketplace", "add", MARKETPLACE_SLUG]);
        CLAUDE.tolerate(&["plugin", "marketplace", "update", MARKETPLACE_NAME]);
        CLAUDE.checked(&["plugin", "install", PLUGIN, "--scope", "user"])
    }

    fn update(&self) -> Result<()> {
        // `add` repairs a marketplace the user removed. Then refresh the
        // manifest so `plugin update` can see a new version / edited skill /
        // hook / MCP config; offline, `plugin update` no-ops on the cache.
        CLAUDE.tolerate(&["plugin", "marketplace", "add", MARKETPLACE_SLUG]);
        CLAUDE.tolerate(&["plugin", "marketplace", "update", MARKETPLACE_NAME]);
        CLAUDE.checked(&["plugin", "update", PLUGIN, "--scope", "user"])
    }

    fn uninstall(&self) -> Result<()> {
        // `-y` skips the prune confirmation (required when stdout isn't a TTY).
        CLAUDE.checked(&["plugin", "uninstall", PLUGIN, "--scope", "user", "-y"])
    }

    fn manual_install_hint(&self) -> Option<String> {
        Some(format!(
            "From inside Claude Code:\n    /plugin marketplace add {MARKETPLACE_SLUG}\n    /plugin install {PLUGIN}"
        ))
    }

    fn remove_legacy(&self) {
        // The old plugin + marketplace carry the same names as the current ones
        // but were sourced from the previous repo; drop both so `install` re-adds
        // the marketplace from the current slug. Tolerate absence.
        CLAUDE.tolerate(&["plugin", "uninstall", PLUGIN, "--scope", "user", "-y"]);
        CLAUDE.tolerate(&["plugin", "marketplace", "remove", MARKETPLACE_NAME]);
    }
}
