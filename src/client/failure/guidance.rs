//! The text of a failure for a person: the reason, and the next step.
//!
//! The server gives one fixed `message` for each error code and puts the
//! varying part in `details`. A refusal of a codebase that a member of its
//! tenant may not read also carries `access` (see `CodebaseAccessDenialDto`
//! in the semctx server). A caller of another tenant gets 404
//! `CodebaseNotFound` instead, so the answer never confirms that a codebase of
//! another tenant exists.

use std::fmt::Write as _;
use std::time::Duration;

use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::Value;

pub(super) const CODEBASE_NOT_FOUND: &str = "CodebaseNotFound";
pub(super) const CODEBASE_ACCESS_DENIED: &str = "CodebaseAccessDenied";
const CODEBASE_NOT_INDEXED: &str = "CodebaseNotIndexed";

/// What a member of the tenant may know about a codebase that they may not
/// read.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AccessDenial {
    codebase_name: String,
    owner_name: String,
    can_request_access: bool,
    access_requested: bool,
    /// The provider whose account the member has not linked, when the
    /// codebase mirrors the access of that provider.
    #[serde(default)]
    link_provider: Option<String>,
    /// The portal page of the codebase, where the member can ask for access.
    #[serde(default)]
    portal_url: Option<String>,
}

impl AccessDenial {
    /// The `access` object of one error, when the error has a valid one.
    pub(super) fn from_error(error: &Value) -> Option<Self> {
        serde_json::from_value(field(error, "access")?.clone()).ok()
    }
}

/// A field of an error object, with any case of its name.
fn field<'a>(error: &'a Value, name: &str) -> Option<&'a Value> {
    error
        .as_object()?
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value)
}

/// A non-empty text field of an error object.
fn text<'a>(error: &'a Value, name: &str) -> Option<&'a str> {
    field(error, name)?
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// The reason of a failure, as a person reads it: the message of each error
/// with its details. `code` is the first error code.
pub(super) fn describe_errors(
    code: Option<&str>,
    access: Option<&AccessDenial>,
    errors: &[Value],
) -> String {
    if let Some(access) = access {
        let owner = &access.owner_name;
        let rule = if access.can_request_access {
            format!("{owner} owns it.")
        } else {
            format!("{owner} keeps it private.")
        };
        return format!(
            "You do not have access to the codebase \"{}\". {rule}",
            access.codebase_name
        );
    }
    if code.is_some_and(|code| code.eq_ignore_ascii_case(CODEBASE_NOT_FOUND)) {
        // The server puts the codebase id in the details. Another text is not
        // an id, and stays out of this sentence.
        let id = errors
            .first()
            .and_then(|error| text(error, "details"))
            .filter(|id| !id.contains(char::is_whitespace));
        return format!(
            "The codebase{} was not found. It does not exist, or it belongs to another tenant.",
            id.map_or_default(|id| format!(" {id}"))
        );
    }
    let reasons: Vec<String> = errors.iter().map(describe_error).collect();
    if reasons.is_empty() {
        "The server refused the request and gave no reason.".to_owned()
    } else {
        reasons.join(" ")
    }
}

/// The `details` of an error as text. An object reads as `name: value`
/// pairs, so a structured detail stays readable without its JSON syntax.
fn details(error: &Value) -> Option<String> {
    fn plain(value: &Value) -> String {
        value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned)
    }
    match field(error, "details")? {
        Value::String(text) => Some(text.trim().to_owned()).filter(|text| !text.is_empty()),
        Value::Null => None,
        Value::Object(fields) => Some(
            fields
                .iter()
                .map(|(name, value)| format!("{name}: {}", plain(value)))
                .collect::<Vec<_>>()
                .join(", "),
        )
        .filter(|text| !text.is_empty()),
        other => Some(plain(other)),
    }
}

fn describe_error(error: &Value) -> String {
    match (text(error, "message"), details(error).as_deref()) {
        (Some(message), Some(details)) if details.ends_with('.') => {
            format!("{message} {details}")
        }
        (Some(message), Some(details)) => match message.strip_suffix('.') {
            Some(sentence) => format!("{sentence} ({details})."),
            None => format!("{message} ({details})"),
        },
        (Some(message), None) => message.to_owned(),
        (None, Some(details)) => details.to_owned(),
        (None, None) => text(error, "code").map_or_else(|| error.to_string(), str::to_owned),
    }
}

/// What a person can do about a failure. `None` when the failure does not
/// tell it.
pub(super) fn next_step(
    status: StatusCode,
    code: Option<&str>,
    retry_after: Option<Duration>,
    access: Option<&AccessDenial>,
) -> Option<String> {
    if let Some(access) = access {
        return Some(access_step(access));
    }
    let is = |name: &str| code.is_some_and(|code| code.eq_ignore_ascii_case(name));
    if is(CODEBASE_NOT_FOUND) {
        return Some(
            "Check the codebase id. A codebase of another tenant needs that tenant: run \
             `semctl auth tenants` to list your tenants, and select one with \
             `semctl auth tenants --switch <tenant>` or `--tenant <tenant>`."
                .to_owned(),
        );
    }
    if is("TenantBindingDenied") || is("TenantNotFound") || is("TenantRequired") {
        return Some(
            "Run `semctl auth tenants` to list your tenants, and select one with \
             `semctl auth tenants --switch <tenant>`."
                .to_owned(),
        );
    }
    if is(CODEBASE_NOT_INDEXED) {
        return Some(
            "Run `semctl index` in the checkout, or wait until its first index completes."
                .to_owned(),
        );
    }
    if status == StatusCode::UNAUTHORIZED || is("Unauthorized") || is("InvalidCredentials") {
        return Some("Sign in again with `semctl auth login`.".to_owned());
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Some(retry_after.map_or_else(
            || "Wait a moment, then try again.".to_owned(),
            |delay| format!("Wait {} s, then try again.", delay.as_secs().max(1)),
        ));
    }
    None
}

fn access_step(access: &AccessDenial) -> String {
    let owner = &access.owner_name;
    let mut step = if access.access_requested {
        format!("Your access request waits for {owner} or a tenant administrator.")
    } else if access.can_request_access {
        match &access.portal_url {
            Some(url) => format!(
                "Request access on {url}. {owner} or a tenant administrator can share the \
                 codebase with you."
            ),
            None => format!(
                "Request access on the page of the codebase in the semctx portal, or ask \
                 {owner} or a tenant administrator to share it with you."
            ),
        }
    } else {
        format!("Only {owner} can share it. Ask {owner} for access.")
    };
    if let Some(provider) = &access.link_provider {
        write!(
            step,
            " The codebase follows the access of {provider}: link your {provider} account in \
             the semctx portal, and your {provider} access applies."
        )
        .expect("writing to a String cannot fail");
    }
    step
}

#[cfg(test)]
mod tests;
