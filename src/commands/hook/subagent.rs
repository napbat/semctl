//! `SubagentStart`: steer a new subagent to semctx.
//!
//! A subagent starts with a fresh context. It never saw `SessionStart`, so it
//! does not know that the repository is indexed. The steer is local: the
//! checkout lookup reads the codebase cache, and the copy names only the
//! tools that the session lists.

use super::Handled;
use super::checkout::local_checkout;
use super::event::Event;
use super::message::Steer;
use super::trace::Outcome;
use crate::mcp::steering::join_clauses;

/// Answer one `SubagentStart` event.
pub(super) fn subagent_steer(event: &Event) -> Handled {
    let Some(calls) = &event.calls else {
        return Handled::outcome(Outcome::Unavailable);
    };
    if local_checkout(&event.cwd).is_none() {
        return Handled::outcome(Outcome::NotIndexed);
    }
    match steer_text(&event.steer(calls)) {
        Some(text) => Handled::emit(text, Outcome::Steered),
        None => Handled::outcome(Outcome::NoVisibleTool),
    }
}

fn steer_text(steer: &Steer) -> Option<String> {
    let clauses: Vec<String> = [
        (
            &["search_codebase"][..],
            "for a concept or an unknown location",
        ),
        (
            &["find_definition", "find_references"][..],
            "for a known symbol",
        ),
        (&["who_calls"][..], "for callers"),
        (&["file_context"][..], "before you edit a file"),
        (&["grep"][..], "for every match of a literal"),
    ]
    .into_iter()
    .filter_map(|(tools, purpose)| {
        steer
            .qualified(tools)
            .map(|names| format!("{names} {purpose}"))
    })
    .collect();
    let route = join_clauses(&clauses)?;
    Some(format!(
        "semctl indexes this repository. For repository evidence that your task does \
         not supply, use {route}. {} Local Read/Grep fits a known path and current bytes.",
        steer.call_note()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::hook::event::ToolCalls;
    use crate::config::McpToolConfig;
    use crate::mcp::presentation::Presentation;
    use crate::mcp::profile::{McpToolFlags, ToolSelection};

    #[test]
    fn the_steer_names_the_discovery_tools_of_a_full_session() {
        let text = steer_text(&Steer::full()).expect("tools listed");

        for tool in [
            "search_codebase",
            "find_definition",
            "who_calls",
            "file_context",
            "grep",
        ] {
            assert!(
                text.contains(&format!("`mcp__semctx__{tool}`")),
                "{tool}: {text}"
            );
        }
    }

    #[test]
    fn the_steer_names_only_the_tools_of_the_host_profile() {
        let selection = ToolSelection::resolve(
            &McpToolConfig {
                profile: Some("core".into()),
                tools: Some(crate::config::ToolFilter {
                    allow: Vec::new(),
                    deny: vec!["who_calls".into()],
                }),
            },
            &McpToolFlags::default(),
            &Presentation::UNKNOWN,
        );
        let calls = ToolCalls::new("mcp__semctx__");
        let steer = Steer::new(calls, selection, &Presentation::UNKNOWN);

        let text = steer_text(&steer).expect("core lists search tools");

        assert!(!text.contains("who_calls"), "{text}");
        assert!(text.contains("`mcp__semctx__search_codebase`"), "{text}");
    }
}
