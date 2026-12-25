//! `SubagentStart`: steer a new subagent to semctx.
//!
//! A subagent starts with a fresh context. It never saw `SessionStart`, so it
//! does not know that the repository is indexed. The steer is local: the
//! checkout lookup reads the codebase cache.

use super::Handled;
use super::checkout::local_checkout;
use super::event::Event;
use super::message::Steer;
use super::trace::Outcome;

/// Answer one `SubagentStart` event.
pub(super) fn subagent_steer(event: &Event) -> Handled {
    let Some(calls) = &event.calls else {
        return Handled::outcome(Outcome::Unavailable);
    };
    if local_checkout(&event.cwd).is_none() {
        return Handled::outcome(Outcome::NotIndexed);
    }
    Handled::emit(steer_text(&event.steer(calls)), Outcome::Steered)
}

fn steer_text(steer: &Steer) -> String {
    let code = steer.qualified("code");
    format!(
        "semctl indexes this repository. For repository evidence that your task does \
         not supply, use {code} for concepts, declarations, callers, references, \
         implementations, file outlines, and regex sweeps in one call. {} Local Read/Grep \
         fits a known path and current bytes.",
        steer.call_note()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::hook::event::ToolCalls;
    use crate::mcp::presentation::Presentation;

    #[test]
    fn the_steer_names_code_as_the_session_calls_it() {
        for (prefix, shell) in [("mcp__semctx__", false), ("", false), ("mcp-semctx ", true)] {
            let steer = Steer::new(ToolCalls::stated(prefix, shell), &Presentation::UNKNOWN);
            let text = steer_text(&steer);
            assert!(
                text.contains(&format!("`{prefix}code`")),
                "{prefix}: {text}"
            );
        }
    }
}
