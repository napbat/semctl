//! Refusals of a sync plan that end the sync without a lookup.
//!
//! A lookup drops a cached mapping from the user's configuration, so the
//! recovery paths are covered by the process-isolated tests in
//! `tests/stale_codebase.rs`.

use std::path::Path;

use super::{Binding, SyncTarget, refusal};
use crate::client::Client;
use crate::client::api::SyncManifestRequest;
use crate::client::stub::{Reply, Stub};

fn manifest() -> SyncManifestRequest {
    SyncManifestRequest {
        files: Vec::new(),
        source_id: "source".to_string(),
        vcs: None,
    }
}

fn refused(status: &'static str, error: &str) -> Reply {
    Reply::Answer {
        status,
        headers: Vec::new(),
        body: format!(r#"{{"success":false,"errors":[{error}]}}"#),
    }
}

async fn plan(stub: &Stub, target: SyncTarget) -> anyhow::Error {
    let client = Client::for_test_server(&stub.url);
    let dir = Path::new("/semctl-binding-test-checkout");
    Binding::resolve(&client, dir, target)
        .await
        .expect("a named target resolves without a request")
        .plan(&client, dir, &manifest())
        .await
        .expect_err("the server refused the plan")
}

#[tokio::test]
async fn a_pinned_codebase_that_the_server_does_not_know_is_refused_without_a_lookup() {
    let stub = Stub::serve(vec![refused(
        "404 Not Found",
        r#"{"code":"CodebaseNotFound","message":"The codebase was not found.","details":"pinned"}"#,
    )])
    .await;

    let error = plan(&stub, SyncTarget::Pinned("pinned".to_string())).await;

    let refusal = refusal(&error).expect("a pinned codebase is not looked up again");
    assert_eq!(refusal.codebase_id.as_deref(), Some("pinned"));
    assert!(
        refusal.reason.contains("pinned was not found"),
        "{refusal:?}"
    );
    assert!(refusal.next.contains("semctl auth tenants"), "{refusal:?}");
    assert_eq!(
        stub.request_lines(),
        ["POST /v1/codebases/pinned/sync HTTP/1.1"]
    );
}

#[tokio::test]
async fn a_forbidden_sync_is_a_readable_refusal_and_not_a_retry() {
    let stub = Stub::serve(vec![refused(
        "403 Forbidden",
        r#"{"code":"Forbidden","message":"Access denied.","details":"This checkout writes to a copy you do not own."}"#,
    )])
    .await;

    let error = plan(&stub, SyncTarget::Bound("project".to_string())).await;

    let refusal = refusal(&error).expect("a 403 cannot succeed on a retry");
    assert_eq!(
        refusal.reason,
        "Access denied. This checkout writes to a copy you do not own. (HTTP 403 Forbidden, Forbidden)"
    );
    assert!(refusal.next.contains("semctl auth login"), "{refusal:?}");
    assert_eq!(
        error.to_string(),
        format!("{}\nnext: {}", refusal.reason, refusal.next)
    );
    assert_eq!(stub.requests(), 1);
}

#[tokio::test]
async fn a_gateway_failure_of_the_plan_stays_retryable() {
    let stub = Stub::serve(vec![Reply::gateway("503 Service Unavailable")]).await;

    let error = plan(&stub, SyncTarget::Bound("project".to_string())).await;

    assert!(refusal(&error).is_none(), "{error:#}");
    assert!(format!("{error:#}").starts_with("sync plan: "), "{error:#}");
    assert_eq!(stub.requests(), 1, "a plan can write, so it is not resent");
}
