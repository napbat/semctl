//! Which tools one MCP session lists and serves.
//!
//! A profile is a named tool set: `core` < `standard` < `full`. A tool filter
//! then adds or removes tools or groups by name. One function,
//! [`ToolSelection::resolve`], decides the set from three sources, in this
//! order:
//!
//! 1. the `[mcp]` table of `~/.config/semctl/config.toml`;
//! 2. the `semctl mcp --profile` and `--tools` flags;
//! 3. the default of the host (see [`Presentation::profile`]).
//!
//! A source sets the profile and the filter independently, so a config file
//! that sets only `tools` keeps the profile of the flag or of the host.
//!
//! A tool outside the selection is not listed and is not callable. A call to it
//! returns a tool error that names the ways to enable it, because a host that
//! never listed the tool cannot show its schema to the model.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use tracing::warn;

use super::presentation::Presentation;
use super::registry::{TOOLS, ToolGroup, ToolSpec};
use crate::config::{McpToolConfig, ToolFilter};

/// A named tool set. The order is containment: a larger profile lists every
/// tool of a smaller one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Profile {
    /// Search, exact lookup, file context, lifecycle, and edit tools.
    Core,
    /// Core plus the navigation and structure tools.
    Standard,
    /// Every tool.
    Full,
}

impl Profile {
    pub(crate) const ALL: [Self; 3] = [Self::Core, Self::Standard, Self::Full];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Standard => "standard",
            Self::Full => "full",
        }
    }

    /// Parse a profile name. Case and surrounding blanks do not matter.
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        Self::ALL
            .into_iter()
            .find(|profile| profile.name().eq_ignore_ascii_case(raw))
    }
}

impl fmt::Display for Profile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

impl ToolGroup {
    /// The name that a tool filter uses for the group.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Navigation => "navigation",
            Self::Structure => "structure",
            Self::Flow => "flow",
            Self::Orientation => "orientation",
            Self::Lifecycle => "lifecycle",
            Self::Edit => "edit",
        }
    }
}

/// The `semctl mcp --profile` and `--tools` flags of one session. The daemon
/// receives them in the attach body.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, clap::Args)]
pub struct McpToolFlags {
    /// Tool profile: core, standard, or full. Without it the profile follows
    /// the client. The `[mcp] profile` of config.toml wins over this flag.
    #[arg(long, value_name = "PROFILE")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) profile: Option<String>,
    /// Tools or groups to add, separated by commas. A leading `-` removes one,
    /// as in `--tools reaches,-duplicates`. The `[mcp.tools]` table of
    /// config.toml wins over this flag.
    #[arg(long, value_name = "NAMES", allow_hyphen_values = true)]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) tools: Vec<String>,
}

/// Which source chose the profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProfileSource {
    Config,
    Flag,
    /// The default of the host with this name.
    Host(&'static str),
}

impl fmt::Display for ProfileSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config => formatter.write_str("config.toml [mcp] profile"),
            Self::Flag => formatter.write_str("semctl mcp --profile"),
            Self::Host(host) => write!(formatter, "default of {host}"),
        }
    }
}

/// The tools of one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolSelection {
    pub(crate) profile: Profile,
    pub(crate) source: ProfileSource,
    enabled: BTreeSet<&'static str>,
}

impl ToolSelection {
    /// Decide the tools of a session. An unknown profile or tool name is
    /// logged and skipped, so a typo in a configuration file never stops the
    /// server.
    pub(crate) fn resolve(
        config: &McpToolConfig,
        flags: &McpToolFlags,
        presentation: &Presentation,
    ) -> Self {
        let configured = config
            .profile
            .as_deref()
            .and_then(|raw| parse_profile(raw, "config.toml [mcp] profile"));
        let flagged = flags
            .profile
            .as_deref()
            .and_then(|raw| parse_profile(raw, "--profile"));
        let (profile, source) = match (configured, flagged) {
            (Some(profile), _) => (profile, ProfileSource::Config),
            (None, Some(profile)) => (profile, ProfileSource::Flag),
            (None, None) => (presentation.profile, ProfileSource::Host(presentation.host)),
        };
        let filter = config
            .tools
            .clone()
            .unwrap_or_else(|| ToolFilter::from_flag(&flags.tools));
        Self::from_parts(profile, source, &filter)
    }

    fn from_parts(profile: Profile, source: ProfileSource, filter: &ToolFilter) -> Self {
        let mut enabled: BTreeSet<&'static str> = TOOLS
            .iter()
            .filter(|spec| spec.profile <= profile)
            .map(|spec| spec.name)
            .collect();
        for name in &filter.allow {
            enabled.extend(matching(name).map(|spec| spec.name));
        }
        for name in &filter.deny {
            for spec in matching(name) {
                enabled.remove(spec.name);
            }
        }
        Self {
            profile,
            source,
            enabled,
        }
    }

    /// Every tool, for a caller that has no session, such as a test.
    pub(crate) fn full() -> Self {
        Self::from_parts(Profile::Full, ProfileSource::Flag, &ToolFilter::default())
    }

    pub(crate) fn enables(&self, name: &str) -> bool {
        self.enabled.contains(name)
    }

    pub(crate) fn len(&self) -> usize {
        self.enabled.len()
    }

    /// The tool error text for a call to `name`, a tool outside this
    /// selection.
    pub(crate) fn disabled_reason(&self, name: &str) -> String {
        format!(
            "`{name}` is not enabled in this session (profile `{}` from {}). Enable it with \
             `semctl mcp --tools {name}`, with `--profile full`, or in \
             ~/.config/semctl/config.toml: `[mcp.tools] allow = [\"{name}\"]`. The host lists \
             the new tool after it restarts the MCP server",
            self.profile, self.source
        )
    }
}

fn parse_profile(raw: &str, origin: &str) -> Option<Profile> {
    let profile = Profile::parse(raw);
    if profile.is_none() {
        warn!(
            value = raw,
            origin, "ignoring an unknown MCP tool profile; expected core, standard, or full"
        );
    }
    profile
}

/// The tools that a filter entry names: one tool, or every tool of a group.
fn matching(name: &str) -> impl Iterator<Item = &'static ToolSpec> + '_ {
    let name = name.trim();
    let known = TOOLS
        .iter()
        .any(|spec| spec.name == name || spec.group.name() == name);
    if !known {
        warn!(
            name,
            "ignoring an unknown tool or group in the MCP tool filter"
        );
    }
    TOOLS
        .iter()
        .filter(move |spec| spec.name == name || spec.group.name() == name)
}

#[cfg(test)]
mod tests;
