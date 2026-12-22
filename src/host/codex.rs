//! `OpenAI` Codex CLI: the plugin of the marketplace, with the MCP server, the
//! skill, and the lifecycle hooks.

use anyhow::Result;

use super::mcp_config::{ConfigShape, Syntax};
use super::plugin_cli::{CliStdio, HostCli};
use super::{
    HookEnvironment, Host, HostStatus, Integration, MARKETPLACE_NAME, MARKETPLACE_SLUG, PLUGIN,
};
use crate::mcp::presentation::Presentation;
use crate::term::print_hint;

pub(super) static HOST: Host = Host {
    id: "codex",
    is_client: |name| name.starts_with("codex"),
    presentation: Presentation {
        host: "Codex CLI",
        ..Presentation::UNKNOWN
    },
    tool_prefix: "mcp__semctx__",
    hook_environment: Some(HookEnvironment {
        set: "PLUGIN_ROOT",
        unset: None,
    }),
    integration: || Box::new(Codex),
};

/// `[mcp_servers.semctx]` in `config.toml`.
const CONFIG: ConfigShape = ConfigShape {
    key: "mcp_servers",
    syntax: Syntax::Toml,
    ..ConfigShape::MCP_SERVERS
};

/// `OpenAI` Codex CLI, wired via its plugin + marketplace system — a near-mirror
/// of the Claude path. One host difference: Codex does not auto-trust
/// plugin-bundled hooks — the MCP server and skill work immediately, but the
/// hooks stay dormant until the user runs `/hooks` in Codex and trusts them.
/// `install` prints that one manual step.
struct Codex;

const CODEX: HostCli = HostCli {
    program: "codex",
    stdio: CliStdio::Inherit,
};

impl Integration for Codex {
    fn host(&self) -> &'static Host {
        &HOST
    }

    fn config_shape(&self) -> ConfigShape {
        CONFIG
    }

    fn config_location(&self) -> String {
        "~/.codex/config.toml".into()
    }

    fn status(&self) -> Result<HostStatus> {
        #[derive(serde::Deserialize)]
        struct Entry {
            // Optional: a malformed/renamed entry for some *other* plugin must not
            // fail the whole parse (and thus flip us to Unavailable).
            #[serde(rename = "pluginId")]
            plugin_id: Option<String>,
        }
        #[derive(serde::Deserialize)]
        struct List {
            #[serde(default)]
            installed: Vec<Entry>,
        }
        let out = match CODEX.plugin_list("Codex CLI") {
            Ok(out) => out,
            Err(reason) => return Ok(HostStatus::Unavailable(reason)),
        };
        // An unexpected shape (Codex version skew) → Unavailable, not a hard error.
        let Ok(list) = serde_json::from_slice::<List>(&out) else {
            return Ok(HostStatus::Unavailable(
                "unexpected `codex plugin list --json` output — update Codex CLI".into(),
            ));
        };
        Ok(
            if list
                .installed
                .iter()
                .any(|e| e.plugin_id.as_deref() == Some(PLUGIN))
            {
                HostStatus::Installed
            } else {
                HostStatus::NotInstalled
            },
        )
    }

    fn install(&self) -> Result<()> {
        // Register (tolerated when registered), refresh the snapshot, then add.
        // Codex has no `plugin update`; re-`add` reinstalls from the snapshot,
        // so install and update are the same steps.
        CODEX.register_marketplace(MARKETPLACE_SLUG);
        CODEX.tolerate(&["plugin", "marketplace", "upgrade"]);
        CODEX.checked(&["plugin", "add", PLUGIN])?;
        codex_hook_trust_notice();
        Ok(())
    }

    fn update(&self) -> Result<()> {
        self.install()
    }

    fn uninstall(&self) -> Result<()> {
        CODEX.checked(&["plugin", "remove", PLUGIN])
    }

    fn manual_install_hint(&self) -> Option<String> {
        Some(format!(
            "Install Codex CLI, then:\n    codex plugin marketplace add {MARKETPLACE_SLUG}\n    codex plugin add {PLUGIN}\n    then run /hooks in Codex to trust the semctl hooks"
        ))
    }

    fn remove_legacy(&self) {
        // Drop the old plugin + marketplace (same names, previous-repo source) so
        // `install` re-adds the marketplace from the current slug.
        CODEX.tolerate(&["plugin", "remove", PLUGIN]);
        CODEX.tolerate(&["plugin", "marketplace", "remove", MARKETPLACE_NAME]);
    }
}

/// Print the one manual step Codex needs after install: trusting the plugin's
/// hooks. The MCP server and skill are live immediately; the hooks stay
/// dormant until trusted.
fn codex_hook_trust_notice() {
    print_hint(
        "Codex won't run plugin hooks until you trust them: open Codex and run `/hooks`, \
         then trust the semctl hooks. The MCP tools and codebase-retrieval skill already \
         work; the prompt-context and search-nudge hooks activate once trusted.",
    );
}
