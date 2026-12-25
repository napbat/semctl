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
//! - **Neutral events.** `crate::host::lifecycle` reads the payload. Nothing
//!   after it depends on the host.
//! - **Exit 0.** A failure, a timeout, or a panic in an event handler gives
//!   no context. The process still exits 0 and writes nothing but a
//!   well-formed hook-output object to stdout.
//! - **Trace.** Each run appends one record when `SEMCTX_HOOK_TRACE` is set.

use std::panic::AssertUnwindSafe;
use std::task::Poll;
use std::time::Duration;

use super::event::{Event, Moment, ToolUse};
use super::trace::{self, Outcome, Paths};
use super::{
    combine_context, debug, edit_callers, instructions, pretooluse_nudge, rescue,
    session_start_context, state, subagent, user_prompt_context,
};
use crate::cli::Cli;
use crate::host::lifecycle;

const DISABLE_ALL_ENV: &str = "SEMCTX_HOOK_DISABLE";
const DISABLE_EVENTS_ENV: &str = "SEMCTX_HOOK_DISABLE_EVENTS";

/// The time the handler of one event may take. Each budget is below the timeout
/// of the event's `hooks.json` entry. A call of a semctx tool only records
/// compliance, so its entry has the shortest timeout.
fn budget(moment: &Moment) -> Duration {
    Duration::from_millis(match moment {
        Moment::SessionStart { .. } => 7_000,
        Moment::Prompt(_) => 11_000,
        Moment::BeforeTool(ToolUse::Semctx) | Moment::SubagentStart => 1_000,
        Moment::BeforeTool(_) | Moment::AfterTool(_) => 5_000,
        Moment::ToolFailed { .. } => 3_000,
    })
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

/// Answer the hook event on stdin, from the host with the id `host` when the
/// command line names one. Never fails: see the module doc.
pub(super) async fn run(cli: &Cli, host: Option<&str>) {
    if std::env::var_os(DISABLE_ALL_ENV).is_some() {
        return;
    }
    // A panic in a handler must not print a report onto a host's stream.
    std::panic::set_hook(Box::new(|_| {}));
    let Some(event) = read_event(host) else {
        return;
    };
    let name = event.moment.name();
    let disabled = std::env::var(DISABLE_EVENTS_ENV).unwrap_or_default();
    let handled = if event_disabled(name, &disabled) {
        Handled::outcome(Outcome::Disabled)
    } else {
        let budget = budget(&event.moment);
        match tokio::time::timeout(budget, isolated(dispatch(cli, &event))).await {
            Ok(Some(handled)) => handled,
            Ok(None) => {
                debug(format_args!("{name}: the handler panicked"));
                Handled::default()
            }
            Err(_) => {
                debug(format_args!("{name}: over its budget of {budget:?}"));
                Handled::outcome(Outcome::TimedOut)
            }
        }
    };
    // Claim manual delivery after network work. Tool events cannot claim the
    // manual.
    let shared = if handled.outcome == Some(Outcome::Disabled) {
        None
    } else {
        instructions::context(&event).await
    };
    let text = combine_context(shared, handled.context);
    let emitted = text.as_deref().is_some_and(|text| emit(&event, text));
    trace::record(&event, handled.outcome, handled.paths, emitted);
}

/// Whether `SEMCTX_HOOK_DISABLE_EVENTS` (`list`) names `event`.
fn event_disabled(event: &str, list: &str) -> bool {
    list.split(',')
        .map(str::trim)
        .any(|name| !name.is_empty() && name.eq_ignore_ascii_case(event))
}

async fn dispatch(cli: &Cli, event: &Event) -> Handled {
    match &event.moment {
        Moment::SessionStart { .. } => {
            let store = state::Store::default_store();
            Handled {
                context: session_start_context(cli, event, &store).await,
                ..Handled::default()
            }
        }
        Moment::Prompt(prompt) => Handled {
            context: user_prompt_context(cli, event, prompt).await,
            ..Handled::default()
        },
        Moment::BeforeTool(tool) => {
            let (context, outcome) = pretooluse_nudge(cli, event, tool).await;
            Handled {
                context,
                outcome: Some(outcome),
                paths: Paths::default(),
            }
        }
        Moment::AfterTool(ToolUse::Edit(files)) => {
            edit_callers::edit_callers(cli, event, files).await
        }
        Moment::AfterTool(_) => Handled::outcome(Outcome::NotEdit),
        Moment::ToolFailed { tool, error } => {
            rescue::path_rescue(cli, tool, error, &event.cwd).await
        }
        Moment::SubagentStart => subagent::subagent_steer(event),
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

fn read_event(host: Option<&str>) -> Option<Event> {
    use std::io::Read;
    let mut payload = String::new();
    std::io::stdin().read_to_string(&mut payload).ok()?;
    let is_set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    lifecycle::read(&payload, host, &is_set)
}

fn emit(event: &Event, context: &str) -> bool {
    use std::io::Write;
    let Some(s) = lifecycle::reply(event, context) else {
        return false;
    };
    // Ignore a broken pipe (the host closing the hook's stdout early): a
    // `println!` would panic and exit nonzero, breaking the never-break
    // contract. A failed write just means no context this call.
    let _ = writeln!(std::io::stdout().lock(), "{s}");
    true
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
            for entry in entries.as_array().expect("matcher groups") {
                // The first tool that the matcher selects.
                let tool = entry["matcher"]
                    .as_str()
                    .and_then(|matcher| matcher.split('|').next())
                    .unwrap_or_default()
                    .replace(".*", "code");
                let payload = serde_json::json!({"hook_event_name": name, "tool_name": tool});
                let event = lifecycle::read(&payload.to_string(), None, &|_| false)
                    .unwrap_or_else(|| panic!("{name} has no handler"));
                let budget = budget(&event.moment);
                let timeout = entry["hooks"][0]["timeout"]
                    .as_u64()
                    .expect("every entry has a timeout");
                assert!(
                    budget < Duration::from_secs(timeout),
                    "{name}: budget {budget:?} is not below the {timeout} s timeout"
                );
            }
        }
    }
}
