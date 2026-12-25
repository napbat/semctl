//! The registry is the one list of tools: these tests hold it, the router, and
//! the description documents together.

use std::collections::BTreeSet;

use super::{TOOLS, ToolEffect, spec};
use crate::mcp::presentation::{Preload, Presentation};
use crate::mcp::tools;

/// The longest tool description. `code` carries its self-contained ~440-token
/// DSL manual inline so the model can call it immediately without reading a
/// separate skill document.
const MAX_DESCRIPTION_CHARS: usize = 2_000;

#[test]
fn the_registry_and_the_router_hold_the_same_tools() {
    let routed: BTreeSet<String> = tools::router()
        .list_all()
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect();
    let registered: BTreeSet<String> = TOOLS.iter().map(|spec| spec.name.to_string()).collect();
    assert_eq!(routed, registered);
    assert_eq!(
        registered,
        BTreeSet::from(["code".into(), "index_codebase".into(), "refactor".into()])
    );
}

#[test]
fn every_description_is_compact_imperative_and_says_what_it_returns() {
    for spec in TOOLS {
        let doc = spec.doc.trim();
        let chars = doc.chars().count();
        assert!(!doc.is_empty(), "{} has no description", spec.name);
        assert!(
            chars <= MAX_DESCRIPTION_CHARS,
            "the description of {} has {chars} characters; limit is {MAX_DESCRIPTION_CHARS}",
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
fn only_code_is_preloaded_and_read_only() {
    let preloaded: Vec<&str> = TOOLS
        .iter()
        .filter(|spec| spec.preload)
        .map(|spec| spec.name)
        .collect();
    assert_eq!(preloaded, ["code"]);
    assert_eq!(spec("code").expect("code").effect, ToolEffect::ReadOnly);
    assert_eq!(
        spec("index_codebase").expect("index_codebase").effect,
        ToolEffect::Index
    );
    assert_eq!(
        spec("refactor").expect("refactor").effect,
        ToolEffect::Write
    );
    assert!(spec("no_such_tool").is_none());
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
    assert_eq!(loads("code", &preloading), Some(true.into()));
    assert_eq!(loads("code", &Presentation::UNKNOWN), None);
    assert_eq!(loads("index_codebase", &preloading), None);
}
