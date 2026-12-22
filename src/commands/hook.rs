//! `semctl hook` — the binary side of the Claude Code and Codex CLI plugin hooks.
//! Reads a hook event as JSON on stdin and emits shared instructions plus
//! available repository context through `additionalContext`.
//!
//! Both hosts send the same `snake_case` payload. Every event's guidance goes
//! only through `hookSpecificOutput.additionalContext`, the field each host adds
//! to the model's context. Codex shows `systemMessage` to the user as a warning,
//! so the hook never emits it. The main input difference is the per-turn id:
//! Codex uses `turn_id`, while Claude uses `prompt_id`. The parser also accepts
//! `PostCompact` for compatibility, while the packaged hooks use
//! `SessionStart(source=compact)` as the shared boundary.
//!
//! - **`SessionStart`** — the server manual once per context segment, plus an
//!   orientation: semctx is available, how to
//!   route missing evidence between semctx and local context, accepted selectors
//!   for another checkout, and (only when needed) a cached, once-per-session
//!   instruction to tell the user about a newer CLI.
//! - **`UserPromptSubmit`** — gated, summary-style retrieval for fuzzy discovery
//!   prompts: search the repo's codebase and inject a compact candidate list
//!   (path + line range + symbol + score), not full chunk bodies. Exact graph or
//!   tool-shaped prompts are left for the model to route directly.
//!   This event also restores the manual if startup was missed or a compatible
//!   `PostCompact` event cleared its delivery state.
//! - **`PreToolUse`** — broad built-in search can emit balanced guidance about
//!   semctx's discovery strengths and valid local-tool cases. Semctx MCP calls
//!   silently record compliance; immediate reminders cool, then a new prompt,
//!   context reset, or bounded consecutive broad-search streak re-arms them.
//! - **`PostToolUse`** after a file edit — the callers of the edited
//!   declarations in other files (see `edit_callers`).
//! - **`PostToolUseFailure`** of a file tool on a missing path — the indexed
//!   file with that name (see `rescue`).
//! - **`SubagentStart`** — a short steer to semctx for the new subagent (see
//!   `subagent`).
//!
//! Every copy names only the tools that the host's MCP session lists (see
//! `message::Steer`). `runner` runs every event with its budget and kill
//! switches. `semctl hook stats` summarizes a trace (see `stats`).
//!
//! Contract: **never break a session.** An unindexed repo produces an opt-in
//! notice. Network failures suppress repository context. Shared instructions
//! do not require a connection. Invalid input produces no output and exits 0.
//! The only thing written to stdout is a well-formed hook-output JSON object.

use std::fmt::Write;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use anyhow::Result;
use clap::{Args, Subcommand};
use serde::Deserialize;

use crate::cli::Cli;
use crate::client::{self, Client, api};

mod availability;
mod checkout;
mod edit_callers;
mod escalation;
mod instructions;
// Reachable from the mcp steering-tests drift guard, which pins the nudge copy
// to the live tool registry.
pub(crate) mod message;
mod nudge;
mod rescue;
mod runner;
mod scope;
mod sniffer;
mod state;
mod stats;
mod subagent;
mod trace;

use message::Steer;
#[cfg(test)]
use nudge::{advance, compliance_suppresses, finalize};
use nudge::{is_semctx_tool_name, pretooluse_nudge};
use runner::Handled;
#[cfg(test)]
use runner::{HookOutput, HookSpecific, hook_output};

/// `semctl hook` with no subcommand answers one hook event on stdin.
#[derive(Debug, Args)]
pub struct HookArgs {
    #[command(subcommand)]
    command: Option<HookCommand>,
}

#[derive(Debug, Subcommand)]
enum HookCommand {
    /// Summarize a hook trace: how often each hook fired, and whether the
    /// agent acted on it.
    Stats(stats::StatsArgs),
}

/// OMP reports the mounted MCP identity. Missing fields retain legacy behavior.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum OmpMcpTools {
    Native,
    Marketplace,
    Unavailable,
}

/// The agent that a hook event comes from. OMP reports it for each event.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum AgentKind {
    Main,
    Sub,
    /// A kind that a later OMP adds. It must not fail the parse of the event.
    #[serde(other)]
    Other,
}

/// The subset of the hook stdin payload we use. Every field defaults, so the
/// varying event shapes never fail the parse.
///
/// Claude Code sends these keys in **`snake_case`** (`hook_event_name`, `cwd`, …),
/// so the struct is `snake_case` too: a `camelCase` `rename_all` would bind
/// `hook_event_name` from a `hookEventName` key the real payload never contains,
/// so dispatch saw `""` and the hook silently no-op'd. The `alias`es keep a
/// camelCase host working too, belt-and-suspenders.
#[derive(Debug, Default, Deserialize)]
pub(super) struct HookInput {
    #[serde(default, alias = "hookEventName")]
    hook_event_name: String,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    cwd: String,
    // Host-specific adapter identity. OMP also reports its live MCP namespace.
    #[serde(default)]
    host: String,
    #[serde(default)]
    omp_mcp_tools: Option<OmpMcpTools>,
    // OMP: the semctx tools are subcommands of one bash command. A field of its
    // own, because an older semctl refuses an unknown `omp_mcp_tools` value.
    #[serde(default)]
    omp_tool_commands: bool,
    // OMP: `sub` in a task subagent session. Claude Code and Codex report a
    // subagent through `SubagentStart` only.
    #[serde(default)]
    agent_kind: Option<AgentKind>,
    // PreToolUse: the tool being called and its arguments.
    #[serde(default, alias = "toolName")]
    tool_name: String,
    #[serde(default, alias = "toolInput")]
    tool_input: serde_json::Value,
    // Session identity, for per-session nudge state and per-turn dedup.
    #[serde(default, alias = "sessionId")]
    session_id: String,
    // Per-turn dedup id, kept as two distinct fields — Claude sends `prompt_id`,
    // Codex sends `turn_id` — rather than serde-aliasing both onto one. A payload
    // carrying BOTH keys would be a serde duplicate-field error that silently
    // disables the hook; separate optional fields parse cleanly and `turn_key()`
    // picks whichever is present.
    #[serde(default, alias = "promptId")]
    prompt_id: String,
    #[serde(default, alias = "turnId")]
    turn_id: String,
    // SessionStart: Claude `startup` | `resume` | `clear` | `compact`; Codex sends
    // `startup` | `resume` here and splits compaction into its own PostCompact.
    #[serde(default)]
    source: String,
    // PostToolUseFailure: the error text of the failed tool call.
    #[serde(default)]
    error: String,
}

impl HookInput {
    /// The per-turn dedup key. Claude sends `prompt_id`, Codex sends `turn_id`;
    /// prefer `prompt_id` when present, else fall back to `turn_id`. Empty when a
    /// host sends neither (the caller then stays silent — no half-working dedup).
    fn turn_key(&self) -> &str {
        if self.prompt_id.is_empty() {
            &self.turn_id
        } else {
            &self.prompt_id
        }
    }

    fn is_codex(&self) -> bool {
        self.prompt_id.is_empty() && !self.turn_id.is_empty()
    }

    fn has_semctx_tools(&self) -> bool {
        !self.host.eq_ignore_ascii_case("omp")
            || self.omp_mcp_tools != Some(OmpMcpTools::Unavailable)
    }

    /// Whether the event comes from a subagent session. A subagent gets the
    /// short steer of `SubagentStart`, not the server manual.
    fn is_subagent(&self) -> bool {
        self.agent_kind == Some(AgentKind::Sub)
    }

    /// The tools of this host's semctx MCP session. The packaged MCP config
    /// starts `semctl mcp` with no `--profile` or `--tools` flag, so the
    /// config file and the host's client default decide, as in the server.
    fn steer(&self) -> Steer {
        let style = self.tool_name_style();
        // An unreadable config file leaves the client default, as in the
        // server (see `crate::mcp::handler`).
        let config = crate::config::load().map_or_else(
            |_| crate::config::McpToolConfig::default(),
            |config| config.mcp,
        );
        let selection = crate::mcp::profile::ToolSelection::resolve(
            &config,
            &crate::mcp::profile::McpToolFlags::default(),
            Steer::client(style),
        );
        Steer::new(style, selection)
    }

    fn tool_name_style(&self) -> message::ToolNameStyle {
        if self.host.eq_ignore_ascii_case("omp") {
            match (self.omp_mcp_tools, self.omp_tool_commands) {
                (Some(OmpMcpTools::Native), true) => message::ToolNameStyle::OmpNativeCommand,
                (Some(OmpMcpTools::Native), false) => message::ToolNameStyle::OmpNative,
                (_, true) => message::ToolNameStyle::OmpMarketplaceCommand,
                (_, false) => message::ToolNameStyle::OmpMarketplace,
            }
        } else if self.is_codex() {
            message::ToolNameStyle::CodexPlugin
        } else {
            message::ToolNameStyle::ClaudePlugin
        }
    }
}

pub async fn run(args: HookArgs, cli: &Cli) -> Result<()> {
    match args.command {
        Some(HookCommand::Stats(args)) => stats::run(&args),
        None => {
            runner::run(cli).await;
            Ok(())
        }
    }
}

/// Whether an event starts a fresh nudge segment because the context genuinely
/// shrank — accumulated drift pressure should then reset. The normal shared path
/// is `SessionStart(source=clear|compact)`; `PostCompact` remains accepted for
/// compatibility. `run` consults this for both; the unit test pins it so
/// the dispatch can't silently stop resetting on either host (the JSON wiring
/// guard in the tests can't see this side).
fn resets_segment(event: &str, source: &str) -> bool {
    event == "PostCompact" || (event == "SessionStart" && matches!(source, "clear" | "compact"))
}

/// Per-prompt retrieval: run generic candidate search only for fuzzy discovery
/// prompts. Direct graph/tool requests and prompts that can rely on supplied
/// context remain model-routed, avoiding a generic search before a precise call.
async fn user_prompt_context(cli: &Cli, input: &HookInput) -> Option<String> {
    if !input.has_semctx_tools() {
        return None;
    }
    let top_k = prompt_top_k(env_parse("SEMCTX_HOOK_TOP_K"))?;
    let prompt = input.prompt.trim();
    // A global UserPromptSubmit hook fires on every message. Keep this path
    // high-precision: the skill and MCP metadata route exact operations, while
    // automatic retrieval is reserved for fuzzy code-navigation intent.
    if prompt_route(prompt) != PromptRoute::CandidateSearch {
        return None;
    }

    let (client, codebase) = connect(cli, &input.cwd).await?;
    let body = api::SearchRequestBody {
        query: prompt,
        top_k,
        codebase_id: Some(&codebase),
        codebase_ids: None,
        scope: None,
        domains: None,
        filters: None,
        kinds: None,
        prefer: None,
        granularity: None,
    };
    // The client keeps no record of partial graph answers here, so the hook
    // shows none. Its stdout is the JSON context of the model, and a hook
    // writes nothing to stderr (see `init_tracing`): the OMP adapter drops
    // that stream, and Claude Code and Codex do not give it to the model. The
    // hits are only candidates. The tool that the agent calls next reports a
    // partial answer in its own result.
    let search = async {
        let hits: Vec<api::SearchHit> = client.post("/v1/search", &body).await.ok()?;
        let hits = std::sync::Arc::new(hits);
        let sources = crate::query::hit_sources(&client, &hits).await;
        Some((hits, sources))
    };
    let (hits, sources) =
        match tokio::time::timeout(Duration::from_secs(HOOK_SEARCH_TIMEOUT_SECS), search).await {
            Ok(Some(result)) => result,
            Ok(None) => {
                debug(format_args!("prompt search failed"));
                return None;
            }
            Err(_) => {
                debug(format_args!("prompt search timed out"));
                return None;
            }
        };
    let min_score = env_parse::<f32>("SEMCTX_HOOK_MIN_SCORE");
    let hits: Vec<(&api::SearchHit, &crate::query::HitSource)> = hits
        .iter()
        .zip(&sources)
        .filter(|(h, _)| min_score.is_none_or(|m| h.score >= f64::from(m)))
        .take(top_k as usize)
        .collect();
    if hits.is_empty() {
        return None;
    }

    let mut out = String::from(
        "semctl — candidate locations from indexed evidence for this prompt. \
         Use them when additional repository evidence is needed. Existing fresh \
         context may already support the task; read a known local path directly \
         when current working-tree bytes matter:\n",
    );
    for (h, source) in &hits {
        let location = crate::query::hit_location(h);
        let freshness = source.warning().map_or_else(String::new, |warning| {
            format!("  [source verification: {warning}]")
        });
        let sym = h.symbol.as_deref().map_or_default(|s| format!("  {s}"));
        let lang = h
            .language
            .as_deref()
            .map_or_default(|l| format!("  ·  {l}"));
        writeln!(out, "- {location}{sym}{lang}  ({:.3}){freshness}", h.score)
            .expect("writing to a String cannot fail");
    }
    for (h, source) in hits {
        crate::query::render_source_diagnostic(
            &mut out,
            h.path.as_deref().unwrap_or("(no path)"),
            source,
        );
    }
    Some(out)
}

/// The `topK` of the prompt search: `SEMCTX_HOOK_TOP_K`, else 5. `None` when
/// the value is 0, which turns the search off, or when the value is above the
/// limit of the server, which answers 400 to it.
fn prompt_top_k(configured: Option<usize>) -> Option<u32> {
    u32::try_from(configured.unwrap_or(5))
        .ok()
        .filter(|top_k| crate::query::RESULT_LIMIT.contains(top_k))
}

const HOOK_SEARCH_TIMEOUT_SECS: u64 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptRoute {
    /// Fuzzy repository discovery benefits from a generic candidate search.
    CandidateSearch,
    /// An exact graph/literal/symbol operation should become one precise MCP call.
    ModelRouted,
    /// The prompt does not justify automatic repository retrieval.
    None,
}

fn prompt_route(prompt: &str) -> PromptRoute {
    if prompt.split_whitespace().count() < 3 {
        return PromptRoute::None;
    }

    let normalized: String = prompt
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect();
    let words: Vec<&str> = normalized.split_whitespace().collect();
    let has = |candidates: &[&str]| words.iter().any(|word| candidates.contains(word));

    let graph_operation = has(&[
        "calls",
        "callers",
        "calling",
        "reference",
        "references",
        "import",
        "imports",
        "implement",
        "implements",
        "trace",
        "flow",
        "flows",
        "subtypes",
        "supertypes",
    ]);
    let implementation_query =
        has(&["what", "which"]) && has(&["implementation", "implementations"]);
    let exhaustive_literal =
        has(&["all", "every"]) && has(&["occurrence", "occurrences", "literal", "literals"]);
    let definition_query = has(&["defined", "definition", "declaration"])
        || (prompt.contains('`') && has(&["find", "where"]));
    let exact_operation =
        graph_operation || implementation_query || exhaustive_literal || definition_query;
    if exact_operation {
        return PromptRoute::ModelRouted;
    }

    let supplied_context = has(&[
        "above", "below", "pasted", "provided", "supplied", "attached", "snippet",
    ]) || (has(&["this", "current"])
        && has(&["code", "body", "function", "method", "file", "content"]));
    if supplied_context {
        return PromptRoute::None;
    }

    let discovery = has(&["find", "locate", "search"]);
    let question = has(&["where", "who", "how", "what", "which"]);
    let code_subject = has(&[
        "code",
        "codebase",
        "repo",
        "repository",
        "function",
        "method",
        "type",
        "trait",
        "class",
        "module",
        "file",
        "symbol",
        "implementation",
        "implemented",
        "define",
        "server",
        "client",
        "cli",
        "hook",
        "hooks",
        "mcp",
        "tool",
        "tools",
        "skill",
        "skills",
    ]);
    if discovery || (question && code_subject) {
        PromptRoute::CandidateSearch
    } else {
        PromptRoute::None
    }
}

/// Cache a successful version lookup for this long. Every new agent session has
/// its own state and checks immediately; repeated resume/clear events within one
/// session reuse the result.
const UPDATE_CACHE_TTL_SECS: u64 = 6 * 60 * 60;
/// A version reminder is advisory and must never hold up agent startup.
const UPDATE_CHECK_TIMEOUT_SECS: u64 = 2;
/// Local smoke-test override. Keep this `None` in committed/release builds.
const FORCE_UPDATE_NOTICE_VERSION: Option<&str> = None;

/// Session-start context combines the normal codebase orientation with a
/// one-shot update instruction. The two checks are independent and concurrent:
/// an unindexed/logged-out repo can still report a CLI update, and a slow update
/// endpoint cannot delay the existing orientation path.
async fn session_start_context(
    cli: &Cli,
    input: &HookInput,
    store: &state::Store,
) -> Option<String> {
    if !input.has_semctx_tools() {
        return None;
    }
    let (orientation, update) = tokio::join!(
        session_orientation_context(cli, input),
        session_update_context(cli, input, store)
    );
    combine_context(orientation, update)
}

/// One-shot orientation: advertise semctx's discovery domain and the accepted
/// current/alternate checkout selectors, or require opt-in for an unindexed repo.
async fn session_orientation_context(cli: &Cli, input: &HookInput) -> Option<String> {
    let steer = input.steer();
    match resolve_connection(cli, &input.cwd).await? {
        HookConnection::Indexed(_, _) => Some(indexed_orientation(&steer)),
        HookConnection::Unindexed(dir) => Some(unindexed_notice(&dir, &steer)),
    }
}

/// The orientation of an indexed checkout: the routes of
/// [`crate::mcp::steering::ROUTES`] that the session lists, by tool name.
fn indexed_orientation(steer: &Steer) -> String {
    let routes: Vec<String> = crate::mcp::steering::ROUTES
        .iter()
        .filter_map(|route| {
            steer
                .bare(&[route.tool])
                .map(|name| format!("{} → {name}", route.need))
        })
        .collect();
    let routing = if routes.is_empty() {
        String::new()
    } else {
        format!(
            "For repository evidence that the conversation does not hold, one call answers \
             each question: {}. ",
            routes.join("; ")
        )
    };
    format!(
        "This repository is indexed by semctl. Results name files relative to the repository \
         root. {routing}Local Read and Grep show the current bytes of a known path. Omit \
         `codebase` for this checkout; for another, pass its immutable codebase ID or local \
         directory path. {} See the codebase-retrieval skill.",
        steer.worktree_note()
    )
}

fn unindexed_notice(dir: &std::path::Path, steer: &Steer) -> String {
    let opt_in = if steer.enables("index_codebase") {
        "call the semctl `index_codebase` MCP tool"
    } else {
        "run `semctl index` in the repository"
    };
    format!(
        "This repository ({}) is not indexed by semctl. Do not index it automatically. Tell \
         the user it is unindexed and ask whether they want to opt in; only after they agree, \
         {opt_in}. All codebase-scoped tools can instead target another existing index by \
         passing its codebase id or indexed directory path in `codebase`.",
        dir.display()
    )
}

/// Return the cached update instruction at most once for this agent session.
/// Successful "already current" results are cached too, so repeated `SessionStart`
/// events add neither network traffic nor model context. Lookup failures stay
/// uncached and silent.
async fn session_update_context(
    cli: &Cli,
    input: &HookInput,
    store: &state::Store,
) -> Option<String> {
    if let Some(version) = FORCE_UPDATE_NOTICE_VERSION {
        return Some(update_notice(version));
    }

    if input.session_id.is_empty()
        || std::env::var("SEMCTX_HOOK_UPDATE_CHECK").as_deref() == Ok("0")
    {
        return None;
    }

    // SessionStart is normally serial, but use the same best-effort lock as
    // PreToolUse so parallel resume/startup events cannot both emit.
    let _lock = store.try_lock(&input.session_id)?;
    let mut state = store.load(&input.session_id);
    if state.update_notice_emitted {
        return None;
    }

    let now = state::now_secs();
    if update_cache_is_fresh(&state, now) {
        let notice = take_update_notice(&mut state);
        if notice.is_some() {
            store.save(&input.session_id, &state);
        }
        return notice;
    }

    let checked = tokio::time::timeout(
        Duration::from_secs(UPDATE_CHECK_TIMEOUT_SECS),
        crate::commands::upgrade::check_for_update_result(cli.server.as_deref()),
    )
    .await;
    let latest = match checked {
        Ok(Ok(version)) => version,
        Ok(Err(e)) => {
            debug(format_args!("update check failed: {e}"));
            return None;
        }
        Err(_) => {
            debug(format_args!("update check timed out"));
            return None;
        }
    };

    // `0` is the sentinel for "never checked"; a broken pre-epoch system clock
    // should not accidentally create a permanent fresh cache entry.
    state.update_checked_at = now.max(1);
    state.update_latest_version = latest.unwrap_or_default();
    let notice = take_update_notice(&mut state);
    store.save(&input.session_id, &state);
    notice
}

fn update_cache_is_fresh(state: &state::NudgeState, now: u64) -> bool {
    state.update_checked_at != 0
        && now >= state.update_checked_at
        && now - state.update_checked_at <= UPDATE_CACHE_TTL_SECS
}

fn take_update_notice(state: &mut state::NudgeState) -> Option<String> {
    if state.update_notice_emitted || state.update_latest_version.is_empty() {
        return None;
    }
    state.update_notice_emitted = true;
    Some(update_notice(&state.update_latest_version))
}

fn update_notice(latest: &str) -> String {
    format!(
        "A newer semctl CLI is available (v{}; this session is running v{}). \
         Tell the user to run `semctl upgrade`, then restart the agent session \
         to load the updated MCP server.",
        latest,
        env!("CARGO_PKG_VERSION")
    )
}

fn combine_context(first: Option<String>, second: Option<String>) -> Option<String> {
    match (first, second) {
        (Some(first), Some(second)) => Some(format!("{first}\n\n{second}")),
        (Some(context), None) | (None, Some(context)) => Some(context),
        (None, None) => None,
    }
}

/// Bound on `connect`'s resolve. It may shell out to git and hit the network on
/// the `SessionStart` / `UserPromptSubmit` path; a timeout drops the resolve future,
/// which (via `kill_on_drop`) kills any child git, so a pathological/hung
/// resolve can never stall the hook. Timed out → silent (never-break).
const CONNECT_TIMEOUT_SECS: u64 = 5;

enum HookConnection {
    Indexed(Client, String),
    Unindexed(PathBuf),
}

async fn resolve_connection(cli: &Cli, cwd: &str) -> Option<HookConnection> {
    let client = client::from_cli(cli).ok()?;
    let dir = if cwd.is_empty() {
        std::env::current_dir().ok()?
    } else {
        PathBuf::from(cwd)
    };
    let resolved = match tokio::time::timeout(
        Duration::from_secs(CONNECT_TIMEOUT_SECS),
        crate::codebase::resolve(&client, &dir),
    )
    .await
    {
        Ok(r) => r,
        Err(_timed_out) => {
            debug(format_args!(
                "connect: resolve timed out for {}",
                dir.display()
            ));
            return None;
        }
    };
    match resolved {
        Ok(Some(resolved)) => {
            debug(format_args!("codebase {} ({})", resolved.id, resolved.how));
            let id = resolved.id;
            // `resolve` lifts nested Git directories to the cached working-copy
            // root. Use that recorded root for the checkout identity header too;
            // hashing the hook's literal `repo/src` cwd would select a different,
            // nonexistent copy even though resolution found the right codebase.
            let local_root = crate::config::load()
                .ok()
                .and_then(|config| config.codebase_root(&id, Some(&dir)))
                .unwrap_or(dir);
            let client = client
                .with_codebase(id.clone())
                .with_local_root(Some(local_root));
            Some(HookConnection::Indexed(client, id))
        }
        Ok(None) => {
            debug(format_args!("repo {} not indexed", dir.display()));
            Some(HookConnection::Unindexed(dir))
        }
        Err(e) => {
            debug(format_args!("resolve failed: {e}"));
            None
        }
    }
}

/// Build an authenticated client + resolve the cwd's codebase id. `None`
/// (silently) for every can't/shouldn't-act case: no login, repo not indexed,
/// server unreachable, resolve timed out.
async fn connect(cli: &Cli, cwd: &str) -> Option<(Client, String)> {
    match resolve_connection(cli, cwd).await? {
        HookConnection::Indexed(client, id) => Some((client, id)),
        HookConnection::Unindexed(_) => None,
    }
}

/// Parse an env var into any `FromStr` type, `None` if unset or unparseable.
/// One helper for all the `SEMCTX_*` knobs (also reachable from the `availability`
/// submodule as `super::env_parse`), so there is a single parse path and no
/// truncating `as` casts at the call sites.
fn env_parse<T: FromStr>(key: &str) -> Option<T> {
    std::env::var(key).ok().and_then(|v| v.parse().ok())
}

/// Opt-in diagnostics to stderr, compiled in **only** with the `hook-debug`
/// cargo feature — so release builds get the no-op below and there is no runtime
/// switch that could accidentally surface internal detail onto a Claude Code
/// session. The enabled variant uses a non-panicking write so a broken stderr
/// pipe can't break the session.
#[cfg(feature = "hook-debug")]
fn debug(args: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr().lock(), "semctl hook: {args}");
}

#[cfg(not(feature = "hook-debug"))]
#[inline(always)]
fn debug(_args: std::fmt::Arguments<'_>) {}

#[cfg(test)]
mod tests;
