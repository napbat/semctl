//! `PreToolUse`: the routing reminder after broad built-in searches, and the
//! silent compliance record of semctx MCP calls.

use super::event::{Event, SearchKind, ToolUse};
use super::scope::{SearchScope, search_scope};
use super::{Steer, availability, debug, env_parse, escalation, message, sniffer, state, trace};
use crate::cli::Cli;

/// Eligible broad searches allowed before the first nudge in a segment.
const DEFAULT_NUDGE_GRACE: u32 = 2;
/// Minimum eligible broad searches between consecutive nudges.
const DEFAULT_NUDGE_COOLDOWN: u32 = 5;
/// Maximum nudges emitted in one context segment (`0` disables the cap).
const DEFAULT_NUDGE_MAX: u32 = 2;

/// `PreToolUse`: record semctx compliance silently, or emit gentle routing
/// guidance when broad built-in searching continues without `code`. Single-file,
/// narrow multi-file, and outside-repo searches stay silent; using `code`
/// silences reminders for the rest of the turn. Emissions remain deduped and
/// availability-gated.
pub(super) async fn pretooluse_nudge(
    cli: &Cli,
    event: &Event,
    tool: &ToolUse,
) -> (Option<String>, trace::Outcome) {
    use trace::Outcome;

    if std::env::var_os("SEMCTX_NUDGE_DISABLE").is_some() {
        return (None, Outcome::Disabled);
    }
    // Need both identity fields: the session keys the per-session state, and the
    // turn keys the dedup — without it, parallel searches in one turn could each
    // nudge. If a host omits either, stay silent (never-break, no half-working
    // dedup). Gets its own debug line — the likeliest host-compatibility gap.
    let (session, turn) = (event.session.as_str(), event.turn.as_str());
    if session.is_empty() || turn.is_empty() {
        debug(format_args!(
            "PreToolUse: missing identity (session={}, turn={}) — silent",
            !session.is_empty(),
            !turn.is_empty()
        ));
        return (None, Outcome::MissingIdentity);
    }

    // The compliance matcher has a state-only fast path: no availability probe,
    // message, or recursive nudge. A later broad-search streak re-arms guidance.
    let semctx = match tool {
        ToolUse::Semctx => true,
        ToolUse::Shell { command, .. } => sniffer::runs_semctx_tool(command),
        _ => false,
    };
    if semctx {
        record_semctx_compliance(session, turn);
        return (None, Outcome::SemctxUse);
    }
    let Some(calls) = &event.calls else {
        return (None, Outcome::Unavailable);
    };

    // Eligibility — local, no network. Non-search calls bail here cheaply.
    let Some(call) = sniffer::eligible_search(tool) else {
        debug(format_args!(
            "PreToolUse {}: not an eligible search",
            event.tool
        ));
        return (None, Outcome::NotSearch);
    };
    debug(format_args!("PreToolUse {}: eligible search", event.tool));

    // Scope needs cwd/repo awareness, so keep the sniffer pure and decide here.
    // Known single-file work is a valid local operation and must not build drift
    // pressure; provably outside-repo searches are unrelated to this index.
    match search_scope(tool, &event.cwd) {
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
    let Some(_lock) = store.try_lock(session) else {
        debug(format_args!("nudge: session lock contended — skip"));
        return (None, Outcome::LockContended);
    };

    if compliance_suppresses(&store, session, turn, load_compliance_rearm()) {
        return (None, Outcome::ComplianceCooled);
    }
    // advance() logs its own specific silence reason (dedup / grace / cooldown / cap).
    let Some((mut st, tier)) = advance(&store, session, turn, &load_thresholds()) else {
        return (None, Outcome::Counted);
    };
    debug(format_args!(
        "nudge: {:?} at n={} — checking availability",
        tier, st.eligible_count
    ));

    // Availability last (it may touch the network) — TTL-cached, strict:
    // logged out / not indexed / server down → silent. Updates the cache fields
    // on `st`, which `finalize` then persists regardless of the verdict.
    let available = availability::is_available_cached(cli, &event.cwd, &mut st).await;
    let (message, st) = finalize(
        st,
        tier,
        &event.steer(calls),
        call.kind,
        call.pattern.as_deref(),
        turn,
        available,
    );
    store.save(session, &st);
    let outcome = if message.is_some() {
        Outcome::Nudged
    } else {
        Outcome::Unavailable
    };
    debug(format_args!("nudge: {tier:?} → {outcome:?}"));
    (message, outcome)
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
    rearm: state::ComplianceRearm,
) -> bool {
    let mut st = store.load(session_id);
    match st.compliance_decision(prompt_id, rearm) {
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

fn load_compliance_rearm() -> state::ComplianceRearm {
    env_parse::<u32>("SEMCTX_NUDGE_REARM_BROAD").map_or(
        state::ComplianceRearm::NextPrompt,
        state::ComplianceRearm::AfterBroadSearches,
    )
}

/// Finalize a fired decision against the availability verdict. Pure and
/// testable: **unavailable** → persist the advanced count/cache but don't fire
/// or remember the prompt (so the turn can re-evaluate once available);
/// **available** → increment `nudges_fired`, stamp `last_nudge_at_count`,
/// remember the prompt, and return the tailored message.
pub(super) fn finalize(
    mut st: state::NudgeState,
    tier: escalation::Tier,
    steer: &Steer,
    kind: SearchKind,
    pattern: Option<&str>,
    prompt_id: &str,
    available: bool,
) -> (Option<String>, state::NudgeState) {
    if !available {
        return (None, st);
    }
    let message = match tier {
        escalation::Tier::One => message::tier1(steer, kind, pattern),
        escalation::Tier::Two => message::tier2(steer, kind, pattern),
    };
    st.nudges_fired = st.nudges_fired.saturating_add(1);
    st.last_nudge_at_count = st.eligible_count;
    st.remember_prompt(prompt_id);
    (Some(message), st)
}

pub(super) fn load_thresholds() -> escalation::Thresholds {
    escalation::Thresholds {
        grace: env_parse("SEMCTX_NUDGE_GRACE").unwrap_or(DEFAULT_NUDGE_GRACE),
        cooldown: env_parse("SEMCTX_NUDGE_COOLDOWN").unwrap_or(DEFAULT_NUDGE_COOLDOWN),
        max: env_parse("SEMCTX_NUDGE_MAX").unwrap_or(DEFAULT_NUDGE_MAX),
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
