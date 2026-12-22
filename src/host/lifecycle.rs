//! The lifecycle payload of a host, read into one [`Event`].
//!
//! `semctl hook` gets one JSON object on stdin and answers with one on stdout.
//! This module is the only one that knows the wire. The names of the events, the
//! tools, and the fields are those that Claude Code and Codex share. An adapter
//! of another host maps its own events to them.
//!
//! A host is identified by `semctl hook --host <id>`, by the `host` field, or by
//! the environment that it gives its hook processes. A host that semctl does not
//! know gets guidance with bare tool names, never with the names of another host.
//!
//! An adapter can state three facts about the session:
//!
//! - `tools.mounted`: `false` when the session has no semctx tools;
//! - `tools.prefix`: the text before the name of a tool in a call;
//! - `tools.shell`: `true` when a call is a shell command.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{HOSTS, Host};
use crate::commands::hook::event::{
    Change, EditedFile, Event, Moment, Search, SearchKind, Shell, ToolCalls, ToolUse,
    names_semctx_tool,
};
use crate::mcp::presentation::Presentation;

/// The fields that semctl uses. Every field has a default, because each event
/// has its own set.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Payload {
    host: String,
    hook_event_name: String,
    session_id: String,
    /// The id of the user turn. A host sends one of the two names.
    prompt_id: String,
    turn_id: String,
    cwd: String,
    /// `sub` in the session of a subagent.
    agent_kind: String,
    /// What started the session: `startup`, `resume`, `clear`, or `compact`.
    source: String,
    prompt: String,
    tool_name: String,
    tool_input: Value,
    error: String,
    tools: SessionTools,
}

/// What an adapter states about the semctx tools of its session.
#[derive(Debug, Deserialize)]
#[serde(default)]
struct SessionTools {
    mounted: bool,
    prefix: Option<String>,
    shell: bool,
}

impl Default for SessionTools {
    fn default() -> Self {
        Self {
            mounted: true,
            prefix: None,
            shell: false,
        }
    }
}

/// What the tools of the wire do. The names match the matchers of
/// `plugins/semctx/hooks/hooks.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Search(SearchKind),
    Shell(Shell),
    /// It replaces text in one file.
    Replace,
    /// It writes one whole file.
    Write,
    /// It applies a patch to several files.
    Patch,
    File,
}

const ROLES: &[(&str, Role)] = &[
    ("Grep", Role::Search(SearchKind::Content)),
    ("Glob", Role::Search(SearchKind::Filename)),
    ("Bash", Role::Shell(Shell::Platform)),
    ("PowerShell", Role::Shell(Shell::PowerShell)),
    ("Edit", Role::Replace),
    ("MultiEdit", Role::Replace),
    ("Write", Role::Write),
    ("apply_patch", Role::Patch),
    ("Read", Role::File),
    ("NotebookEdit", Role::File),
];

/// Read one payload. `named` is the host of the command line, and `is_set` tells
/// whether an environment variable is set. `None` for a payload that is not JSON,
/// and for an event that semctl does not answer.
pub(crate) fn read(
    payload: &str,
    named: Option<&str>,
    is_set: &dyn Fn(&str) -> bool,
) -> Option<Event> {
    let payload: Payload = serde_json::from_str(payload).ok()?;
    let host = host_of(&payload, named, is_set);
    let moment = moment(&payload)?;
    let calls = payload.tools.mounted.then(|| match &payload.tools.prefix {
        Some(prefix) => ToolCalls::stated(prefix, payload.tools.shell),
        None => ToolCalls::new(host.map_or("", |host| host.tool_prefix)),
    });
    Some(Event {
        moment,
        turn: if payload.prompt_id.is_empty() {
            payload.turn_id
        } else {
            payload.prompt_id
        },
        session: payload.session_id,
        cwd: payload.cwd,
        subagent: payload.agent_kind == "sub",
        host: host.map_or("", |host| host.id),
        tool: payload.tool_name,
        presentation: host.map_or(Presentation::UNKNOWN, |host| host.presentation),
        calls,
    })
}

fn host_of(
    payload: &Payload,
    named: Option<&str>,
    is_set: &dyn Fn(&str) -> bool,
) -> Option<&'static Host> {
    let named = named.or_else(|| (!payload.host.is_empty()).then_some(payload.host.as_str()));
    // A named host that semctl does not know is unknown. It is never matched to
    // another host by its environment.
    HOSTS.iter().copied().find(|host| match named {
        Some(id) => host.id.eq_ignore_ascii_case(id),
        None => host.hook_environment.is_some_and(|environment| {
            is_set(environment.set) && !environment.unset.is_some_and(is_set)
        }),
    })
}

fn moment(payload: &Payload) -> Option<Moment> {
    let tool = || tool_use(&payload.tool_name, &payload.tool_input);
    Some(match payload.hook_event_name.as_str() {
        "SessionStart" => Moment::SessionStart {
            cleared: matches!(payload.source.as_str(), "clear" | "compact"),
        },
        "UserPromptSubmit" => Moment::Prompt(payload.prompt.clone()),
        "PreToolUse" => Moment::BeforeTool(tool()),
        "PostToolUse" => Moment::AfterTool(tool()),
        "PostToolUseFailure" => Moment::ToolFailed {
            tool: tool(),
            error: payload.error.clone(),
        },
        "SubagentStart" => Moment::SubagentStart,
        _ => return None,
    })
}

fn tool_use(name: &str, input: &Value) -> ToolUse {
    if names_semctx_tool(name) {
        return ToolUse::Semctx;
    }
    let field = |key: &str| {
        input
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .map(str::to_string)
    };
    let path = || {
        ["file_path", "notebook_path", "path"]
            .into_iter()
            .find_map(field)
    };
    let edit = |change: Change| path().map(|path| ToolUse::Edit(vec![EditedFile { path, change }]));
    let role = ROLES
        .iter()
        .find_map(|(tool, role)| (*tool == name).then_some(*role));
    match role {
        Some(Role::Search(kind)) => field("pattern").map(|pattern| {
            ToolUse::Search(Search {
                kind,
                pattern,
                path: field("path"),
            })
        }),
        Some(Role::Shell(shell)) => {
            field("command").map(|command| ToolUse::Shell { command, shell })
        }
        Some(Role::Replace) => edit(Change::Snippets(replacements(input))),
        Some(Role::Write) => edit(Change::Whole),
        Some(Role::Patch) => field("command").map(|patch| ToolUse::Edit(patched_files(&patch))),
        Some(Role::File) => path().map(ToolUse::File),
        None => None,
    }
    .unwrap_or(ToolUse::Other)
}

/// The new texts of a replacement: one, or a list of `edits`.
fn replacements(input: &Value) -> Vec<String> {
    let text = |value: &Value| {
        value
            .get("new_string")
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let edits = input.get("edits").and_then(Value::as_array);
    text(input)
        .into_iter()
        .chain(edits.into_iter().flatten().filter_map(text))
        .collect()
}

/// The files of an `apply_patch` patch. An added file is a whole write. An
/// updated file contributes each run of added lines as one snippet. A deleted
/// file has no declarations left to call.
fn patched_files(patch: &str) -> Vec<EditedFile> {
    let mut files: Vec<EditedFile> = Vec::new();
    let mut run: Vec<&str> = Vec::new();
    let flush = |files: &mut Vec<EditedFile>, run: &mut Vec<&str>| {
        if let Some(EditedFile {
            change: Change::Snippets(snippets),
            ..
        }) = files.last_mut()
            && !run.is_empty()
        {
            snippets.push(run.join("\n"));
        }
        run.clear();
    };
    for line in patch.lines() {
        if let Some(path) = line.strip_prefix("*** Add File: ") {
            flush(&mut files, &mut run);
            files.push(EditedFile {
                path: path.trim().to_string(),
                change: Change::Whole,
            });
        } else if let Some(path) = line.strip_prefix("*** Update File: ") {
            flush(&mut files, &mut run);
            files.push(EditedFile {
                path: path.trim().to_string(),
                change: Change::Snippets(Vec::new()),
            });
        } else if let Some(path) = line.strip_prefix("*** Move to: ") {
            if let Some(file) = files.last_mut() {
                file.path = path.trim().to_string();
            }
        } else if line.starts_with("*** ") {
            flush(&mut files, &mut run);
        } else if let Some(added) = line.strip_prefix('+') {
            if matches!(files.last(), Some(file) if file.change != Change::Whole) {
                run.push(added);
            }
        } else {
            flush(&mut files, &mut run);
        }
    }
    flush(&mut files, &mut run);
    files
}

/// The answer on stdout. Its only content is text for the model. A host can show
/// another field to the user, or read it as a decision about the tool call.
#[derive(Debug, Serialize)]
struct Reply<'a> {
    #[serde(rename = "hookSpecificOutput")]
    output: Output<'a>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Output<'a> {
    hook_event_name: &'a str,
    additional_context: &'a str,
}

/// The answer that gives `context` to the model for the event `name`.
pub(crate) fn reply(name: &str, context: &str) -> Option<String> {
    serde_json::to_string(&Reply {
        output: Output {
            hook_event_name: name,
            additional_context: context,
        },
    })
    .ok()
}

#[cfg(test)]
mod tests;
