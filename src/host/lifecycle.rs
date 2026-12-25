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
    Change, EditedFile, Event, HookProtocol, Moment, Search, SearchKind, Shell, ToolCalls, ToolUse,
    names_semctx_tool,
};
use crate::mcp::presentation::Presentation;

/// Hex characters kept from a BLAKE3 turn-key hash (64 bits, matching trace
/// path hashes) when a host omits an explicit turn identifier.
const TURN_HASH_HEX_LEN: usize = 16;

/// The fields that semctl uses. Every field has a default, because each event
/// has its own set.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Payload {
    host: String,
    hook_event_name: String,
    /// Camel-case event name sent by hosts that use protojson hook envelopes.
    #[serde(rename = "hookEventName")]
    proto_event_name: String,
    session_id: String,
    #[serde(rename = "conversationId")]
    conversation_id: String,
    /// The id of the user turn. A host sends one of the two names.
    prompt_id: String,
    turn_id: String,
    #[serde(rename = "stepIdx")]
    step_idx: Option<u64>,
    cwd: String,
    #[serde(rename = "workspacePaths")]
    workspace_paths: Vec<String>,
    /// `sub` in the session of a subagent.
    agent_kind: String,
    /// What started the session: `startup`, `resume`, `clear`, or `compact`.
    source: String,
    prompt: String,
    #[serde(rename = "lastUserInput")]
    last_user_input: String,
    #[serde(rename = "invocationNum")]
    invocation_num: Option<u64>,
    tool_name: String,
    tool_input: Value,
    #[serde(rename = "toolCall")]
    tool_call: Option<ToolCallPayload>,
    error: String,
    tools: SessionTools,
}

/// Nested tool-call shape in Antigravity protojson hook payloads.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ToolCallPayload {
    id: String,
    name: String,
    args: Value,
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

/// Tool names emitted by Antigravity after `agy plugin install` translates
/// `plugins/semctx/hooks/hooks.json`. Kept separate from [`ROLES`] so the
/// packaged-hooks matcher test pins the Claude/Codex wire contract.
const ANTIGRAVITY_ROLES: &[(&str, Role)] = &[
    ("grep_search", Role::Search(SearchKind::Content)),
    ("find_by_name", Role::Search(SearchKind::Filename)),
    ("run_command", Role::Shell(Shell::Platform)),
    ("replace_file_content", Role::Replace),
    ("multi_replace_file_content", Role::Replace),
    ("edit_file", Role::Replace),
    ("write_to_file", Role::Write),
    ("write_file", Role::Write),
    ("view_file", Role::File),
    ("read_file", Role::File),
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
    let payload_protocol =
        if payload.hook_event_name.is_empty() && !payload.proto_event_name.is_empty() {
            HookProtocol::ProtoJsonSteps
        } else {
            HookProtocol::HookSpecificOutput
        };
    let host = host_of(&payload, named, payload_protocol, is_set);
    let event_name = if payload.hook_event_name.is_empty() {
        payload.proto_event_name.as_str()
    } else {
        payload.hook_event_name.as_str()
    };
    let (tool, tool_input) = resolve_tool(&payload);
    let moment = moment(event_name, &payload, &tool, tool_input)?;
    let calls = payload.tools.mounted.then(|| match &payload.tools.prefix {
        Some(prefix) => ToolCalls::stated(prefix, payload.tools.shell),
        None => ToolCalls::new(host.map_or("", |host| host.tool_prefix)),
    });
    let turn = turn_id(&payload);
    let cwd = if payload.cwd.is_empty() {
        payload
            .workspace_paths
            .into_iter()
            .find(|path| !path.is_empty())
            .unwrap_or_default()
    } else {
        payload.cwd
    };
    let session = if payload.session_id.is_empty() {
        payload.conversation_id
    } else {
        payload.session_id
    };
    Some(Event {
        moment,
        turn,
        session,
        cwd,
        subagent: payload.agent_kind == "sub",
        host: host.map_or("", |host| host.id),
        tool,
        presentation: host.map_or(Presentation::UNKNOWN, |host| host.presentation),
        hook_protocol: host.map_or(payload_protocol, |host| host.hook_protocol),
        calls,
    })
}

fn host_of(
    payload: &Payload,
    named: Option<&str>,
    payload_protocol: HookProtocol,
    is_set: &dyn Fn(&str) -> bool,
) -> Option<&'static Host> {
    let named = named.or_else(|| (!payload.host.is_empty()).then_some(payload.host.as_str()));
    // A named host that semctl does not know is unknown. It is never matched to
    // another host by its environment. Matching environment variables against
    // `payload_protocol` prevents nested terminals (for example Codex running
    // inside an Antigravity shell) from misidentifying the active host.
    HOSTS.iter().copied().find(|host| match named {
        Some(id) => host.id.eq_ignore_ascii_case(id),
        None => {
            host.hook_protocol == payload_protocol
                && host.hook_environment.is_some_and(|environment| {
                    is_set(environment.set) && !environment.unset.is_some_and(is_set)
                })
        }
    })
}

fn resolve_tool(payload: &Payload) -> (String, &Value) {
    if !payload.tool_name.is_empty() {
        return (payload.tool_name.clone(), &payload.tool_input);
    }
    let Some(call) = &payload.tool_call else {
        return (String::new(), &payload.tool_input);
    };
    if call.name == "call_mcp_tool"
        && let Some(server) = call.args.get("ServerName").and_then(Value::as_str)
        && let Some(tool) = call.args.get("ToolName").and_then(Value::as_str)
        && !server.is_empty()
        && !tool.is_empty()
    {
        return (format!("{server}/{tool}"), &call.args);
    }
    (call.name.clone(), &call.args)
}

fn turn_id(payload: &Payload) -> String {
    if !payload.prompt_id.is_empty() {
        return payload.prompt_id.clone();
    }
    if !payload.turn_id.is_empty() {
        return payload.turn_id.clone();
    }
    if !payload.last_user_input.is_empty() {
        return turn_hash(&payload.last_user_input);
    }
    if let Some(call) = &payload.tool_call
        && !call.id.is_empty()
    {
        return call.id.clone();
    }
    payload
        .step_idx
        .map_or_else(String::new, |step| format!("step-{step}"))
}

/// One-way turn key from prompt text so prompt contents stay out of disk state.
fn turn_hash(text: &str) -> String {
    let mut hex = blake3::hash(text.as_bytes()).to_hex().to_string();
    hex.truncate(TURN_HASH_HEX_LEN);
    hex
}

fn moment(
    event_name: &str,
    payload: &Payload,
    tool_name: &str,
    tool_input: &Value,
) -> Option<Moment> {
    let tool = || tool_use(tool_name, tool_input);
    Some(match event_name {
        "SessionStart" => Moment::SessionStart {
            cleared: matches!(payload.source.as_str(), "clear" | "compact"),
        },
        "UserPromptSubmit" => Moment::Prompt(if payload.prompt.is_empty() {
            payload.last_user_input.clone()
        } else {
            payload.prompt.clone()
        }),
        // Antigravity fires PreInvocation before every model call in a turn;
        // gate prompt context on the first call (protojson may omit zero).
        "PreInvocation" if payload.invocation_num.unwrap_or(0) == 0 => {
            Moment::Prompt(payload.last_user_input.clone())
        }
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
    let first_field = |keys: &[&str]| {
        keys.iter().find_map(|key| {
            input
                .get(*key)
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
                .map(str::to_string)
        })
    };
    let path = || {
        first_field(&[
            "file_path",
            "notebook_path",
            "path",
            "TargetFile",
            "Path",
            "AbsolutePath",
        ])
    };
    let edit = |change: Change| path().map(|path| ToolUse::Edit(vec![EditedFile { path, change }]));
    let role = ROLES
        .iter()
        .chain(ANTIGRAVITY_ROLES.iter())
        .find_map(|(tool, role)| (*tool == name).then_some(*role));
    match role {
        Some(Role::Search(kind)) => first_field(&["pattern", "Query", "Pattern"]).map(|pattern| {
            ToolUse::Search(Search {
                kind,
                pattern,
                path: first_field(&["path", "SearchPath", "SearchDirectory"]),
            })
        }),
        Some(Role::Shell(shell)) => first_field(&["command", "CommandLine"])
            .map(|command| ToolUse::Shell { command, shell }),
        Some(Role::Replace) => edit(Change::Snippets(replacements(input))),
        Some(Role::Write) => edit(Change::Whole),
        Some(Role::Patch) => {
            first_field(&["command"]).map(|patch| ToolUse::Edit(patched_files(&patch)))
        }
        Some(Role::File) => path().map(ToolUse::File),
        None => None,
    }
    .unwrap_or(ToolUse::Other)
}

/// The new texts of a replacement: one field, or a list of edit objects.
fn replacements(input: &Value) -> Vec<String> {
    let text = |value: &Value| {
        ["new_string", "ReplacementContent", "Replacement"]
            .into_iter()
            .find_map(|key| value.get(key).and_then(Value::as_str))
            .map(str::to_string)
    };
    let lists = ["edits", "ReplacementChunks", "Edits"]
        .into_iter()
        .filter_map(|key| input.get(key).and_then(Value::as_array))
        .flatten()
        .filter_map(text);
    text(input).into_iter().chain(lists).collect()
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

/// Strict protojson step-injection answer for Antigravity `SessionStart` and
/// `PreInvocation` hooks.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StepsReply<'a> {
    inject_steps: [InjectStep<'a>; 1],
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct InjectStep<'a> {
    system_message: SystemMessageStep<'a>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SystemMessageStep<'a> {
    system_message: &'a str,
}

/// The answer that gives `context` to the model for `event`.
///
/// For hosts using [`HookProtocol::ProtoJsonSteps`], only `SessionStart` and
/// prompt events accept injected system steps. Tool hooks accept only a
/// permission decision (`PreToolUse`) or full output replacement
/// (`PostToolUse`), so they return `None` to avoid auto-approving commands or
/// overwriting tool output.
pub(crate) fn reply(event: &Event, context: &str) -> Option<String> {
    match event.hook_protocol {
        HookProtocol::HookSpecificOutput => serde_json::to_string(&Reply {
            output: Output {
                hook_event_name: event.moment.name(),
                additional_context: context,
            },
        })
        .ok(),
        HookProtocol::ProtoJsonSteps => match event.moment {
            Moment::SessionStart { .. } | Moment::Prompt(_) => serde_json::to_string(&StepsReply {
                inject_steps: [InjectStep {
                    system_message: SystemMessageStep {
                        system_message: context,
                    },
                }],
            })
            .ok(),
            Moment::BeforeTool(_)
            | Moment::AfterTool(_)
            | Moment::ToolFailed { .. }
            | Moment::SubagentStart => None,
        },
    }
}

#[cfg(test)]
mod tests;
