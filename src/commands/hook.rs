//! `semctl hook` — the binary side of the lifecycle hooks of an agent host.
//! Reads one event on stdin and gives the model shared instructions plus
//! available repository context.
//!
//! `crate::host::lifecycle` turns the payload of a host into an [`event::Event`],
//! and writes the answer. The handlers here know no host. The names below are
//! those of the hook contract.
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
//!   This event also restores the manual if startup was missed.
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

use crate::cli::Cli;
use crate::client::{self, Client, api};

mod availability;
mod checkout;
mod edit_callers;
mod escalation;
pub(crate) mod event;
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

use event::Event;
use message::Steer;
use nudge::pretooluse_nudge;
#[cfg(test)]
use nudge::{advance, compliance_suppresses, finalize};
use runner::Handled;

/// `semctl hook` with no subcommand answers one hook event on stdin.
#[derive(Debug, Args)]
pub struct HookArgs {
    /// The id of the host that runs the hook, for a host that cannot put it in
    /// the payload.
    #[arg(long, value_name = "HOST")]
    host: Option<String>,
    #[command(subcommand)]
    command: Option<HookCommand>,
}

#[derive(Debug, Subcommand)]
enum HookCommand {
    /// Summarize a hook trace: how often each hook fired, and whether the
    /// agent acted on it.
    Stats(stats::StatsArgs),
}

pub async fn run(args: HookArgs, cli: &Cli) -> Result<()> {
    match args.command {
        Some(HookCommand::Stats(args)) => stats::run(&args),
        None => {
            runner::run(cli, args.host.as_deref()).await;
            Ok(())
        }
    }
}

/// Per-prompt retrieval: run generic candidate search only for fuzzy discovery
/// prompts. Direct graph/tool requests and prompts that can rely on supplied
/// context remain model-routed, avoiding a generic search before a precise call.
async fn user_prompt_context(cli: &Cli, event: &Event, prompt: &str) -> Option<String> {
    event.calls.as_ref()?;
    let top_k = prompt_top_k(env_parse("SEMCTX_HOOK_TOP_K"))?;
    let prompt = prompt.trim();
    // A global UserPromptSubmit hook fires on every message. Keep this path
    // high-precision: the skill and MCP metadata route exact operations, while
    // automatic retrieval is reserved for fuzzy code-navigation intent.
    if prompt_route(prompt) != PromptRoute::CandidateSearch {
        return None;
    }

    let (client, codebase) = connect(cli, &event.cwd).await?;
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
    // writes nothing to stderr (see `init_tracing`), because a host does not
    // give that stream to the model. The hits are only candidates. The tool
    // that the agent calls next reports a partial answer in its own result.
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

/// Bound on the `UserPromptSubmit` semantic candidate lookup so turn 1 never
/// visibly stalls on a slow network.
const HOOK_SEARCH_TIMEOUT_SECS: u64 = 3;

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
async fn session_start_context(cli: &Cli, event: &Event, store: &state::Store) -> Option<String> {
    let steer = event.steer(event.calls.as_ref()?);
    let (orientation, update) = tokio::join!(
        session_orientation_context(cli, &event.cwd, &steer),
        session_update_context(cli, &event.session, store)
    );
    combine_context(orientation, update)
}

/// One-shot orientation: advertise that this checkout is indexed (with live
/// daemon sync status when available) and the accepted checkout selectors, or
/// require opt-in for an unindexed repo.
async fn session_orientation_context(cli: &Cli, cwd: &str, steer: &Steer) -> Option<String> {
    match resolve_connection(cli, cwd).await? {
        HookConnection::Indexed(client, _) => {
            let sync_status = match client.local_root() {
                Some(root) => crate::daemon::control::checkout_status_summary(root).await,
                None => None,
            };
            Some(indexed_orientation(steer, sync_status.as_deref()))
        }
        HookConnection::Unindexed(dir) => Some(unindexed_notice(&dir)),
    }
}

/// Compact orientation for an indexed checkout. `server.md` already supplies
/// the tool summary and worktree policy, so this notice states only the live
/// checkout facts and routing contrast.
fn indexed_orientation(steer: &Steer, sync_status: Option<&str>) -> String {
    let status = sync_status.unwrap_or("synced automatically");
    let code = steer.bare("code");
    let shell = steer.shell_note();
    format!(
        "This repository is indexed by semctl. Index status: {status}. Results use \
         repository-relative paths; prefer {code} for compiler graph lookups and batched \
         multi-symbol reads, and local read/grep for known paths or narrow checks. Omit \
         `codebase` for this checkout; for another, pass its immutable codebase ID or local \
         directory path.{shell}"
    )
}

fn unindexed_notice(dir: &std::path::Path) -> String {
    format!(
        "This repository ({}) is not indexed by semctl. Do not index it automatically. Tell \
         the user it is unindexed and ask whether they want to opt in; only after they agree, \
         call the semctl `index_codebase` MCP tool. `code` can instead target another existing \
         index by passing its codebase id or indexed directory path in `codebase`.",
        dir.display()
    )
}

/// Return the cached update instruction at most once for this agent session.
/// Successful "already current" results are cached too, so repeated `SessionStart`
/// events add neither network traffic nor model context. Lookup failures stay
/// uncached and silent.
async fn session_update_context(cli: &Cli, session: &str, store: &state::Store) -> Option<String> {
    if let Some(version) = FORCE_UPDATE_NOTICE_VERSION {
        return Some(update_notice(version));
    }

    if session.is_empty() || std::env::var("SEMCTX_HOOK_UPDATE_CHECK").as_deref() == Ok("0") {
        return None;
    }

    // SessionStart is normally serial, but use the same best-effort lock as
    // PreToolUse so parallel resume/startup events cannot both emit.
    let _lock = store.try_lock(session)?;
    let mut state = store.load(session);
    if state.update_notice_emitted {
        return None;
    }

    let now = state::now_secs();
    if update_cache_is_fresh(&state, now) {
        let notice = take_update_notice(&mut state);
        if notice.is_some() {
            store.save(session, &state);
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
    store.save(session, &state);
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
    if let Some(pinned) = client.codebase_raw().map(str::to_owned) {
        let verified = tokio::time::timeout(
            Duration::from_secs(CONNECT_TIMEOUT_SECS),
            client.get_opt::<api::CodebaseSummary>(&format!("/v1/codebases/{pinned}")),
        )
        .await;
        return match verified {
            Ok(Ok(Some(_))) => Some(HookConnection::Indexed(client, pinned)),
            Ok(Ok(None)) => Some(HookConnection::Unindexed(dir)),
            _ => None,
        };
    }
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
/// switch that could accidentally surface internal detail onto an agent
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
