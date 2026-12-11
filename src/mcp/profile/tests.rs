//! Profile selection: the client default, the flags, and the config file, in
//! that order of increasing precedence.

use super::{McpClient, McpToolFlags, Profile, ProfileSource, ToolSelection};
use crate::config::{McpToolConfig, ToolFilter};
use crate::mcp::registry::TOOLS;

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
fn clients_are_identified_by_their_initialize_names() {
    for (name, client) in [
        ("claude-code", McpClient::ClaudeCode),
        ("codex-mcp-client", McpClient::Codex),
        ("omp-coding-agent", McpClient::Omp),
        ("cursor-vscode", McpClient::Cursor),
        ("Visual Studio Code", McpClient::VsCode),
        ("Visual Studio Code - Insiders", McpClient::VsCode),
        ("opencode", McpClient::OpenCode),
        ("github-copilot-cli", McpClient::CopilotCli),
        ("some-new-host", McpClient::Other),
    ] {
        assert_eq!(McpClient::from_client_name(name), client, "{name}");
    }
}

#[test]
fn the_client_default_applies_when_nothing_else_selects_a_profile() {
    let none = McpToolConfig::default();
    let cases = [
        (McpClient::ClaudeCode, Profile::Standard),
        (McpClient::Omp, Profile::Full),
        (McpClient::Codex, Profile::Core),
        (McpClient::Cursor, Profile::Core),
        (McpClient::VsCode, Profile::Core),
        (McpClient::Other, Profile::Core),
    ];
    for (client, profile) in cases {
        let selection = ToolSelection::resolve(&none, &McpToolFlags::default(), client);
        assert_eq!(selection.profile, profile, "{client:?}");
        assert_eq!(selection.source, ProfileSource::Client(client));
    }
}

#[test]
fn the_flag_wins_over_the_client_and_the_config_wins_over_the_flag() {
    let flagged = ToolSelection::resolve(
        &McpToolConfig::default(),
        &flags(Some("full"), &[]),
        McpClient::Codex,
    );
    assert_eq!(flagged.profile, Profile::Full);
    assert_eq!(flagged.source, ProfileSource::Flag);

    let configured = ToolSelection::resolve(
        &config(Some("core"), &[], &[]),
        &flags(Some("full"), &[]),
        McpClient::ClaudeCode,
    );
    assert_eq!(configured.profile, Profile::Core);
    assert_eq!(configured.source, ProfileSource::Config);
}

#[test]
fn an_unknown_profile_name_falls_through_to_the_next_source() {
    let selection = ToolSelection::resolve(
        &config(Some("everything"), &[], &[]),
        &flags(Some("STANDARD"), &[]),
        McpClient::Codex,
    );
    assert_eq!(selection.profile, Profile::Standard);
    assert_eq!(selection.source, ProfileSource::Flag);
}

#[test]
fn profiles_nest_and_full_lists_every_tool() {
    let none = McpToolConfig::default();
    let of =
        |profile: &str| ToolSelection::resolve(&none, &flags(Some(profile), &[]), McpClient::Other);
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
        McpClient::Codex,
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
        McpClient::Codex,
    );
    assert!(selection.enables("list_files"));
    assert!(
        !selection.enables("call_path"),
        "the flag filter does not apply"
    );
    assert!(!selection.enables("rename_symbol") && !selection.enables("undo_edit"));
    assert_eq!(selection.source, ProfileSource::Client(McpClient::Codex));
}

#[test]
fn the_refusal_of_a_hidden_tool_names_every_way_to_enable_it() {
    let selection = ToolSelection::resolve(
        &McpToolConfig::default(),
        &McpToolFlags::default(),
        McpClient::Codex,
    );
    let reason = selection.disabled_reason("reaches");
    assert!(reason.contains("profile `core`"), "{reason}");
    assert!(reason.contains("--tools reaches"), "{reason}");
    assert!(reason.contains("--profile full"), "{reason}");
    assert!(reason.contains("allow = [\"reaches\"]"), "{reason}");
}
