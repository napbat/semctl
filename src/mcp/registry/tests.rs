//! The registry is the one list of tools: these tests hold it, the router, and
//! the description documents together.

use std::collections::BTreeSet;

use super::{TOOLS, ToolEffect, spec};
use crate::mcp::presentation::{Preload, Presentation};
use crate::mcp::profile::Profile;
use crate::mcp::tools;

/// The longest tool description. A host sends every listed description with
/// every model request, so routing prose belongs in the server instructions.
const MAX_DESCRIPTION_CHARS: usize = 500;

#[test]
fn the_registry_and_the_router_hold_the_same_tools() {
    let routed: BTreeSet<String> = tools::router()
        .list_all()
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect();
    let registered: BTreeSet<String> = TOOLS.iter().map(|spec| spec.name.to_string()).collect();
    assert_eq!(routed, registered);
    assert_eq!(registered.len(), TOOLS.len(), "a tool is registered twice");
}

#[test]
fn every_description_is_short_imperative_and_says_what_it_returns() {
    for spec in TOOLS {
        let doc = spec.doc.trim();
        let chars = doc.chars().count();
        assert!(!doc.is_empty(), "{} has no description", spec.name);
        assert!(
            chars <= MAX_DESCRIPTION_CHARS,
            "the description of {} has {chars} characters; the limit is {MAX_DESCRIPTION_CHARS}. \
             Move routing prose to docs/instructions/server.md",
            spec.name
        );
        assert!(
            doc.to_ascii_lowercase().contains("return"),
            "the description of {} must say what it returns",
            spec.name
        );
        let first = doc.split_whitespace().next().unwrap_or_default();
        assert!(
            !matches!(first, "A" | "An" | "The" | "This" | "PRIMARY"),
            "the description of {} must start with a verb, not {first:?}",
            spec.name
        );
        assert!(
            !doc.contains("\n#"),
            "the description of {} has a heading",
            spec.name
        );
    }
}

#[test]
fn the_core_profile_holds_the_lookup_context_lifecycle_and_edit_tools() {
    let core: BTreeSet<&str> = TOOLS
        .iter()
        .filter(|spec| spec.profile == Profile::Core)
        .map(|spec| spec.name)
        .collect();
    let expected: BTreeSet<&str> = [
        "search_codebase",
        "search_symbols",
        "grep",
        "find_definition",
        "find_references",
        "who_calls",
        "file_outline",
        "read_source",
        "file_context",
        "index_codebase",
        "sync_status",
        "rename_symbol",
        "safe_delete_symbol",
        "replace_symbol_body",
        "insert_before_symbol",
        "insert_after_symbol",
        "undo_edit",
    ]
    .into_iter()
    .collect();
    assert_eq!(core, expected);
}

#[test]
fn only_the_edit_tools_change_files_and_have_no_deadline() {
    for spec in TOOLS {
        let edits = matches!(spec.effect, ToolEffect::Edit { .. });
        assert_eq!(edits, spec.group == super::ToolGroup::Edit, "{}", spec.name);
        assert_eq!(spec.unbounded(), edits, "{}", spec.name);
    }
    assert!(spec("index_codebase").is_some_and(|spec| spec.effect == ToolEffect::Index));
    assert!(spec("no_such_tool").is_none());
}

/// A host sends a preloaded schema with every model request, so the
/// preloaded set stays at the tools that answer the most common questions.
#[test]
fn the_preloaded_tools_are_the_four_read_only_core_lookups() {
    let preloaded: Vec<&str> = TOOLS
        .iter()
        .filter(|spec| spec.preload)
        .map(|spec| spec.name)
        .collect();
    assert_eq!(
        preloaded,
        [
            "search_codebase",
            "find_definition",
            "find_references",
            "who_calls"
        ]
    );
    for spec in TOOLS.iter().filter(|spec| spec.preload) {
        assert_eq!(spec.profile, Profile::Core, "{}", spec.name);
        assert_eq!(spec.effect, ToolEffect::ReadOnly, "{}", spec.name);
    }
}

#[test]
fn only_a_preloaded_tool_of_a_preloading_session_carries_the_key() {
    let preloading = Presentation {
        preload: Some(Preload {
            key: "test/load",
            loader: "LoadTool",
        }),
        ..Presentation::UNKNOWN
    };
    let loads = |name: &str, presentation: &Presentation| {
        let tool = tools::router()
            .list_all()
            .into_iter()
            .find(|tool| tool.name == name)
            .unwrap();
        spec(name)
            .unwrap()
            .describe(tool, presentation)
            .meta
            .and_then(|meta| meta.get("test/load").cloned())
    };
    assert_eq!(loads("find_definition", &preloading), Some(true.into()));
    assert_eq!(loads("find_definition", &Presentation::UNKNOWN), None);
    assert_eq!(loads("call_path", &preloading), None);
    assert_eq!(loads("grep", &preloading), None);
}
