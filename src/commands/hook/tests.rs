use super::event::{Moment, Search, SearchKind, Shell, ToolUse};
use super::scope::{SearchScope, search_scope};
use super::*;

#[test]
fn the_prompt_search_never_asks_for_a_top_k_outside_1_to_1000() {
    assert_eq!(prompt_top_k(None), Some(5), "the default");
    assert_eq!(prompt_top_k(Some(0)), None, "0 turns the search off");
    assert_eq!(prompt_top_k(Some(1)), Some(1));
    assert_eq!(prompt_top_k(Some(1000)), Some(1000));
    assert_eq!(prompt_top_k(Some(1001)), None, "the server refuses it");
    assert_eq!(
        prompt_top_k(Some(usize::MAX)),
        None,
        "the server refuses it"
    );
}

#[test]
fn unindexed_startup_notice_requires_opt_in_and_names_the_tool() {
    let message = unindexed_notice(std::path::Path::new("/repo"));
    assert!(message.contains("not indexed"), "{message}");
    assert!(
        message.contains("Do not index it automatically"),
        "{message}"
    );
    assert!(
        message.contains("ask whether they want to opt in"),
        "{message}"
    );
    assert!(message.contains("`index_codebase`"), "{message}");
    assert!(
        message.contains("codebase id or indexed directory path"),
        "{message}"
    );
}

#[test]
fn indexed_orientation_keeps_discovery_signal_without_slugs() {
    let message = indexed_orientation(&message::Steer::full(), Some("live-watched and current"));
    assert!(message.starts_with("This repository is indexed by semctl."));
    assert!(message.contains("live-watched and current"), "{message}");
    assert!(message.contains("`code`"), "{message}");
    assert!(message.contains("Omit `codebase` for this checkout"));
    assert!(message.contains("immutable codebase ID or local directory path"));
    assert!(!message.contains("indexed by semctl as"));
    assert!(!message.contains("slug"));

    let fallback = indexed_orientation(&message::Steer::full(), None);
    assert!(fallback.contains("synced automatically"), "{fallback}");
}

#[tokio::test]
async fn a_session_without_mounted_tools_gets_no_guidance() {
    use clap::Parser;

    let cli = Cli::parse_from(["semctl", "hook"]);
    let search = ToolUse::Search(Search {
        kind: SearchKind::Content,
        pattern: "authentication".into(),
        path: None,
    });
    let event = Event {
        calls: None,
        ..Event::for_test(Moment::BeforeTool(search.clone()))
    };
    let directory = tempfile::tempdir().unwrap();
    let store = state::Store::with_dir(directory.path().to_path_buf());

    assert!(session_start_context(&cli, &event, &store).await.is_none());
    let prompt = "where does authentication happen";
    assert!(user_prompt_context(&cli, &event, prompt).await.is_none());
    let (context, outcome) = pretooluse_nudge(&cli, &event, &search).await;
    assert!(context.is_none());
    assert_eq!(outcome, trace::Outcome::Unavailable);
}

#[test]
fn update_cache_rejects_missing_expired_and_future_timestamps() {
    let mut state = state::NudgeState::default();
    assert!(!update_cache_is_fresh(&state, 100));

    state.update_checked_at = 100;
    assert!(update_cache_is_fresh(&state, 100));
    assert!(update_cache_is_fresh(&state, 100 + UPDATE_CACHE_TTL_SECS));
    assert!(!update_cache_is_fresh(&state, 101 + UPDATE_CACHE_TTL_SECS));
    assert!(!update_cache_is_fresh(&state, 99));
}

#[test]
fn update_notice_is_silent_when_current_and_one_shot_when_newer() {
    let mut current = state::NudgeState {
        update_checked_at: 100,
        ..Default::default()
    };
    assert!(take_update_notice(&mut current).is_none());
    assert!(!current.update_notice_emitted);

    let mut outdated = state::NudgeState {
        update_checked_at: 100,
        update_latest_version: "9.8.7".into(),
        ..Default::default()
    };
    let notice = take_update_notice(&mut outdated).expect("newer version surfaces");
    assert!(notice.contains("v9.8.7"));
    assert!(notice.contains("Tell the user"));
    assert!(notice.contains("semctl upgrade"));
    assert!(outdated.update_notice_emitted);
    assert!(
        take_update_notice(&mut outdated).is_none(),
        "same session stays silent after the first notice"
    );
}

#[test]
fn session_context_combines_only_present_parts() {
    assert_eq!(combine_context(None, None), None);
    assert_eq!(
        combine_context(Some("orientation".into()), None).as_deref(),
        Some("orientation")
    );
    assert_eq!(
        combine_context(None, Some("update".into())).as_deref(),
        Some("update")
    );
    assert_eq!(
        combine_context(Some("orientation".into()), Some("update".into())).as_deref(),
        Some("orientation\n\nupdate")
    );
}

use std::sync::atomic::{AtomicU64, Ordering};
static NEXT: AtomicU64 = AtomicU64::new(0);

const T: escalation::Thresholds = escalation::Thresholds {
    grace: 1,
    cooldown: 3,
    max: 4,
};

/// A store rooted at a unique temp dir, auto-removed on drop.
struct TempStore {
    store: state::Store,
    dir: std::path::PathBuf,
}
impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
fn temp_store() -> TempStore {
    let dir = std::env::temp_dir().join(format!(
        "semctl-nudge-adv-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    TempStore {
        store: state::Store::with_dir(dir.clone()),
        dir,
    }
}

#[test]
fn advance_grace_is_silent_but_counts() {
    let t = temp_store();
    assert!(advance(&t.store, "s1", "", &T).is_none()); // n=1 ≤ grace
    assert_eq!(t.store.load("s1").eligible_count, 1, "count persisted");
}

#[test]
fn advance_fires_tier_one_then_two() {
    let t = temp_store();
    // Seed: one grace call already happened.
    t.store.save(
        "s1",
        &state::NudgeState {
            eligible_count: 1,
            ..Default::default()
        },
    );
    let (st, tier) = advance(&t.store, "s1", "", &T).expect("fires at n=2");
    assert_eq!(tier, escalation::Tier::One);
    assert_eq!(st.eligible_count, 2);

    // Seed just before the Tier-2 boundary (last nudge at n=2).
    t.store.save(
        "s1",
        &state::NudgeState {
            eligible_count: 4,
            nudges_fired: 1,
            last_nudge_at_count: 2,
            ..Default::default()
        },
    );
    let (_st, tier) = advance(&t.store, "s1", "", &T).expect("fires at n=5");
    assert_eq!(tier, escalation::Tier::Two);
}

#[test]
fn advance_cooldown_is_silent_and_persists() {
    let t = temp_store();
    // Just fired at n=2; n=3 is inside the 3-call cooldown.
    t.store.save(
        "s1",
        &state::NudgeState {
            eligible_count: 2,
            nudges_fired: 1,
            last_nudge_at_count: 2,
            ..Default::default()
        },
    );
    assert!(advance(&t.store, "s1", "", &T).is_none());
    assert_eq!(
        t.store.load("s1").eligible_count,
        3,
        "count advanced under cooldown"
    );
}

#[test]
fn advance_dedups_within_a_turn_without_counting() {
    let t = temp_store();
    let mut seeded = state::NudgeState {
        eligible_count: 4,
        ..Default::default()
    };
    seeded.remember_prompt("p1");
    t.store.save("s1", &seeded);
    // Same prompt_id → no nudge, and the count must not advance.
    assert!(advance(&t.store, "s1", "p1", &T).is_none());
    assert_eq!(
        t.store.load("s1").eligible_count,
        4,
        "dedup does not increment"
    );
}

#[test]
fn compliance_cools_immediate_searches_then_rearms() {
    let t = temp_store();
    let mut st = state::NudgeState::default();
    st.remember_prompt("p1");
    st.record_semctx_use("p1");
    t.store.save("s1", &st);

    let streak = state::ComplianceRearm::AfterBroadSearches(3);
    assert!(compliance_suppresses(&t.store, "s1", "p1", streak));
    assert!(compliance_suppresses(&t.store, "s1", "p1", streak));
    assert!(!compliance_suppresses(&t.store, "s1", "p1", streak));

    assert!(
        advance(&t.store, "s1", "p1", &T).is_none(),
        "normal grace applies after the compliance streak"
    );
    let (st, tier) = advance(&t.store, "s1", "p1", &T).expect("fourth later search re-nudges");
    assert_eq!(tier, escalation::Tier::One);
    assert_eq!(st.eligible_count, 2);
}

#[test]
fn new_prompt_rearms_compliance_with_normal_grace() {
    let t = temp_store();
    let mut st = state::NudgeState::default();
    st.record_semctx_use("p1");
    t.store.save("s1", &st);

    assert!(compliance_suppresses(
        &t.store,
        "s1",
        "p1",
        state::ComplianceRearm::NextPrompt
    ));
    assert!(!compliance_suppresses(
        &t.store,
        "s1",
        "p2",
        state::ComplianceRearm::NextPrompt
    ));
    assert!(advance(&t.store, "s1", "p2", &T).is_none());
    assert_eq!(t.store.load("s1").eligible_count, 1);
}

#[test]
fn finalize_unavailable_persists_count_but_does_not_fire() {
    let st = state::NudgeState {
        eligible_count: 5,
        nudges_fired: 1,
        ..Default::default()
    };
    let (msg, out) = finalize(
        st,
        escalation::Tier::Two,
        &message::Steer::full(),
        SearchKind::Content,
        Some("x"),
        "p1",
        false,
    );
    assert!(msg.is_none(), "unavailable → no message");
    assert_eq!(out.nudges_fired, 1, "not incremented when unavailable");
    assert!(
        !out.already_nudged("p1"),
        "prompt not remembered when unavailable"
    );
    assert_eq!(
        out.eligible_count, 5,
        "advanced count preserved for re-evaluation"
    );
}

#[test]
fn finalize_available_fires_and_records() {
    let st = state::NudgeState {
        eligible_count: 5,
        nudges_fired: 1,
        ..Default::default()
    };
    let (msg, out) = finalize(
        st,
        escalation::Tier::Two,
        &message::Steer::full(),
        SearchKind::Content,
        Some("parse_config"),
        "p1",
        true,
    );
    let msg = msg.expect("available → fires");
    assert!(msg.contains("parse_config"), "tier-2 symbol copy");
    assert_eq!(out.nudges_fired, 2);
    assert_eq!(out.last_nudge_at_count, 5);
    assert!(
        out.already_nudged("p1"),
        "prompt remembered so the turn won't re-nudge"
    );
}

#[test]
fn finalize_filename_kind_routes_to_code() {
    let st = state::NudgeState {
        eligible_count: 5,
        ..Default::default()
    };
    let (msg, _) = finalize(
        st,
        escalation::Tier::Two,
        &message::Steer::full(),
        SearchKind::Filename,
        None,
        "p1",
        true,
    );
    let msg = msg.unwrap();
    assert!(msg.contains("mcp__semctx__code"));
    assert!(msg.contains("file discovery"));
}

struct ScopeFixture {
    base: PathBuf,
    repo: PathBuf,
    cwd: PathBuf,
    inrepo_dir: PathBuf,
    inrepo_file: PathBuf,
    outside_file: PathBuf,
}

impl Drop for ScopeFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn scope_fixture() -> ScopeFixture {
    let base = std::env::temp_dir().join(format!(
        "semctl-scope-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let repo = base.join("repo");
    let cwd = repo.join("crate").join("src"); // host launched in a subdir
    let inrepo_dir = repo.join("server");
    let outside_dir = base.join("elsewhere");
    for dir in [
        repo.join(".git"),
        cwd.clone(),
        inrepo_dir.clone(),
        outside_dir.clone(),
    ] {
        std::fs::create_dir_all(&dir).unwrap();
    }
    let inrepo_file = repo.join("server.rs");
    let extra_a = cwd.join("a.rs");
    let extra_b = cwd.join("b.rs");
    let extra_c = cwd.join("c.rs");
    let outside_file = outside_dir.join("notes.txt");
    for file in [
        cwd.join("lib.rs"),
        inrepo_file.clone(),
        extra_a,
        extra_b,
        extra_c,
        outside_file.clone(),
    ] {
        std::fs::write(file, "needle").unwrap();
    }
    ScopeFixture {
        base,
        repo,
        cwd,
        inrepo_dir,
        inrepo_file,
        outside_file,
    }
}

#[test]
fn search_scope_distinguishes_broad_single_file_and_outside_targets() {
    use SearchScope::{BroadOrUnknown, OutsideRepo, SingleFile};

    let fixture = scope_fixture();
    let cwd = fixture.cwd.to_str().unwrap();
    let text = |path: &std::path::Path| path.to_str().unwrap().to_string();
    let (repo, directory) = (text(&fixture.repo), text(&fixture.inrepo_dir));
    let (inside, outside) = (text(&fixture.inrepo_file), text(&fixture.outside_file));
    let search = |kind, pattern: &str, path: Option<&str>| {
        ToolUse::Search(Search {
            kind,
            pattern: pattern.into(),
            path: path.map(str::to_string),
        })
    };
    let content = |path: Option<&str>| search(SearchKind::Content, "needle", path);
    let names = |pattern: &str| search(SearchKind::Filename, pattern, Some(&repo));
    let shell = |command: String| ToolUse::Shell {
        command,
        shell: Shell::Platform,
    };

    for (tool, expected) in [
        (content(None), BroadOrUnknown),
        (content(Some("missing.rs")), BroadOrUnknown),
        (content(Some(&directory)), BroadOrUnknown),
        (content(Some("lib.rs")), SingleFile),
        (content(Some(&inside)), SingleFile),
        (content(Some(&outside)), OutsideRepo),
        (names("server.rs"), SingleFile),
        (names("*.rs"), BroadOrUnknown),
        (shell(format!("rg needle {inside}")), SingleFile),
        (shell(format!("rg -n needle {inside}")), SingleFile),
        (shell(format!("rg -n -A8 needle {inside}")), SingleFile),
        (
            shell("rg -n -B 3 -A 5 needle lib.rs a.rs".into()),
            SingleFile,
        ),
        (
            shell("rg -ni --no-heading -e needle lib.rs a.rs b.rs".into()),
            SingleFile,
        ),
        (
            shell("rg -n needle lib.rs a.rs b.rs c.rs".into()),
            BroadOrUnknown,
        ),
        (shell(format!("rg -rn needle {inside}")), BroadOrUnknown),
        (shell(format!("rg needle {outside}")), OutsideRepo),
        (shell(format!("rg --glob '*.rs' {outside}")), BroadOrUnknown),
        (shell(format!("rg needle {inside} | sort")), BroadOrUnknown),
        (shell(format!("grep -n 'fn main' {inside}")), SingleFile),
        (shell(format!("rg \"a|b; c\" '{inside}'")), SingleFile),
        (shell(format!("rg 'fn main' {directory}")), BroadOrUnknown),
        (shell(format!("rg 'a b' {inside}; rg c .")), BroadOrUnknown),
        (ToolUse::Other, BroadOrUnknown),
    ] {
        assert_eq!(search_scope(&tool, cwd), expected, "{tool:?}");
    }
    assert_eq!(search_scope(&content(Some(&outside)), ""), BroadOrUnknown);
}

#[test]
fn prompt_retrieval_gate_routes_generic_and_precise_intents() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/plugins/semctx/skills/codebase-retrieval/evals.json"
    );
    let raw = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    let evals: serde_json::Value = serde_json::from_str(&raw).expect("valid eval JSON");
    assert_eq!(evals["schema_version"], 1);

    for prompt in evals["hook_injection"]["should_search"]
        .as_array()
        .expect("should_search cases")
    {
        let prompt = prompt.as_str().expect("prompt string");
        assert_eq!(
            prompt_route(prompt),
            PromptRoute::CandidateSearch,
            "{prompt}"
        );
    }
    for prompt in evals["hook_injection"]["model_routed"]
        .as_array()
        .expect("model_routed cases")
    {
        let prompt = prompt.as_str().expect("prompt string");
        assert_eq!(prompt_route(prompt), PromptRoute::ModelRouted, "{prompt}");
    }
    for prompt in evals["hook_injection"]["should_not_search"]
        .as_array()
        .expect("should_not_search cases")
    {
        let prompt = prompt.as_str().expect("prompt string");
        assert_eq!(prompt_route(prompt), PromptRoute::None, "{prompt}");
    }
}

// Drift guard for the shared hook contract: keep every event wired and bounded.
// `crate::host::lifecycle` checks the matchers.
#[test]
fn shared_hooks_are_wired_and_bounded() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/plugins/semctx/hooks/hooks.json"
    );
    let raw = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    let v: serde_json::Value = serde_json::from_str(&raw).expect("hooks.json is valid JSON");

    let pre = v["hooks"]["PreToolUse"]
        .as_array()
        .expect("PreToolUse block present");
    assert_eq!(pre.len(), 2, "search routing + silent semctx compliance");
    let search_entry = &pre[0];
    assert_eq!(
        search_entry["hooks"][0]["command"], "semctl hook",
        "PreToolUse search → semctl hook"
    );

    let compliance_entry = &pre[1];
    assert_eq!(
        compliance_entry["matcher"],
        "mcp__semctx__.*|mcp__plugin_semctx_semctx__.*"
    );
    assert_eq!(compliance_entry["hooks"][0]["command"], "semctl hook");
    assert_eq!(compliance_entry["hooks"][0]["timeout"], 2);
    assert!(
        compliance_entry["hooks"][0].get("statusMessage").is_none(),
        "compliance recording stays invisible"
    );

    for event in [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "PostToolUseFailure",
        "SubagentStart",
    ] {
        let cmd = &v["hooks"][event][0]["hooks"][0]["command"];
        assert_eq!(cmd, "semctl hook", "{event} → semctl hook");
        assert!(
            v["hooks"][event][0]["hooks"][0]["timeout"]
                .as_u64()
                .is_some_and(|timeout| timeout <= 12),
            "{event} must have a bounded timeout"
        );
        assert!(
            v["hooks"][event][0]["hooks"][0]["statusMessage"]
                .as_str()
                .is_some_and(|message| !message.is_empty()),
            "{event} should explain its visible work"
        );
    }
}
