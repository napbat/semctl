//! The one runner of every hook event.
//!
//! Every event passes through [`run`], so the same rules hold for all of
//! them:
//!
//! - **Kill switches.** `SEMCTX_HOOK_DISABLE` silences every event.
//!   `SEMCTX_HOOK_DISABLE_EVENTS` names events to silence, separated by
//!   commas, such as `PostToolUse,SubagentStart`. `SEMCTX_NUDGE_DISABLE`
//!   silences only the `PreToolUse` reminder.
//! - **Budgets.** Each event has a budget below the timeout of its entry in
//!   `hooks.json`, so the hook answers before the host gives up on it.
//! - **Exit 0.** A failure, a timeout, or a panic in an event handler gives
//!   no context. The process still exits 0 and writes nothing but a
//!   well-formed hook-output object to stdout.
//! - **Trace.** Each run appends one record when `SEMCTX_HOOK_TRACE` is set.

use std::panic::AssertUnwindSafe;
use std::task::Poll;
use std::time::Duration;

use serde::Serialize;

use super::trace::{self, Outcome, Paths};
use super::{
    HookInput, combine_context, debug, edit_callers, instructions, is_semctx_tool_name,
    pretooluse_nudge, rescue, session_start_context, state, subagent, user_prompt_context,
};
use crate::cli::Cli;

const DISABLE_ALL_ENV: &str = "SEMCTX_HOOK_DISABLE";
const DISABLE_EVENTS_ENV: &str = "SEMCTX_HOOK_DISABLE_EVENTS";

/// The events that the hook answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HookEvent {
    SessionStart,
    UserPromptSubmit,
    PreToolUse,
    PostToolUse,
    PostToolUseFailure,
    SubagentStart,
    /// Accepted for compatibility: it resets the manual delivery state.
    PostCompact,
    Other,
}

impl HookEvent {
    pub(super) fn parse(name: &str) -> Self {
        match name {
            "SessionStart" => Self::SessionStart,
            "UserPromptSubmit" => Self::UserPromptSubmit,
            "PreToolUse" => Self::PreToolUse,
            "PostToolUse" => Self::PostToolUse,
            "PostToolUseFailure" => Self::PostToolUseFailure,
            "SubagentStart" => Self::SubagentStart,
            "PostCompact" => Self::PostCompact,
            _ => Self::Other,
        }
    }

    /// The time the handler of this event may take. Each budget is below the
    /// timeout of the event's `hooks.json` entry. A semctx MCP call only
    /// records compliance, so its entry has the shortest timeout.
    pub(super) fn budget(self, semctx_tool: bool) -> Duration {
        let millis = match self {
            Self::SessionStart => 7_000,
            Self::UserPromptSubmit => 11_000,
            Self::PreToolUse if semctx_tool => 1_000,
            Self::PreToolUse | Self::PostToolUse => 5_000,
            Self::PostToolUseFailure => 3_000,
            Self::SubagentStart | Self::PostCompact | Self::Other => 1_000,
        };
        Duration::from_millis(millis)
    }
}

/// What one handler decided.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Handled {
    pub(super) context: Option<String>,
    pub(super) outcome: Option<Outcome>,
    pub(super) paths: Paths,
}

impl Handled {
    pub(super) fn outcome(outcome: Outcome) -> Self {
        Self {
            outcome: Some(outcome),
            ..Self::default()
        }
    }

    pub(super) fn emit(context: String, outcome: Outcome) -> Self {
        Self {
            context: Some(context),
            outcome: Some(outcome),
            paths: Paths::default(),
        }
    }

    pub(super) fn with_paths(self, paths: Paths) -> Self {
        Self { paths, ..self }
    }
}

/// The hook's stdout. Its only field is the model-visible context.
#[derive(Serialize)]
pub(super) struct HookOutput {
    #[serde(rename = "hookSpecificOutput", skip_serializing_if = "Option::is_none")]
    pub(super) hook_specific_output: Option<HookSpecific>,
}

#[derive(Serialize)]
pub(super) struct HookSpecific {
    #[serde(rename = "hookEventName")]
    pub(super) hook_event_name: String,
    #[serde(rename = "additionalContext")]
    pub(super) additional_context: String,
}

/// Answer the hook event on stdin. Never fails: see the module doc.
pub(super) async fn run(cli: &Cli) {
    if std::env::var_os(DISABLE_ALL_ENV).is_some() {
        return;
    }
    // A panic in a handler must not print a report onto a host's stream.
    std::panic::set_hook(Box::new(|_| {}));
    let Some(input) = read_input() else {
        return;
    };
    let event = HookEvent::parse(&input.hook_event_name);
    let disabled = std::env::var(DISABLE_EVENTS_ENV).unwrap_or_default();
    let handled = if event_disabled(&input.hook_event_name, &disabled) {
        Handled::outcome(Outcome::Disabled)
    } else {
        let budget = event.budget(is_semctx_tool_name(&input.tool_name));
        match tokio::time::timeout(budget, isolated(dispatch(cli, &input, event))).await {
            Ok(Some(handled)) => handled,
            Ok(None) => {
                debug(format_args!("{event:?}: the handler panicked"));
                Handled::default()
            }
            Err(_) => {
                debug(format_args!("{event:?}: over its budget of {budget:?}"));
                Handled::outcome(Outcome::TimedOut)
            }
        }
    };
    // Claim manual delivery after network work. Tool events cannot claim the
    // manual. PostCompact only resets state because its output schema
    // rejects context.
    let shared = if handled.outcome == Some(Outcome::Disabled) {
        None
    } else {
        instructions::context(&input).await
    };
    let text = combine_context(shared, handled.context);
    if let Some(text) = &text {
        emit(&input, text);
    }
    trace::record(&input, handled.outcome, handled.paths, text.is_some());
}

/// Whether `SEMCTX_HOOK_DISABLE_EVENTS` (`list`) names `event`.
fn event_disabled(event: &str, list: &str) -> bool {
    list.split(',')
        .map(str::trim)
        .any(|name| !name.is_empty() && name.eq_ignore_ascii_case(event))
}

async fn dispatch(cli: &Cli, input: &HookInput, event: HookEvent) -> Handled {
    match event {
        HookEvent::SessionStart => {
            let store = state::Store::default_store();
            Handled {
                context: session_start_context(cli, input, &store).await,
                ..Handled::default()
            }
        }
        HookEvent::UserPromptSubmit => Handled {
            context: user_prompt_context(cli, input).await,
            ..Handled::default()
        },
        HookEvent::PreToolUse => {
            let (context, outcome) = pretooluse_nudge(cli, input).await;
            Handled {
                context,
                outcome: Some(outcome),
                paths: Paths::default(),
            }
        }
        HookEvent::PostToolUse => edit_callers::edit_callers(cli, input, &input.steer()).await,
        HookEvent::PostToolUseFailure => rescue::path_rescue(cli, input).await,
        HookEvent::SubagentStart => subagent::subagent_steer(input, &input.steer()),
        HookEvent::PostCompact | HookEvent::Other => Handled::default(),
    }
}

/// Run `future` to its end, or to its panic: `None` then. The panic hook is
/// silent, so a panic leaves no trace on the host's streams.
async fn isolated<F: Future>(future: F) -> Option<F::Output> {
    let mut future = Box::pin(future);
    std::future::poll_fn(move |context| {
        match std::panic::catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(context))) {
            Ok(Poll::Ready(output)) => Poll::Ready(Some(output)),
            Ok(Poll::Pending) => Poll::Pending,
            Err(_) => Poll::Ready(None),
        }
    })
    .await
}

fn read_input() -> Option<HookInput> {
    use std::io::Read;
    let mut buf = String::new();
    std::io::stdin().read_to_string(&mut buf).ok()?;
    serde_json::from_str(&buf).ok()
}

fn emit(input: &HookInput, context: &str) {
    use std::io::Write;
    let out = hook_output(input, context);
    if let Ok(s) = serde_json::to_string(&out) {
        // Ignore a broken pipe (the host closing the hook's stdout early): a
        // `println!` would panic and exit nonzero, breaking the never-break
        // contract. A failed write just means no context this call.
        let _ = writeln!(std::io::stdout().lock(), "{s}");
    }
}

pub(super) fn hook_output(input: &HookInput, context: &str) -> HookOutput {
    HookOutput {
        hook_specific_output: Some(HookSpecific {
            hook_event_name: input.hook_event_name.clone(),
            additional_context: context.to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_event_list_kill_switch_matches_names_without_case_or_blanks() {
        assert!(event_disabled("PostToolUse", "PostToolUse"));
        assert!(event_disabled(
            "SubagentStart",
            " posttooluse , subagentstart "
        ));
        assert!(!event_disabled("PreToolUse", "PostToolUse,SubagentStart"));
        assert!(!event_disabled("PreToolUse", ""));
        assert!(!event_disabled("PreToolUse", ",,"));
    }

    #[tokio::test]
    async fn a_panicking_handler_gives_no_answer_and_a_finished_one_its_value() {
        let panics = std::future::poll_fn(|_| -> Poll<u8> { panic!("handler failure") });

        assert_eq!(isolated(panics).await, None);
        assert_eq!(isolated(async { 7 }).await, Some(7));
    }

    /// Each event's budget must end the handler before the host's timeout,
    /// or the host kills the hook and the trace record is lost.
    #[test]
    fn every_budget_is_below_its_hooks_json_timeout() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/plugins/semctx/hooks/hooks.json"
        );
        let raw = std::fs::read_to_string(path).expect("read hooks.json");
        let wiring: serde_json::Value = serde_json::from_str(&raw).expect("hooks.json is JSON");
        let events = wiring["hooks"].as_object().expect("a hooks table");
        for (name, entries) in events {
            let event = HookEvent::parse(name);
            assert_ne!(event, HookEvent::Other, "{name} has no handler");
            for entry in entries.as_array().expect("matcher groups") {
                let semctx_tool = entry["matcher"]
                    .as_str()
                    .is_some_and(|matcher| matcher.starts_with("mcp__"));
                let timeout = entry["hooks"][0]["timeout"]
                    .as_u64()
                    .expect("every entry has a timeout");
                assert!(
                    event.budget(semctx_tool) < Duration::from_secs(timeout),
                    "{name}: budget {:?} is not below the {timeout} s timeout",
                    event.budget(semctx_tool)
                );
            }
        }
    }
}
