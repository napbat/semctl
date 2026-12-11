//! Opt-in record of hook decisions for `semctl hook stats`, host-integration
//! tests, and debugging.
//!
//! When `SEMCTX_HOOK_TRACE` names a file, each `semctl hook` run appends one
//! JSON line to it. A record holds the event, the host, the tool name, the
//! session id, the decision, and whether the hook emitted context. A path
//! that a decision is about is kept only as a short one-way hash, so `stats`
//! can match a path rescue with a later edit of the same file. A record never
//! holds prompt text, tool input, paths, or context text, so a trace file
//! cannot leak private source.

use std::io::Write;

use serde::{Deserialize, Serialize};

use super::HookInput;

pub(super) const TRACE_ENV: &str = "SEMCTX_HOOK_TRACE";

/// The decision that one hook run reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Outcome {
    /// A kill switch silences this event.
    Disabled,
    /// The run did not finish within the budget of its event.
    TimedOut,
    /// The host sent no session id or no turn id.
    MissingIdentity,
    /// The call is a semctx MCP tool. The hook recorded compliance.
    SemctxUse,
    /// The call is not a built-in search.
    NotSearch,
    /// The search targets one file.
    SingleFile,
    /// The search or the edit targets a path outside the repository.
    OutsideRepo,
    /// A parallel hook process holds the session lock.
    LockContended,
    /// Recent semctx use suppresses the reminder.
    ComplianceCooled,
    /// The hook counted the search. Dedup, grace, cooldown, or the cap kept it silent.
    Counted,
    /// A reminder was due, but semctl is logged out, unindexed, or unreachable.
    Unavailable,
    /// A reminder was due, but the session lists none of the tools it names.
    NoVisibleTool,
    /// The hook emitted a reminder.
    Nudged,
    /// The working directory is not a checkout that semctl has indexed.
    NotIndexed,
    /// The hook steered a starting subagent to semctx.
    Steered,
    /// The failure is not a missing path of a file tool.
    NotPathFailure,
    /// No indexed file has the file name of the missing path.
    NoIndexedMatch,
    /// Too many indexed files have that file name to name one.
    Ambiguous,
    /// The hook named the indexed file for a missing path.
    PathRescued,
    /// The tool call is not a file edit.
    NotEdit,
    /// The edit touched no indexed declaration.
    NoEditedSymbols,
    /// The edited declarations have no callers in other files, or the session
    /// already heard about them.
    NoOutsideCallers,
    /// The hook named the callers of the edited declarations.
    CallersNoted,
}

/// One trace line. `stats` reads the same type back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Record {
    pub(super) event: String,
    pub(super) host: String,
    pub(super) tool: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(super) session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) outcome: Option<Outcome>,
    pub(super) context: bool,
    /// The hash of the file that the tool call names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) target: Option<String>,
    /// The hash of the file that a path rescue named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) suggested: Option<String>,
}

/// The path facts of one decision, as hashes. See [`path_hash`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Paths {
    pub(super) target: Option<String>,
    pub(super) suggested: Option<String>,
}

/// A short one-way hash of a checkout-relative path. It matches equal paths
/// and reveals nothing about a path.
pub(super) fn path_hash(relative: &str) -> String {
    let mut hex = blake3::hash(relative.as_bytes()).to_hex().to_string();
    hex.truncate(16);
    hex
}

/// Append one record when tracing is enabled. Tracing is best effort: a trace
/// failure must not break the agent session, so write errors are discarded.
pub(super) fn record(input: &HookInput, outcome: Option<Outcome>, paths: Paths, context: bool) {
    let Some(path) = std::env::var_os(TRACE_ENV).filter(|path| !path.is_empty()) else {
        return;
    };
    let record = Record {
        event: input.hook_event_name.clone(),
        host: input.host.clone(),
        tool: input.tool_name.clone(),
        session: input.session_id.clone(),
        outcome,
        context,
        target: paths.target,
        suggested: paths.suggested,
    };
    let Ok(mut line) = serde_json::to_vec(&record) else {
        return;
    };
    line.push(b'\n');
    // One append write per record keeps parallel hook processes from
    // interleaving partial lines.
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(&line));
}
