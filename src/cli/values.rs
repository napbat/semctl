//! Checks of the global flag values `--server`, `--tenant`, and `--codebase`.
//!
//! Each value can come from its flag or from its environment variable. A value
//! copied from a file often ends with a line break, so surrounding whitespace
//! is removed. A value that is still not usable is refused here, at the
//! invocation boundary, with an error that names the flag and the variable. A
//! value that is only whitespace becomes blank, and a blank value falls through
//! to the next configured source.

/// The `--server` / `SEMCTX_SERVER` value, without surrounding whitespace.
pub(crate) fn server(raw: &str) -> Result<String, String> {
    let value = raw.trim();
    if value.chars().any(char::is_control) {
        return Err(
            "--server / SEMCTX_SERVER holds a line break or another control character inside \
             the URL"
                .into(),
        );
    }
    Ok(value.to_string())
}

/// The `--tenant` / `SEMCTX_TENANT` value, without surrounding whitespace.
/// It becomes the `X-Tenant-Id` header, so it must be one header token.
pub(crate) fn tenant(raw: &str) -> Result<String, String> {
    let value = raw.trim();
    if !value.is_empty() && !crate::client::header::is_header_token(value) {
        return Err(
            "--tenant / SEMCTX_TENANT holds a space, a line break, or another character that \
             the X-Tenant-Id header cannot carry. Set it to the tenant slug or Guid alone."
                .into(),
        );
    }
    Ok(value.to_string())
}

/// The `--codebase` / `SEMCTX_CODEBASE` value, without surrounding whitespace.
/// It is a codebase id or a local directory path, so a space can be part of
/// it. [`crate::codebase::selector::Selector`] reads it before any request.
pub(crate) fn codebase(raw: &str) -> Result<String, String> {
    let value = raw.trim();
    if value.chars().any(char::is_control) {
        return Err(
            "--codebase / SEMCTX_CODEBASE holds a line break or another control character. \
             Set it to a codebase id or a local directory path; `semctl inspect codebases` \
             lists the ids."
                .into(),
        );
    }
    Ok(value.to_string())
}

/// Apply `parser` to a value that did not pass through clap, such as one in
/// an attach body.
pub(crate) fn checked(
    parser: fn(&str) -> Result<String, String>,
    value: Option<String>,
) -> anyhow::Result<Option<String>> {
    value
        .map(|value| parser(&value).map_err(anyhow::Error::msg))
        .transpose()
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{codebase, server, tenant};
    use crate::cli::Cli;

    #[test]
    fn surrounding_whitespace_is_removed_from_every_value() {
        assert_eq!(
            server(" https://semctx.example\r\n").unwrap(),
            "https://semctx.example"
        );
        assert_eq!(tenant("napbat\r").unwrap(), "napbat");
        assert_eq!(
            codebase("019ff540-4ff6-77c2-8171-9c0d1d078bcd\r\n").unwrap(),
            "019ff540-4ff6-77c2-8171-9c0d1d078bcd"
        );
        assert_eq!(tenant(" \r\n").unwrap(), "");
    }

    #[test]
    fn an_unusable_value_is_refused_with_its_flag_and_variable() {
        for (error, name) in [
            (
                server("https://semctx\r.example").unwrap_err(),
                "SEMCTX_SERVER",
            ),
            (tenant("nap bat").unwrap_err(), "SEMCTX_TENANT"),
            (tenant("nap\rbat").unwrap_err(), "SEMCTX_TENANT"),
            (codebase("019ff540\r4ff6").unwrap_err(), "SEMCTX_CODEBASE"),
        ] {
            assert!(error.contains(name), "{error}");
        }
    }

    #[test]
    fn the_command_line_applies_the_checks_to_every_global_flag() {
        let cli = Cli::try_parse_from([
            "semctl",
            "--tenant",
            "napbat\r",
            "--codebase",
            "019ff540-4ff6-77c2-8171-9c0d1d078bcd\n",
            "daemon",
            "status",
        ])
        .unwrap();
        assert_eq!(cli.tenant.as_deref(), Some("napbat"));
        assert_eq!(
            cli.codebase.as_deref(),
            Some("019ff540-4ff6-77c2-8171-9c0d1d078bcd")
        );

        let error = Cli::try_parse_from(["semctl", "--tenant", "nap\rbat", "daemon", "status"])
            .unwrap_err()
            .to_string();
        assert!(error.contains("SEMCTX_TENANT"), "{error}");
    }
}
