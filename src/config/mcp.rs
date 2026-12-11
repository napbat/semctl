//! The `[mcp]` table of `config.toml`: the tools that `semctl mcp` serves.
//!
//! ```toml
//! [mcp]
//! profile = "standard"          # core, standard, or full
//!
//! [mcp.tools]
//! allow = ["flow", "list_files"] # tool or group names to add
//! deny = ["duplicates"]          # tool or group names to remove
//! ```
//!
//! [`crate::mcp`] resolves these values with the command-line flags and the
//! default of the client. This module only holds and parses them.

use serde::{Deserialize, Serialize};

/// Tools or groups to add to a profile, and tools or groups to remove from it.
/// A removal wins over an addition.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct ToolFilter {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) allow: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) deny: Vec<String>,
}

impl ToolFilter {
    /// Parse `semctl mcp --tools` values: names separated by commas, where a
    /// leading `-` removes the tool or group.
    pub(crate) fn from_flag(raw: &[String]) -> Self {
        let mut filter = Self::default();
        for name in raw.iter().flat_map(|item| item.split(',')) {
            let name = name.trim();
            if let Some(removed) = name.strip_prefix('-') {
                filter.deny.push(removed.trim().to_string());
            } else if !name.is_empty() {
                filter.allow.push(name.to_string());
            }
        }
        filter
    }
}

/// The `[mcp]` table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct McpToolConfig {
    /// `core`, `standard`, or `full`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tools: Option<ToolFilter>,
}

impl McpToolConfig {
    /// Whether the table sets nothing, so that the config file omits it.
    pub(crate) fn is_empty(&self) -> bool {
        self.profile.is_none() && self.tools.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::{McpToolConfig, ToolFilter};

    #[test]
    fn tools_flag_splits_commas_and_reads_a_leading_dash_as_a_removal() {
        let filter = ToolFilter::from_flag(&["call_path, -grep".into(), "flow,,".into()]);
        assert_eq!(filter.allow, ["call_path", "flow"]);
        assert_eq!(filter.deny, ["grep"]);
    }

    #[test]
    fn the_mcp_table_reads_a_profile_and_a_tool_filter() {
        let config: McpToolConfig = toml::from_str(
            "profile = \"standard\"\n[tools]\nallow = [\"flow\"]\ndeny = [\"duplicates\"]\n",
        )
        .unwrap();
        assert_eq!(config.profile.as_deref(), Some("standard"));
        let tools = config.tools.unwrap();
        assert_eq!(tools.allow, ["flow"]);
        assert_eq!(tools.deny, ["duplicates"]);
        assert!(McpToolConfig::default().is_empty());
    }
}
