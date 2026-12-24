//! When a binding is resolved again, and when a refused checkout runs again.

use reqwest::StatusCode;

use super::{Admission, BindingEvidence, BindingState, ReconcileError};
use crate::client::ApiFailure;
use crate::engine::coordinator::Trigger;
use crate::sync::{SyncRefusal, SyncTarget};

fn evidence(login: u64, cached: Option<&str>) -> BindingEvidence {
    BindingEvidence {
        login: Some(login),
        cached: cached.map(str::to_string),
    }
}

fn refusal() -> SyncRefusal {
    SyncRefusal {
        codebase_id: Some("stale".to_string()),
        blocked_by: None,
        reason: "The signed-in account has no codebase for /work/checkout.".to_string(),
        next: "Run `semctl index`.".to_string(),
    }
}

fn api_error(status: StatusCode, code: &str) -> anyhow::Error {
    anyhow::Error::new(ApiFailure::new(
        status,
        Some(code.to_string()),
        None,
        format!("refused with {code}"),
    ))
    .context("sync plan")
}

#[test]
fn a_refused_binding_runs_again_only_after_its_evidence_changes() {
    let mut state = BindingState::default();
    let before = evidence(1, Some("stale"));
    assert_eq!(
        state.admit(Trigger::Startup, &before),
        Admission::Run { resume: false }
    );
    // The sync dropped the refused codebase from the cache before it ended.
    let after = evidence(1, None);
    state.refuse(refusal(), after.clone());

    for trigger in [Trigger::Watch, Trigger::Periodic, Trigger::Explicit] {
        assert_eq!(state.admit(trigger, &after), Admission::Skip, "{trigger:?}");
    }
    let indexed = evidence(1, Some("fresh"));
    assert_eq!(
        state.admit(Trigger::Periodic, &indexed),
        Admission::Run { resume: true }
    );
    assert_eq!(
        state.target(Some("stale".to_string()), &indexed, true),
        SyncTarget::Rebind("stale".to_string())
    );
}

#[test]
fn a_checkout_that_a_file_blocks_runs_again_when_the_file_is_gone() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("blocking");
    std::fs::write(&file, "").unwrap();
    let mut state = BindingState::default();
    let current = evidence(1, Some("codebase"));
    state.refuse(
        SyncRefusal {
            blocked_by: Some(file.clone()),
            ..refusal()
        },
        current.clone(),
    );
    assert_eq!(state.admit(Trigger::Periodic, &current), Admission::Skip);

    std::fs::remove_file(&file).unwrap();

    assert_eq!(
        state.admit(Trigger::Periodic, &current),
        Admission::Run { resume: true }
    );
}

#[test]
fn a_new_first_index_runs_a_refused_checkout_into_its_codebase() {
    let mut state = BindingState::default();
    let current = evidence(1, None);
    state.admit(Trigger::Startup, &current);
    state.refuse(refusal(), current.clone());

    assert_eq!(
        state.admit(Trigger::Startup, &current),
        Admission::Run { resume: false }
    );
    assert_eq!(
        state.target(Some("registered".to_string()), &current, false),
        SyncTarget::Bound("registered".to_string())
    );
}

#[test]
fn a_new_login_resolves_the_binding_again_until_a_sync_confirms_it() {
    let mut state = BindingState::default();
    let first = evidence(1, Some("codebase"));
    state.admit(Trigger::Startup, &first);
    assert_eq!(
        state.target(Some("codebase".to_string()), &first, false),
        SyncTarget::Bound("codebase".to_string())
    );

    let second = evidence(2, None);
    state.admit(Trigger::Periodic, &second);
    assert_eq!(
        state.target(Some("codebase".to_string()), &second, false),
        SyncTarget::Rebind("codebase".to_string())
    );
    state.confirm(&second);
    assert_eq!(
        state.target(Some("codebase".to_string()), &second, false),
        SyncTarget::Bound("codebase".to_string())
    );
    assert_eq!(state.target(None, &second, false), SyncTarget::Register);
}

#[test]
fn a_confirmed_sync_clears_the_refusal() {
    let mut state = BindingState::default();
    let current = evidence(1, None);
    state.refuse(refusal(), current.clone());
    assert_eq!(state.refusal(), Some(&refusal()));

    state.confirm(&current);

    assert_eq!(state.refusal(), None);
    assert_eq!(
        state.admit(Trigger::Watch, &current),
        Admission::Run { resume: false }
    );
}

#[test]
fn only_refusals_that_a_retry_cannot_change_stop_automatic_sync() {
    let refused = ReconcileError::from_sync(anyhow::Error::new(refusal()).context("sync"));
    assert!(matches!(&refused, ReconcileError::Refused(found) if *found == refusal()));
    assert!(refused.report().ends_with("\nnext: Run `semctl index`."));

    let forbidden = ReconcileError::from_sync(api_error(StatusCode::FORBIDDEN, "Forbidden"));
    assert!(
        matches!(&forbidden, ReconcileError::Refused(found) if found.reason.contains("refused with Forbidden")),
        "{forbidden:?}"
    );

    // A codebase that the server does not know is looked up again by the sync
    // itself. When one reaches the coordinator unresolved, as from an upload,
    // the next attempt resolves it.
    for (name, error) in [
        (
            "gateway",
            api_error(StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable"),
        ),
        (
            "unresolved 404",
            api_error(StatusCode::NOT_FOUND, "CodebaseNotFound"),
        ),
        ("transport", anyhow::anyhow!("connection reset")),
    ] {
        let cause = format!("{error:#}");
        let classified = ReconcileError::from_sync(error);
        assert!(
            matches!(classified, ReconcileError::Transient(_)),
            "{name}: {cause}"
        );
        assert_eq!(classified.report(), cause, "{name} keeps every cause");
    }
}
