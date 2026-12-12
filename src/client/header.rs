//! Request header values built from invocation and stored values.
//!
//! A value that reaches a header comes from a flag, an environment variable,
//! the config file, or the credential store. A stray line break or other
//! control character in such a value makes the HTTP library refuse the whole
//! request with an error that names neither the header nor the value. These
//! functions build each header value explicitly, so a refusal names the
//! header and where its value came from.

use anyhow::{Result, anyhow};
use reqwest::header::HeaderValue;

/// Whether `value` is one token that a header can carry: visible ASCII only,
/// with no space and no control character. Access tokens, tenant slugs and
/// ids, and checkout digests all have this form.
pub(crate) fn is_header_token(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_graphic())
}

/// The value of header `name`. `origin` names where the value came from, such
/// as `SEMCTX_TENANT`. A secret is never part of the error.
pub(crate) fn token_value(name: &str, origin: &str, value: &str) -> Result<HeaderValue> {
    if !is_header_token(value) {
        return Err(anyhow!(
            "the {name} header cannot carry the value from {origin}: it holds a space, a line \
             break, or another character that an HTTP header cannot carry"
        ));
    }
    HeaderValue::from_str(value)
        .map_err(|_| anyhow!("the {name} header cannot carry the value from {origin}"))
}

/// The `Authorization` value for a bearer `token` from `origin`.
pub(crate) fn bearer(token: &str, origin: &str) -> Result<HeaderValue> {
    // Checked as a token first, so the error never contains the credential.
    token_value("Authorization", origin, token)?;
    let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| anyhow!("the Authorization header cannot carry the token from {origin}"))?;
    value.set_sensitive(true);
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::{bearer, is_header_token, token_value};

    #[test]
    fn a_header_token_has_no_whitespace_or_control_character() {
        assert!(is_header_token("napbat"));
        assert!(is_header_token("eyJhbGciOi.eyJzdWIi.c2ln"));
        for value in ["", "napbat\r", "nap bat", "napbat\n", "\tnapbat", "tenänt"] {
            assert!(!is_header_token(value), "{value:?}");
        }
    }

    #[test]
    fn a_refused_value_names_the_header_and_its_origin_but_not_the_secret() {
        let error = bearer("secret-token\r", "SEMCTX_TOKEN")
            .unwrap_err()
            .to_string();
        assert!(error.contains("Authorization header"), "{error}");
        assert!(error.contains("SEMCTX_TOKEN"), "{error}");
        assert!(!error.contains("secret-token"), "{error}");

        let error = token_value("X-Tenant-Id", "SEMCTX_TENANT", "napbat\r")
            .unwrap_err()
            .to_string();
        assert!(error.contains("X-Tenant-Id header"), "{error}");
        assert!(error.contains("SEMCTX_TENANT"), "{error}");
    }

    #[test]
    fn a_bearer_value_is_marked_sensitive() {
        let value = bearer("token", "the stored login").unwrap();
        assert_eq!(value.to_str().unwrap(), "Bearer token");
        assert!(value.is_sensitive());
    }
}
