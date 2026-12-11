//! `PreToolUse`: the routing reminder after broad built-in searches, and the
//! silent compliance record of semctx MCP calls.

use super::scope::{SearchScope, search_scope};
use super::{
    HookInput, Steer, availability, debug, env_parse, escalation, message, sniffer, state, trace,
};
use crate::cli::Cli;

/// `PreToolUse`: record semctx compliance silently, or emit balanced routing
/// guidance when broad built-in searching resumes. Single-file and outside-repo
/// searches stay silent; compliance cools immediate reminders and a bounded
/// broad-search streak re-arms them. Emissions remain deduped and availability-gated.
pub(super) async fn pretooluse_nudge(
    cli: &Cli,
    input: &HookInput,
) -> (Option<String>, trace::Outcome) {
    use trace::Outcome;

    if std::env::var_os("SEMCTX_NUDGE_DISABLE").is_some() {
        return (None, Outcome::Disabled);
    }
    // Need both identity fields: `session_id` keys the per-session state, the
    // per-turn key (`turn_key`) keys the dedup — without it, parallel searches in
    // one turn could each nudge. Both are standard PreToolUse fields (Claude
    // `prompt_id`, Codex `turn_id`); if a host omits either, stay silent
    // (never-break, no half-working dedup). Gets its own debug line — the
    // likeliest host-compatibility gap.
    let turn = input.turn_key();
    if input.session_id.is_empty() || turn.is_empty() {
        debug(format_args!(
            "PreToolUse: missing identity (session_id={}, turn_key={}) — silent",
            !input.session_id.is_empty(),
            !turn.is_empty()
        ));
        return (None, Outcome::MissingIdentity);
    }

    // The compliance matcher has a state-only fast path: no availability probe,
    // message, or recursive nudge. A later broad-search streak re-arms guidance.
    if is_semctx_tool_name(&input.tool_name) {
        record_semctx_compliance(&input.session_id, turn);
        return (None, Outcome::SemctxUse);
    }
    if !input.has_semctx_tools() {
        return (None, Outcome::Unavailable);
    }

    // Eligibility — local, no network. Non-search calls bail here cheaply.
    let Some(call) = sniffer::eligible_search(&input.tool_name, &input.tool_input) else {
        debug(format_args!(
            "PreToolUse {}: not an eligible search",
            input.tool_name
        ));
        return (None, Outcome::NotSearch);
    };
    debug(format_args!(
        "PreToolUse {}: eligible search",
        input.tool_name
    ));

    // Scope needs cwd/repo awareness, so keep the sniffer pure and decide here.
    // Known single-file work is a valid local operation and must not build drift
    // pressure; provably outside-repo searches are unrelated to this index.
    match search_scope(&input.tool_name, &input.tool_input, &input.cwd) {
        SearchScope::SingleFile => {
            debug(format_args!("nudge: single-file target — silent"));
            return (None, Outcome::SingleFile);
        }
        SearchScope::OutsideRepo => {
            debug(format_args!("nudge: target outside repo — silent"));
            return (None, Outcome::OutsideRepo);
        }
        SearchScope::BroadOrUnknown => {}
    }

    // Critical section under the per-session lock: read → decide → write.
    // Contended (parallel tool calls) → skip; the holder handles the nudge.
    let store = state::Store::default_store();
    let Some(_lock) = store.try_lock(&input.session_id) else {
        debug(format_args!("nudge: session lock contended — skip"));
        return (None, Outcome::LockContended);
    };

    if compliance_suppresses(&store, &input.session_id, turn, load_compliance_rearm()) {
        return (None, Outcome::ComplianceCooled);
    }
    // advance() logs its own specific silence reason (dedup / grace / cooldown / cap).
    let Some((mut st, tier)) = advance(&store, &input.session_id, turn, &load_thresholds()) else {
        return (None, Outcome::Counted);
    };
    debug(format_args!(
        "nudge: {:?} at n={} — checking availability",
        tier, st.eligible_count
    ));

    // Availability last (it may touch the network) — TTL-cached, strict:
    // logged out / not indexed / server down → silent. Updates the cache fields
    // on `st`, which `finalize` then persists regardless of the verdict.
    let available = availability::is_available_cached(cli, &input.cwd, &mut st).await;
    let (message, st) = finalize(
        st,
        tier,
        &input.steer(),
        call.kind,
        call.pattern,
        turn,
        available,
    );
    store.save(&input.session_id, &st);
    let outcome = match (&message, available) {
        (Some(_), _) => Outcome::Nudged,
        (None, true) => Outcome::NoVisibleTool,
        (None, false) => Outcome::Unavailable,
    };
    debug(format_args!("nudge: {tier:?} → {outcome:?}"));
    (message, outcome)
}

const SEMCTX_CODEX_TOOL_PREFIX: &str = "mcp__semctx__";
const SEMCTX_CLAUDE_PLUGIN_TOOL_PREFIX: &str = "mcp__plugin_semctx_semctx__";
const SEMCTX_OMP_TOOL_PREFIX: &str = "mcp__semctx_semctx_";
const SEMCTX_OMP_NATIVE_TOOL_PREFIX: &str = "mcp__semctx_";

pub(super) fn is_semctx_tool_name(tool_name: &str) -> bool {
    tool_name.starts_with(SEMCTX_CODEX_TOOL_PREFIX)
        || tool_name.starts_with(SEMCTX_CLAUDE_PLUGIN_TOOL_PREFIX)
        || tool_name.starts_with(SEMCTX_OMP_TOOL_PREFIX)
        || tool_name.starts_with(SEMCTX_OMP_NATIVE_TOOL_PREFIX)
}

fn record_semctx_compliance(session_id: &str, prompt_id: &str) {
    let store = state::Store::default_store();
    let Some(_lock) = store.try_lock(session_id) else {
        debug(format_args!("compliance: session lock contended — skip"));
        return;
    };
    let mut st = store.load(session_id);
    if st.record_semctx_use(prompt_id) {
        store.save(session_id, &st);
        debug(format_args!("compliance: recorded semctx use"));
    } else {
        debug(format_args!("compliance: already current"));
    }
}

pub(super) fn compliance_suppresses(
    store: &state::Store,
    session_id: &str,
    prompt_id: &str,
    rearm_after: u32,
) -> bool {
    let mut st = store.load(session_id);
    match st.compliance_decision(prompt_id, rearm_after) {
        state::ComplianceDecision::Inactive => false,
        state::ComplianceDecision::Suppress => {
            store.save(session_id, &st);
            debug(format_args!(
                "nudge: semctx used this prompt; cooling broad search {}",
                st.broad_searches_after_semctx
            ));
            true
        }
        state::ComplianceDecision::Rearmed => {
            store.save(session_id, &st);
            debug(format_args!("nudge: compliance cooling re-armed"));
            false
        }
    }
}

fn load_compliance_rearm() -> u32 {
    env_parse("SEMCTX_NUDGE_REARM_BROAD").unwrap_or(3)
}

/// Finalize a fired decision against the availability verdict. Pure and
/// testable: **unavailable**, or no listed tool for the message → persist the
/// advanced count/cache but don't fire or remember the prompt (so the turn can
/// re-evaluate once available); **available** → increment `nudges_fired`,
/// stamp `last_nudge_at_count`, remember the prompt, and return the tailored
/// message.
pub(super) fn finalize(
    mut st: state::NudgeState,
    tier: escalation::Tier,
    steer: &Steer,
    kind: message::SearchKind,
    pattern: Option<&str>,
    prompt_id: &str,
    available: bool,
) -> (Option<String>, state::NudgeState) {
    if !available {
        return (None, st);
    }
    let message = match tier {
        escalation::Tier::One => message::tier1(steer),
        escalation::Tier::Two => message::tier2(steer, kind, st.eligible_count, pattern),
    };
    let Some(message) = message else {
        return (None, st);
    };
    st.nudges_fired = st.nudges_fired.saturating_add(1);
    st.last_nudge_at_count = st.eligible_count;
    st.remember_prompt(prompt_id);
    (Some(message), st)
}

pub(super) fn load_thresholds() -> escalation::Thresholds {
    escalation::Thresholds {
        grace: env_parse("SEMCTX_NUDGE_GRACE").unwrap_or(1),
        cooldown: env_parse("SEMCTX_NUDGE_COOLDOWN").unwrap_or(3),
        max: env_parse("SEMCTX_NUDGE_MAX").unwrap_or(4),
    }
}

/// The lock-guarded counting step, factored out so its dedup + increment +
/// escalation ordering is testable without a client or network. Assumes the
/// caller holds the session lock. Returns the advanced state and the tier to
/// fire, or `None` (already saving the advanced count) when we should stay
/// silent — including the per-turn dedup case, which does not advance the count.
pub(super) fn advance(
    store: &state::Store,
    session_id: &str,
    prompt_id: &str,
    thresholds: &escalation::Thresholds,
) -> Option<(state::NudgeState, escalation::Tier)> {
    let mut st = store.load(session_id);

    // One nudge per user turn, however many parallel searches it fires.
    if st.already_nudged(prompt_id) {
        debug(format_args!("nudge: per-turn dedup — silent"));
        return None;
    }

    st.eligible_count = st.eligible_count.saturating_add(1);

    match escalation::decide(
        st.eligible_count,
        st.nudges_fired,
        st.last_nudge_at_count,
        thresholds,
    ) {
        escalation::Decision::Silent(reason) => {
            // Persist the advanced count so cooldown/tier progress next call.
            store.save(session_id, &st);
            debug(format_args!(
                "nudge: {} — silent at n={}",
                reason.label(),
                st.eligible_count
            ));
            None
        }
        escalation::Decision::Fire(tier) => Some((st, tier)),
    }
}
