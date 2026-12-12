use std::time::Duration;

use reqwest::StatusCode;
use serde_json::{Value, json};

use super::{AccessDenial, describe_errors, next_step};

fn denial(access: &Value) -> AccessDenial {
    AccessDenial::from_error(&json!({"code": "CodebaseAccessDenied", "access": access}))
        .expect("a valid access object")
}

fn access(can_request: bool, requested: bool, portal: Option<&str>) -> AccessDenial {
    denial(&json!({
        "codebaseName": "Payments service", "ownerName": "Ada",
        "canRequestAccess": can_request, "accessRequested": requested,
        "linkProvider": null, "portalUrl": portal
    }))
}

fn step(access: &AccessDenial) -> String {
    next_step(
        StatusCode::FORBIDDEN,
        Some("CodebaseAccessDenied"),
        None,
        Some(access),
    )
    .expect("a denial always has a next step")
}

#[test]
fn an_error_reads_as_its_message_and_details() {
    let errors = [
        json!({"code": "ValidationError", "message": "The request failed validation.",
               "details": "topK must be between 1 and 1000."}),
        json!({"code": "NotFound", "message": "The requested resource was not found.",
               "details": "src/a.rs"}),
        json!({"code": "FileNotIndexed", "message": "source unavailable",
               "details": {"status": "Pending", "files": 2}}),
        json!({"code": "Conflict"}),
    ];

    assert_eq!(
        describe_errors(Some("ValidationError"), None, &errors),
        "The request failed validation. topK must be between 1 and 1000. The requested \
         resource was not found (src/a.rs). source unavailable (files: 2, status: Pending) \
         Conflict"
    );
    assert_eq!(
        describe_errors(None, None, &[]),
        "The server refused the request and gave no reason."
    );
}

#[test]
fn a_denied_codebase_names_the_codebase_and_its_owner() {
    assert_eq!(
        describe_errors(None, Some(&access(true, false, None)), &[]),
        "You do not have access to the codebase \"Payments service\". Ada owns it."
    );
    assert_eq!(
        describe_errors(None, Some(&access(false, false, None)), &[]),
        "You do not have access to the codebase \"Payments service\". Ada keeps it private."
    );
}

#[test]
fn a_denied_codebase_tells_how_to_request_access() {
    let url = "https://semctx.example/codebases/0199";
    assert_eq!(
        step(&access(true, false, Some(url))),
        format!(
            "Request access on {url}. Ada or a tenant administrator can share the codebase \
             with you."
        )
    );
    assert_eq!(
        step(&access(true, false, None)),
        "Request access on the page of the codebase in the semctx portal, or ask Ada or a \
         tenant administrator to share it with you."
    );
    assert_eq!(
        step(&access(true, true, Some(url))),
        "Your access request waits for Ada or a tenant administrator."
    );
    assert_eq!(
        step(&access(false, false, None)),
        "Only Ada can share it. Ask Ada for access."
    );
}

#[test]
fn a_mirrored_codebase_tells_to_link_the_provider_account() {
    let access = denial(&json!({
        "codebaseName": "Payments service", "ownerName": "Ada",
        "canRequestAccess": true, "accessRequested": true, "linkProvider": "GitHub"
    }));

    assert!(
        step(&access).ends_with(
            " The codebase follows the access of GitHub: link your GitHub account in the \
             semctx portal, and your GitHub access applies."
        ),
        "{}",
        step(&access)
    );
}

#[test]
fn a_codebase_that_is_not_found_may_belong_to_another_tenant() {
    let id = "0199a2b3-0000-7000-8000-000000000001";
    let errors = [json!({"code": "CodebaseNotFound",
                         "message": "The specified codebase was not found.", "details": id})];

    assert_eq!(
        describe_errors(Some("CodebaseNotFound"), None, &errors),
        format!(
            "The codebase {id} was not found. It does not exist, or it belongs to another tenant."
        )
    );
    let next = next_step(StatusCode::NOT_FOUND, Some("CodebaseNotFound"), None, None)
        .expect("a missing codebase has a next step");
    assert!(
        next.contains("semctl auth tenants --switch <tenant>"),
        "{next}"
    );
}

#[test]
fn credentials_tenants_indexing_and_rate_limits_have_a_next_step() {
    let next = |status, code: Option<&str>, delay| next_step(status, code, delay, None);

    assert_eq!(
        next(StatusCode::UNAUTHORIZED, None, None).as_deref(),
        Some("Sign in again with `semctl auth login`.")
    );
    assert!(
        next(StatusCode::FORBIDDEN, Some("TenantBindingDenied"), None)
            .is_some_and(|step| step.contains("semctl auth tenants"))
    );
    assert!(
        next(StatusCode::CONFLICT, Some("CodebaseNotIndexed"), None)
            .is_some_and(|step| step.contains("semctl index"))
    );
    assert_eq!(
        next(
            StatusCode::TOO_MANY_REQUESTS,
            Some("RateLimited"),
            Some(Duration::from_secs(30))
        )
        .as_deref(),
        Some("Wait 30 s, then try again.")
    );
    assert_eq!(next(StatusCode::INTERNAL_SERVER_ERROR, None, None), None);
    assert_eq!(
        next(StatusCode::BAD_REQUEST, Some("ValidationError"), None),
        None
    );
}
