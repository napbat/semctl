//! `semctl hook stats`: how often each hook fired, and whether the agent
//! acted on what it said.
//!
//! The summary reads the records of a `SEMCTX_HOOK_TRACE` file. A run "fires"
//! when it emits context. The agent "follows through" on a firing when one of
//! the next [`FOLLOW_WINDOW`] records of the same session shows the act that
//! the context asked for:
//!
//! - a path rescue: a later record about the named file, such as its edit;
//! - every other context: a semctx MCP call (`semctx_use`).
//!
//! The hooks see only the tool calls that their matchers select, so a
//! follow-through count is a floor, not an exact count.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Args;
use serde::Serialize;

use super::trace::{Outcome, Record, TRACE_ENV};

/// How many later records of a session can show a follow-through.
const FOLLOW_WINDOW: usize = 5;

#[derive(Debug, Args)]
pub struct StatsArgs {
    /// The trace file. Defaults to `SEMCTX_HOOK_TRACE`.
    #[arg(long)]
    trace: Option<PathBuf>,
    /// Print the summary as JSON.
    #[arg(long)]
    json: bool,
}

/// The summary of one event name.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
struct EventStats {
    runs: u32,
    fired: u32,
    followed: u32,
    outcomes: BTreeMap<String, u32>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
struct Summary {
    records: u32,
    sessions: u32,
    /// Lines that are not trace records.
    skipped: u32,
    events: BTreeMap<String, EventStats>,
}

pub(super) fn run(args: &StatsArgs) -> Result<()> {
    let path = match &args.trace {
        Some(path) => path.clone(),
        None => match std::env::var_os(TRACE_ENV).filter(|path| !path.is_empty()) {
            Some(path) => PathBuf::from(path),
            None => bail!(
                "no trace file: pass --trace, or set {TRACE_ENV} for the agent sessions to \
                 record"
            ),
        },
    };
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("read the hook trace {}", path.display()))?;
    let summary = summarize(&text);
    if args.json {
        let rendered =
            serde_json::to_string_pretty(&summary).context("render the hook stats as JSON")?;
        println!("{rendered}");
    } else {
        print!("{}", render(&summary));
    }
    Ok(())
}

/// Read the records of a trace. A line that is not a record is counted and
/// skipped: a trace that a crash cut short still has its other lines.
fn summarize(text: &str) -> Summary {
    let mut summary = Summary::default();
    let mut records: Vec<Record> = Vec::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        match serde_json::from_str::<Record>(line) {
            Ok(record) => records.push(record),
            Err(_) => summary.skipped += 1,
        }
    }
    summary.records = u32::try_from(records.len()).unwrap_or(u32::MAX);

    let mut by_session: BTreeMap<&str, Vec<&Record>> = BTreeMap::new();
    for record in &records {
        by_session.entry(&record.session).or_default().push(record);
    }
    summary.sessions =
        u32::try_from(by_session.keys().filter(|id| !id.is_empty()).count()).unwrap_or(u32::MAX);

    for session in by_session.values() {
        for (index, record) in session.iter().enumerate() {
            let stats = summary.events.entry(record.event.clone()).or_default();
            stats.runs += 1;
            let outcome = record
                .outcome
                .map_or_else(|| "none".to_string(), outcome_name);
            *stats.outcomes.entry(outcome).or_default() += 1;
            if !record.context {
                continue;
            }
            stats.fired += 1;
            // Without a session id, later records cannot be tied to this one.
            if record.session.is_empty() {
                continue;
            }
            let later = session.iter().skip(index + 1).take(FOLLOW_WINDOW);
            if followed(record, later) {
                stats.followed += 1;
            }
        }
    }
    summary
}

fn followed<'a>(fired: &Record, mut later: impl Iterator<Item = &'a &'a Record>) -> bool {
    match &fired.suggested {
        Some(suggested) => later.any(|record| {
            record.target.as_ref() == Some(suggested) && record.event != "PostToolUseFailure"
        }),
        None => later.any(|record| record.outcome == Some(Outcome::SemctxUse)),
    }
}

/// The serde name of an outcome: the one name it has in the trace and here.
fn outcome_name(outcome: Outcome) -> String {
    match serde_json::to_value(outcome) {
        Ok(serde_json::Value::String(name)) => name,
        _ => "unknown".to_string(),
    }
}

fn render(summary: &Summary) -> String {
    let mut out = String::new();
    writeln!(
        out,
        "semctl hook stats: {} records, {} sessions",
        summary.records, summary.sessions
    )
    .expect("writing to a String cannot fail");
    if summary.skipped > 0 {
        writeln!(
            out,
            "skipped {} lines that are not records",
            summary.skipped
        )
        .expect("writing to a String cannot fail");
    }
    writeln!(
        out,
        "\n{:<20} {:>6} {:>6} {:>16}",
        "event", "runs", "fired", "follow-through"
    )
    .expect("writing to a String cannot fail");
    for (event, stats) in &summary.events {
        let follow = if stats.fired == 0 {
            "-".to_string()
        } else {
            format!(
                "{}/{} ({}%)",
                stats.followed,
                stats.fired,
                stats.followed * 100 / stats.fired
            )
        };
        writeln!(
            out,
            "{event:<20} {:>6} {:>6} {follow:>16}",
            stats.runs, stats.fired
        )
        .expect("writing to a String cannot fail");
    }
    out.push_str("\noutcomes:\n");
    for (event, stats) in &summary.events {
        let outcomes: Vec<String> = stats
            .outcomes
            .iter()
            .map(|(outcome, count)| format!("{outcome} {count}"))
            .collect();
        writeln!(out, "  {event}: {}", outcomes.join(", "))
            .expect("writing to a String cannot fail");
    }
    writeln!(
        out,
        "\nfollow-through: within the next {FOLLOW_WINDOW} recorded events of the session, a \
         semctx tool call, or for a path rescue an event on the named file. Counts are floors."
    )
    .expect("writing to a String cannot fail");
    out
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn lines(records: &[Value]) -> String {
        records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn pre(session: &str, outcome: &str, context: bool) -> Value {
        json!({"event": "PreToolUse", "host": "claude", "tool": "Grep", "session": session,
               "outcome": outcome, "context": context})
    }

    #[test]
    fn a_nudge_followed_by_a_semctx_call_counts_as_followed() {
        let text = lines(&[
            pre("a", "nudged", true),
            pre("a", "counted", false),
            pre("a", "semctx_use", false),
            pre("b", "nudged", true),
            pre("b", "counted", false),
        ]);

        let summary = summarize(&text);

        let stats = &summary.events["PreToolUse"];
        assert_eq!((stats.runs, stats.fired, stats.followed), (5, 2, 1));
        assert_eq!(stats.outcomes["nudged"], 2);
        assert_eq!(summary.sessions, 2);
    }

    #[test]
    fn a_semctx_call_past_the_window_or_in_another_session_does_not_count() {
        let mut records = vec![pre("a", "nudged", true)];
        records.extend((0..FOLLOW_WINDOW).map(|_| pre("a", "counted", false)));
        records.push(pre("a", "semctx_use", false));
        records.push(pre("b", "semctx_use", false));

        let summary = summarize(&lines(&records));

        assert_eq!(summary.events["PreToolUse"].followed, 0);
    }

    #[test]
    fn a_path_rescue_is_followed_by_an_edit_of_the_named_file() {
        let rescue = |suggested: &str| {
            json!({"event": "PostToolUseFailure", "host": "claude", "tool": "Read",
                   "session": "a", "outcome": "path_rescued", "context": true,
                   "target": "missing", "suggested": suggested})
        };
        let edit = |target: &str| {
            json!({"event": "PostToolUse", "host": "claude", "tool": "Edit", "session": "a",
                   "outcome": "no_outside_callers", "context": false, "target": target})
        };
        let text = lines(&[rescue("h1"), edit("h1"), rescue("h2"), edit("other")]);

        let summary = summarize(&text);

        let stats = &summary.events["PostToolUseFailure"];
        assert_eq!((stats.fired, stats.followed), (2, 1));
    }

    #[test]
    fn broken_lines_are_skipped_and_the_render_names_each_event() {
        let text = format!("{}\nnot json\n", lines(&[pre("a", "nudged", true)]));

        let summary = summarize(&text);
        let rendered = render(&summary);

        assert_eq!(summary.skipped, 1);
        assert!(rendered.contains("PreToolUse"), "{rendered}");
        assert!(rendered.contains("0/1 (0%)"), "{rendered}");
        assert!(rendered.contains("nudged 1"), "{rendered}");
    }
}
