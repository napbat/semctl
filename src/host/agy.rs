//! Antigravity: the plugin imported from the repository, with the MCP server,
//! the skill, and the lifecycle hooks.

use anyhow::Result;

use super::mcp_config::ConfigShape;
use super::plugin_cli::{CliStdio, HostCli};
use super::{HookEnvironment, Host, HostStatus, Integration, MARKETPLACE_NAME};
use crate::commands::hook::event::HookProtocol;
use crate::mcp::presentation::{Presentation, ToolSchemas};

/// The repository URL passed to `agy plugin install`.
const PLUGIN_REPO_URL: &str = "https://github.com/napbat/semctl";

pub(super) static HOST: Host = Host {
    id: "agy",
    is_client: |name| name.starts_with("antigravity"),
    presentation: Presentation {
        host: "Antigravity",
        // Antigravity exposes MCP tools lazily behind `call_mcp_tool` without
        // showing tool descriptions or parameter schemas.
        tool_schemas: ToolSchemas::Hidden,
        ..Presentation::UNKNOWN
    },
    tool_prefix: "",
    hook_environment: Some(HookEnvironment {
        set: "ANTIGRAVITY_CONVERSATION_ID",
        unset: None,
    }),
    hook_protocol: HookProtocol::ProtoJsonSteps,
    integration: || Box::new(Antigravity),
};

/// Antigravity, wired through its own plugin CLI (`agy plugin install`).
struct Antigravity;

const AGY: HostCli = HostCli {
    program: "agy",
    stdio: CliStdio::Inherit,
};

#[derive(serde::Deserialize)]
struct AgyPluginEntry {
    name: Option<String>,
}

fn agy_plugin_installed(json: &[u8]) -> serde_json::Result<bool> {
    let entries: Vec<AgyPluginEntry> = serde_json::from_slice(json)?;
    Ok(entries
        .iter()
        .any(|entry| entry.name.as_deref() == Some(MARKETPLACE_NAME)))
}

impl Integration for Antigravity {
    fn host(&self) -> &'static Host {
        &HOST
    }

    fn config_shape(&self) -> ConfigShape {
        ConfigShape::MCP_SERVERS
    }

    fn config_location(&self) -> String {
        format!("~/.gemini/config/mcp_config.json, or `agy plugin install {PLUGIN_REPO_URL}`")
    }

    fn status(&self) -> Result<HostStatus> {
        let out = match AGY.plugin_list("Antigravity") {
            Ok(out) => out,
            Err(reason) => return Ok(HostStatus::Unavailable(reason)),
        };
        let Ok(installed) = agy_plugin_installed(&out) else {
            return Ok(HostStatus::Unavailable(
                "unexpected `agy plugin list --json` output — update Antigravity".into(),
            ));
        };
        Ok(if installed {
            HostStatus::Installed
        } else {
            HostStatus::NotInstalled
        })
    }

    fn install(&self) -> Result<()> {
        // `agy plugin install` is idempotent and replaces an existing install,
        // while keeping a user's disabled state in `config.json`. Enable after
        // install so an active host stays enabled.
        AGY.checked(&["plugin", "install", PLUGIN_REPO_URL])?;
        AGY.checked(&["plugin", "enable", MARKETPLACE_NAME])
    }

    fn update(&self) -> Result<()> {
        self.install()
    }

    fn uninstall(&self) -> Result<()> {
        AGY.checked(&["plugin", "uninstall", MARKETPLACE_NAME])
    }

    fn manual_install_hint(&self) -> Option<String> {
        Some(format!(
            "Install Antigravity CLI (`agy`), then:\n    agy plugin install {PLUGIN_REPO_URL}"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::MARKETPLACE_SLUG;

    #[test]
    fn agy_status_detects_installed_and_disabled_plugins() {
        let enabled = br#"[{"name":"semctx","enabled":true,"version":"0.7.0"}]"#;
        assert!(agy_plugin_installed(enabled).expect("parse enabled install"));

        let disabled = br#"[{"name":"semctx","enabled":false,"version":"0.7.0"}]"#;
        assert!(
            agy_plugin_installed(disabled).expect("parse disabled install"),
            "a disabled install must take the update path, which re-enables it"
        );

        let empty = b"[]";
        assert!(!agy_plugin_installed(empty).expect("parse empty list"));

        let unrelated = br#"[{"name":"other","enabled":true}]"#;
        assert!(!agy_plugin_installed(unrelated).expect("parse unrelated install"));
    }

    #[test]
    fn agy_plugin_repo_url_matches_marketplace_slug() {
        assert_eq!(
            PLUGIN_REPO_URL,
            format!("https://github.com/{MARKETPLACE_SLUG}")
        );
    }
}
