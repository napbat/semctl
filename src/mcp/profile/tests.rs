//! Profile selection: the host default, the flags, and the config file, in
//! that order of increasing precedence.

use super::{McpToolFlags, Profile, ProfileSource, ToolSelection};
use crate::config::{McpToolConfig, ToolFilter};
use crate::mcp::presentation::Presentation;
use crate::mcp::registry::TOOLS;

/// A host whose default is the core profile.
const CORE: &Presentation = &Presentation::UNKNOWN;
/// A host whose default is the standard profile.
const STANDARD: &Presentation = &Presentation {
    host: "Test host",
    profile: Profile::Standard,
    ..Presentation::UNKNOWN
};

fn flags(profile: Option<&str>, tools: &[&str]) -> McpToolFlags {
    McpToolFlags {
        profile: profile.map(str::to_string),
        tools: tools.iter().map(ToString::to_string).collect(),
    }
}

fn config(profile: Option<&str>, allow: &[&str], deny: &[&str]) -> McpToolConfig {
    let tools = (!allow.is_empty() || !deny.is_empty()).then(|| ToolFilter {
        allow: allow.iter().map(ToString::to_string).collect(),
        deny: deny.iter().map(ToString::to_string).collect(),
    });
    McpToolConfig {
        profile: profile.map(str::to_string),
        tools,
    }
}

#[test]
fn the_host_default_applies_when_nothing_else_selects_a_profile() {
    let selection = ToolSelection::resolve(
        &McpToolConfig::default(),
        &McpToolFlags::default(),
        STANDARD,
    );
    assert_eq!(selection.profile, Profile::Standard);
    assert_eq!(selection.source, ProfileSource::Host("Test host"));
}

#[test]
fn the_flag_wins_over_the_host_and_the_config_wins_over_the_flag() {
    let flagged =
        ToolSelection::resolve(&McpToolConfig::default(), &flags(Some("full"), &[]), CORE);
    assert_eq!(flagged.profile, Profile::Full);
    assert_eq!(flagged.source, ProfileSource::Flag);

    let configured = ToolSelection::resolve(
        &config(Some("core"), &[], &[]),
        &flags(Some("full"), &[]),
        STANDARD,
    );
    assert_eq!(configured.profile, Profile::Core);
    assert_eq!(configured.source, ProfileSource::Config);
}

#[test]
fn an_unknown_profile_name_falls_through_to_the_next_source() {
    let selection = ToolSelection::resolve(
        &config(Some("everything"), &[], &[]),
        &flags(Some("STANDARD"), &[]),
        CORE,
    );
    assert_eq!(selection.profile, Profile::Standard);
    assert_eq!(selection.source, ProfileSource::Flag);
}

#[test]
fn profiles_nest_and_full_lists_every_tool() {
    let none = McpToolConfig::default();
    let of = |profile: &str| ToolSelection::resolve(&none, &flags(Some(profile), &[]), CORE);
    let (core, standard, full) = (of("core"), of("standard"), of("full"));
    for spec in TOOLS {
        if core.enables(spec.name) {
            assert!(standard.enables(spec.name), "{}", spec.name);
        }
        if standard.enables(spec.name) {
            assert!(full.enables(spec.name), "{}", spec.name);
        }
    }
    assert_eq!(full.len(), TOOLS.len());
    assert!(core.len() < standard.len() && standard.len() < full.len());
    assert!(core.enables("file_context") && !core.enables("call_path"));
    assert!(standard.enables("call_path") && !standard.enables("reaches"));
}

#[test]
fn a_filter_adds_and_removes_tools_and_groups_and_removal_wins() {
    let selection = ToolSelection::resolve(
        &McpToolConfig::default(),
        &flags(None, &["flow,call_path", "-grep", "-reaches"]),
        CORE,
    );
    assert_eq!(selection.profile, Profile::Core);
    assert!(selection.enables("call_path"));
    assert!(selection.enables("flows_into") && selection.enables("flows_between"));
    assert!(
        !selection.enables("reaches"),
        "a removal wins over a group addition"
    );
    assert!(!selection.enables("grep"));
    assert!(selection.enables("search_codebase"));
}

#[test]
fn the_config_filter_replaces_the_flag_filter() {
    let selection = ToolSelection::resolve(
        &config(None, &["list_files"], &["edit"]),
        &flags(None, &["call_path"]),
        CORE,
    );
    assert!(selection.enables("list_files"));
    assert!(
        !selection.enables("call_path"),
        "the flag filter does not apply"
    );
    assert!(!selection.enables("rename_symbol") && !selection.enables("undo_edit"));
    assert_eq!(selection.source, ProfileSource::Host(CORE.host));
}

#[test]
fn the_refusal_of_a_hidden_tool_names_every_way_to_enable_it() {
    let selection =
        ToolSelection::resolve(&McpToolConfig::default(), &McpToolFlags::default(), CORE);
    let reason = selection.disabled_reason("reaches");
    assert!(reason.contains("profile `core`"), "{reason}");
    assert!(reason.contains("--tools reaches"), "{reason}");
    assert!(reason.contains("--profile full"), "{reason}");
    assert!(reason.contains("allow = [\"reaches\"]"), "{reason}");
}
