//! The host drivers. Claude Code, Codex CLI, and Oh My Pi install the semctx
//! plugin through their own marketplace ([`HostCli`]). Cursor, VS Code,
//! `OpenCode`, and GitHub Copilot CLI read one MCP file ([`ConfigFileHost`]).
//! The generic framework — the [`Host`] trait, the picker, and the reconcile
//! loop — lives in the parent module.

use std::path::PathBuf;

use anyhow::Result;

use super::config_file::ConfigFileHost;
use super::host_cli::{CliStdio, HostCli};
use super::mcp_config::ConfigShape;
use super::{Host, HostStatus};
use crate::mcp::profile::McpClient;
use crate::term::print_hint;

const MARKETPLACE_SLUG: &str = "napbat/semctl"; // owner/repo for `marketplace add`
const MARKETPLACE_NAME: &str = "semctx"; // marketplace name for `marketplace update`
const PLUGIN: &str = "semctx@semctx"; // <plugin>@<marketplace>

/// The Oh My Pi marketplace source: the catalog file, not the repository.
///
/// Oh My Pi 19.4.11 and earlier cannot add or update a git marketplace on
/// Windows. They rename the fresh clone at once, and the rename fails with
/// `EPERM` while an antivirus scanner holds the new files. Oh My Pi fetches a
/// catalog URL without a clone. The catalog names the plugin directory with a
/// `git-subdir` source, so `plugins/semctx` stays the one plugin source. When
/// a fixed Oh My Pi release is the minimum, [`MARKETPLACE_SLUG`] can replace
/// this URL.
const OMP_MARKETPLACE_SOURCE: &str =
    "https://raw.githubusercontent.com/napbat/semctl/main/.omp-plugin/marketplace.json";

/// Claude Code, wired via its own plugin system so semctl arrives as the full
/// plugin (MCP server + `codebase-retrieval` skill + hooks), not a bare MCP
/// server. We drive the `claude` CLI rather than editing config by hand, so the
/// marketplace auto-update path keeps working. The plugin invokes `semctl` by
/// bare name, so `run` first puts it on PATH (see
/// [`super::ensure_semctl_on_path`]).
pub(super) struct ClaudeCode;

const CLAUDE: HostCli = HostCli {
    program: "claude",
    stdio: CliStdio::Captured,
};

impl Host for ClaudeCode {
    fn id(&self) -> &'static str {
        "claude"
    }

    fn label(&self) -> &'static str {
        "Claude Code"
    }

    fn client(&self) -> McpClient {
        McpClient::ClaudeCode
    }

    fn config_shape(&self) -> ConfigShape {
        ConfigShape::McpServers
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

/// `OpenAI` Codex CLI, wired via its plugin + marketplace system — a near-mirror
/// of the Claude path. One host difference: Codex does not auto-trust
/// plugin-bundled hooks — the MCP server and skill work immediately, but the
/// hooks stay dormant until the user runs `/hooks` in Codex and trusts them.
/// `install` prints that one manual step.
pub(super) struct Codex;

const CODEX: HostCli = HostCli {
    program: "codex",
    stdio: CliStdio::Inherit,
};

impl Host for Codex {
    fn id(&self) -> &'static str {
        "codex"
    }

    fn label(&self) -> &'static str {
        "Codex CLI"
    }

    fn client(&self) -> McpClient {
        McpClient::Codex
    }

    fn config_shape(&self) -> ConfigShape {
        ConfigShape::CodexToml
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

/// Oh My Pi, wired through its marketplace so semctl arrives as the shared MCP
/// server + retrieval skill plus the native OMP lifecycle extension.
pub(super) struct Omp;

const OMP: HostCli = HostCli {
    program: "omp",
    stdio: CliStdio::Inherit,
};

#[derive(serde::Deserialize)]
struct OmpPluginEntry {
    scope: Option<String>,
}

#[derive(serde::Deserialize)]
struct OmpPluginSummary {
    id: Option<String>,
    scope: Option<String>,
    #[serde(default)]
    entries: Vec<OmpPluginEntry>,
}

#[derive(serde::Deserialize)]
struct OmpPluginList {
    #[serde(default)]
    marketplace: Vec<OmpPluginSummary>,
}

fn omp_user_plugin_installed(json: &[u8]) -> serde_json::Result<bool> {
    let list: OmpPluginList = serde_json::from_slice(json)?;
    Ok(list.marketplace.iter().any(|plugin| {
        plugin.id.as_deref() == Some(PLUGIN)
            && (plugin.scope.as_deref() == Some("user")
                || plugin
                    .entries
                    .iter()
                    .any(|entry| entry.scope.as_deref() == Some("user")))
    }))
}

impl Host for Omp {
    fn id(&self) -> &'static str {
        "omp"
    }

    fn label(&self) -> &'static str {
        "Oh My Pi"
    }

    fn client(&self) -> McpClient {
        McpClient::Omp
    }

    fn config_shape(&self) -> ConfigShape {
        ConfigShape::McpServers
    }

    fn config_location(&self) -> String {
        "the `mcp.json` of Oh My Pi".into()
    }

    fn status(&self) -> Result<HostStatus> {
        let out = match OMP.plugin_list("Oh My Pi") {
            Ok(out) => out,
            Err(reason) => return Ok(HostStatus::Unavailable(reason)),
        };
        let Ok(installed) = omp_user_plugin_installed(&out) else {
            return Ok(HostStatus::Unavailable(
                "unexpected `omp plugin list --json` output — update Oh My Pi".into(),
            ));
        };
        Ok(if installed {
            HostStatus::Installed
        } else {
            HostStatus::NotInstalled
        })
    }

    fn install(&self) -> Result<()> {
        // `marketplace add` rejects an existing source; tolerate it, then refresh
        // the catalog so a re-run always sees the current plugin version.
        OMP.register_marketplace(OMP_MARKETPLACE_SOURCE);
        OMP.tolerate(&["plugin", "marketplace", "update", MARKETPLACE_NAME]);
        OMP.checked(&["plugin", "install", PLUGIN, "--scope", "user"])
    }

    fn update(&self) -> Result<()> {
        // A removed marketplace would fail the upgrade; `add` restores it. A
        // marketplace that an earlier semctl added from the repository keeps
        // its source, because `add` rejects an existing name.
        OMP.register_marketplace(OMP_MARKETPLACE_SOURCE);
        OMP.tolerate(&["plugin", "marketplace", "update", MARKETPLACE_NAME]);
        // OMP preserves a plugin's disabled state across upgrades. A checked
        // host is the desired active wiring, so repair that state first; the
        // subsequent upgrade then carries the enabled state forward.
        OMP.checked(&["plugin", "enable", "--scope", "user", PLUGIN])?;
        OMP.checked(&["plugin", "upgrade", "--scope", "user", PLUGIN])
    }

    fn uninstall(&self) -> Result<()> {
        OMP.checked(&["plugin", "uninstall", "--scope", "user", PLUGIN])
    }

    fn manual_install_hint(&self) -> Option<String> {
        Some(format!(
            "Install Oh My Pi, then:\n    omp plugin marketplace add {OMP_MARKETPLACE_SOURCE}\n    \
             omp plugin install {PLUGIN} --scope user"
        ))
    }
}

/// The base of XDG-style configuration: `XDG_CONFIG_HOME`, else `~/.config`.
fn xdg_config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
}

/// Cursor reads `~/.cursor/mcp.json`.
pub(super) fn cursor() -> ConfigFileHost {
    let home = dirs::home_dir().map(|home| home.join(".cursor"));
    ConfigFileHost {
        id: "cursor",
        label: "Cursor",
        client: McpClient::Cursor,
        shape: ConfigShape::McpServers,
        file: home.as_ref().map(|home| home.join("mcp.json")),
        home,
        program: "cursor",
    }
}

/// VS Code agent mode (GitHub Copilot) reads the `mcp.json` of the user
/// profile: `Code/User/mcp.json` under the platform configuration directory.
pub(super) fn vscode() -> ConfigFileHost {
    let home = dirs::config_dir().map(|config| config.join("Code").join("User"));
    ConfigFileHost {
        id: "vscode",
        label: "VS Code (Copilot agent mode)",
        client: McpClient::VsCode,
        shape: ConfigShape::VsCode,
        file: home.as_ref().map(|home| home.join("mcp.json")),
        home,
        program: "code",
    }
}

/// `OpenCode` reads `~/.config/opencode/opencode.json` on every platform.
pub(super) fn opencode() -> ConfigFileHost {
    let home = xdg_config_home().map(|config| config.join("opencode"));
    ConfigFileHost {
        id: "opencode",
        label: "OpenCode",
        client: McpClient::OpenCode,
        shape: ConfigShape::OpenCode,
        file: home.as_ref().map(|home| home.join("opencode.json")),
        home,
        program: "opencode",
    }
}

/// GitHub Copilot CLI reads `~/.copilot/mcp-config.json`, or the same file
/// under `XDG_CONFIG_HOME` when that is set.
pub(super) fn copilot_cli() -> ConfigFileHost {
    let home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
        .map(|base| base.join(".copilot"));
    ConfigFileHost {
        id: "copilot",
        label: "GitHub Copilot CLI",
        client: McpClient::CopilotCli,
        shape: ConfigShape::CopilotCli,
        file: home.as_ref().map(|home| home.join("mcp-config.json")),
        home,
        program: "copilot",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omp_status_requires_a_user_scope_install() {
        let user = br#"{"npm":[],"marketplace":[{"id":"semctx@semctx","scope":"user","entries":[{"scope":"user"}]}]}"#;
        assert!(omp_user_plugin_installed(user).expect("parse user install"));

        let disabled = br#"{"npm":[],"marketplace":[{"id":"semctx@semctx","scope":"user","entries":[{"scope":"user","enabled":false}]}]}"#;
        assert!(
            omp_user_plugin_installed(disabled).expect("parse disabled user install"),
            "a disabled install must take the update path, which re-enables it"
        );

        let project = br#"{"npm":[],"marketplace":[{"id":"semctx@semctx","scope":"project","entries":[{"scope":"project"}]}]}"#;
        assert!(
            !omp_user_plugin_installed(project).expect("parse project install"),
            "a project-only install must not satisfy semctl's user-scope wiring"
        );

        let unrelated =
            br#"{"npm":[],"marketplace":[{"id":"other@tools","scope":"user","entries":[]}]}"#;
        assert!(!omp_user_plugin_installed(unrelated).expect("parse unrelated install"));
    }

    #[test]
    fn omp_catalog_url_names_the_shared_plugin_without_a_relative_source() {
        assert_eq!(
            OMP_MARKETPLACE_SOURCE,
            format!(
                "https://raw.githubusercontent.com/{MARKETPLACE_SLUG}/main/.omp-plugin/marketplace.json"
            )
        );
        let omp: serde_json::Value =
            serde_json::from_str(include_str!("../../../.omp-plugin/marketplace.json"))
                .expect("parse the OMP catalog");
        let claude: serde_json::Value =
            serde_json::from_str(include_str!("../../../.claude-plugin/marketplace.json"))
                .expect("parse the Claude Code catalog");
        assert_eq!(omp["name"], MARKETPLACE_NAME);

        let [plugin] = omp["plugins"]
            .as_array()
            .expect("OMP catalog plugins")
            .as_slice()
        else {
            panic!("the OMP catalog must list exactly one plugin");
        };
        assert_eq!(
            format!(
                "{}@{MARKETPLACE_NAME}",
                plugin["name"].as_str().unwrap_or_default()
            ),
            PLUGIN
        );
        // OMP rejects a relative plugin source in a catalog that it fetches by
        // URL, so the plugin source names the repository and its directory.
        let source = &plugin["source"];
        assert_eq!(source["source"], "git-subdir");
        assert_eq!(source["url"], MARKETPLACE_SLUG);
        let directory = source["path"].as_str().expect("git-subdir path");
        assert_eq!(
            claude["plugins"][0]["source"],
            format!("./{directory}"),
            "both catalogs must name the one shared plugin directory"
        );
        assert!(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(directory)
                .join("package.json")
                .is_file(),
            "the OMP plugin directory must hold the package.json that declares the extension"
        );
    }
}
