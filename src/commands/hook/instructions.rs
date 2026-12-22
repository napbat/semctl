//! Deliver the server manual once per context segment through lifecycle hooks.

use super::event::{Event, Moment};
use super::{debug, state};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Ensure,
    ResetAndEnsure,
    Reset,
}

fn delivery_action(event: &Event) -> Option<Action> {
    let action = match event.moment {
        Moment::SessionStart { cleared: true } => Action::ResetAndEnsure,
        Moment::SessionStart { cleared: false } | Moment::Prompt(_) => Action::Ensure,
        _ => return None,
    };
    // A subagent gets the steer of `SubagentStart`; its prompt and a reset of
    // its context do not bring the manual into it.
    let ensures = event.calls.is_some() && !event.subagent;
    match (action, ensures) {
        (Action::Ensure, false) => None,
        (Action::ResetAndEnsure, false) => Some(Action::Reset),
        _ => Some(action),
    }
}

/// Run after context retrieval so a network timeout cannot consume the delivery flag.
pub(super) async fn context(event: &Event) -> Option<String> {
    let action = delivery_action(event)?;
    let calls = event.calls.as_ref()?;
    if event.session.is_empty() {
        return None;
    }
    let session_id = event.session.clone();
    let cleanup = matches!(event.moment, Moment::SessionStart { .. });
    let claimed = tokio::task::spawn_blocking(move || {
        let store = state::Store::default_store();
        let claimed = claim(&store, &session_id, action);
        if cleanup {
            store.cleanup();
        }
        claimed
    })
    .await
    .unwrap_or_else(|error| {
        // Guidance is advisory. A failed task must not break the session.
        debug(format_args!(
            "server instruction state task failed: {error}"
        ));
        false
    });
    claimed.then(|| event.steer(calls).manual())
}

/// Whether this run delivers the manual. Only one run does for each context
/// segment.
fn claim(store: &state::Store, session_id: &str, action: Action) -> bool {
    let Some(_lock) = store.try_lock(session_id) else {
        return false;
    };
    let mut state = store.load(session_id);
    if action != Action::Ensure {
        state.reset_segment();
    }
    let emit = action != Action::Reset && !state.server_instructions_emitted;
    if emit {
        state.server_instructions_emitted = true;
    }
    if (emit || action != Action::Ensure)
        && let Err(error) = store.try_save(session_id, &state)
    {
        // Without durable deduplication, every prompt could repeat the manual.
        debug(format_args!(
            "server instruction state save failed: {error}"
        ));
        return false;
    }
    emit
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::hook::event::ToolCalls;

    const STARTED: Moment = Moment::SessionStart { cleared: false };
    const CLEARED: Moment = Moment::SessionStart { cleared: true };

    #[test]
    fn unavailable_tools_preserve_resets_and_later_manual_delivery() {
        let directory = tempfile::tempdir().unwrap();
        let store = state::Store::with_dir(directory.path().to_path_buf());
        let event = |moment: Moment, mounted: bool| Event {
            calls: mounted.then(|| ToolCalls::new("")),
            ..Event::for_test(moment)
        };
        let delivers = |event: &Event| {
            delivery_action(event).is_some_and(|action| claim(&store, "session", action))
        };
        let prompt = || Moment::Prompt("where is auth".into());

        assert!(delivery_action(&event(STARTED, false)).is_none());
        assert!(delivers(&event(STARTED, true)));

        assert!(!delivers(&event(CLEARED, false)));
        assert!(!store.load("session").server_instructions_emitted);
        assert!(delivery_action(&event(prompt(), false)).is_none());

        assert!(delivers(&event(prompt(), true)));
        assert!(!delivers(&event(prompt(), true)));
    }

    #[test]
    fn a_subagent_gets_no_manual_but_keeps_its_resets() {
        let action = |moment: Moment, subagent: bool| {
            delivery_action(&Event {
                subagent,
                ..Event::for_test(moment)
            })
        };
        let prompt = || Moment::Prompt(String::new());

        assert!(action(prompt(), true).is_none());
        assert!(action(STARTED, true).is_none());
        assert!(action(CLEARED, true) == Some(Action::Reset));
        assert!(action(prompt(), false) == Some(Action::Ensure));
    }

    #[test]
    fn concurrent_claims_emit_the_manual_once() {
        let directory = tempfile::tempdir().unwrap();
        let store = state::Store::with_dir(directory.path().to_path_buf());
        let barrier = std::sync::Barrier::new(4);
        let emitted = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        claim(&store, "session", Action::Ensure)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .filter(|claimed| *claimed)
                .count()
        });
        assert_eq!(emitted, 1);
        assert!(store.load("session").server_instructions_emitted);
    }

    #[test]
    fn contended_claim_retries_without_consuming_delivery() {
        let directory = tempfile::tempdir().unwrap();
        let store = state::Store::with_dir(directory.path().to_path_buf());
        let lock = store.try_lock("session").unwrap();
        assert!(!claim(&store, "session", Action::Ensure));
        assert!(!store.load("session").server_instructions_emitted);
        drop(lock);
        assert!(claim(&store, "session", Action::Ensure));
    }

    #[test]
    fn failed_state_save_does_not_emit_the_manual() {
        let directory = tempfile::tempdir().unwrap();
        let store = state::Store::with_dir(directory.path().to_path_buf());
        store
            .try_save("session", &state::NudgeState::default())
            .unwrap();
        let state_path = std::fs::read_dir(directory.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        std::fs::remove_file(&state_path).unwrap();
        std::fs::create_dir(&state_path).unwrap();
        assert!(!claim(&store, "session", Action::Ensure));
        assert!(!store.load("session").server_instructions_emitted);
        std::fs::remove_dir(state_path).unwrap();
        assert!(claim(&store, "session", Action::Ensure));
    }
}
