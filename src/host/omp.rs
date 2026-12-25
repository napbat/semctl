//! Oh My Pi: the plugin of the marketplace, with the MCP server, the skill, and the
//! native extension of `plugins/semctx/adapters/omp/`. The extension sends the
//! lifecycle events, and states in each one how the session names the tools.

use anyhow::Result;

use super::mcp_config::ConfigShape;
use super::plugin_cli::{CliStdio, HostCli};
use super::{Host, HostStatus, Integration, MARKETPLACE_NAME, PLUGIN};
use crate::commands::hook::event::HookProtocol;
use crate::mcp::presentation::{DirectoryMark, Presentation};

pub(super) static HOST: Host = Host {
    id: "omp",
    is_client: |name| name.starts_with("omp"),
    presentation: Presentation {
        host: "Oh My Pi",
        // Oh My Pi passes the shell directory in the marked parameter when the
        // caller omits it and the directory is not the session's.
        directory_mark: Some(DirectoryMark {
            key: "x-omp-path",
            value: "cwd",
        }),
        sync_events: true,
        // The Oh My Pi extension registers `code` directly as an essential
        // native tool, so the MCP server omits `code` and keeps `index_codebase`
        // plus sync notifications.
        native_code_tool: true,
        ..Presentation::UNKNOWN
    },
    tool_prefix: "",
    // The extension names its host in the payload.
    hook_environment: None,
    hook_protocol: HookProtocol::HookSpecificOutput,
    integration: || Box::new(Omp),
};

/// The Oh My Pi marketplace source: the catalog file, not the repository.
///
/// Oh My Pi 19.4.11 and earlier cannot add or update a git marketplace on
/// Windows. They rename the fresh clone at once, and the rename fails with
/// `EPERM` while an antivirus scanner holds the new files. Oh My Pi fetches a
/// catalog URL without a clone. The catalog names the plugin directory with a
/// `git-subdir` source, so `plugins/semctx` stays the one plugin source. When
/// a fixed Oh My Pi release is the minimum, [`super::MARKETPLACE_SLUG`] can replace
/// this URL.
const OMP_MARKETPLACE_SOURCE: &str =
    "https://raw.githubusercontent.com/napbat/semctl/main/.omp-plugin/marketplace.json";

/// Oh My Pi, wired through its marketplace so semctl arrives as the shared MCP
/// server + retrieval skill plus the native OMP lifecycle extension.
struct Omp;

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

impl Integration for Omp {
    fn host(&self) -> &'static Host {
        &HOST
    }

    fn config_shape(&self) -> ConfigShape {
        ConfigShape::MCP_SERVERS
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::MARKETPLACE_SLUG;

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
            serde_json::from_str(include_str!("../../.omp-plugin/marketplace.json"))
                .expect("parse the OMP catalog");
        let claude: serde_json::Value =
            serde_json::from_str(include_str!("../../.claude-plugin/marketplace.json"))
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
