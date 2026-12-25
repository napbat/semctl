//! The invocation context of one session.
//!
//! [`SessionContext`] is the only way per-session invocation state enters the
//! rest of the program. Everything that used to be read from the process — the
//! working directory, `SEMCTX_TOKEN`, `SEMCTX_MCP_RESYNC_SECS`,
//! `SEMCTX_TOOL_DEADLINE_SECS`, and `SEMCTX_MCP_UPDATE_CHECK` — is read once,
//! here, and then passed explicitly.
//!
//! That separation is what lets one process serve several sessions. A process
//! has one environment and one working directory; a session must not be
//! described by them.

mod credentials;

use std::{path::PathBuf, time::Duration};

use anyhow::{Context, Result, ensure};

use crate::cli::{Cli, Command, values};
use crate::commands::code::{FIXTURE_ENV, SIMULATE_RTT_ENV};
use crate::ipc::handshake::{SessionRequest, Token};

pub(crate) use credentials::{CredentialScope, CredentialSource, EnvToken};

/// Seconds between periodic re-syncs. Unset means the built-in default.
const RESYNC_SECS_VAR: &str = "SEMCTX_MCP_RESYNC_SECS";
/// Longest re-sync interval a session may ask for: seven days.
///
/// The interval reaches a coordinator's periodic timer as an offset from now.
/// A value near the numeric limit would overflow that arithmetic, and it is
/// external data: it arrives from an environment variable or from an attach
/// body. Seven days is far longer than any real backstop and safely inside
/// every instant this program computes from it.
const MAX_RESYNC_SECS: u64 = 7 * 24 * 60 * 60;
/// Seconds that one read-only tool call may take before the server ends it.
const TOOL_DEADLINE_VAR: &str = "SEMCTX_TOOL_DEADLINE_SECS";
/// The default call deadline. A host can end an MCP request after 30 seconds,
/// so the server must answer, or report a failure, before that.
const DEFAULT_TOOL_DEADLINE_SECS: u64 = 25;
/// Shortest call deadline a session may ask for. A shorter deadline would end
/// calls that need one ordinary round trip and one retry.
const MIN_TOOL_DEADLINE_SECS: u64 = 5;
/// Longest call deadline a session may ask for: ten minutes.
///
/// The deadline is added to the current instant, and it is external data: it
/// arrives from an environment variable or from an attach body. A bound keeps
/// a value near the numeric limit from overflowing that arithmetic.
const MAX_TOOL_DEADLINE_SECS: u64 = 600;
/// `0` turns the startup update check off. Any other value leaves it on.
const UPDATE_CHECK_VAR: &str = "SEMCTX_MCP_UPDATE_CHECK";

/// Every environment variable that describes one session.
///
/// A daemon serves several sessions, so none of these may describe the daemon
/// process itself. The client removes them from the environment of a daemon it
/// spawns, and a daemon that still finds one warns that it is ignored.
///
/// `SEMCTX_SERVER`, `SEMCTX_TENANT`, and `SEMCTX_CODEBASE` are declared as
/// clap fallbacks on the global flags in [`crate::cli`]; the others are read
/// in this module.
pub(crate) const PER_SESSION_VARS: [&str; 9] = [
    credentials::TOKEN_VAR,
    "SEMCTX_SERVER",
    "SEMCTX_TENANT",
    "SEMCTX_CODEBASE",
    RESYNC_SECS_VAR,
    TOOL_DEADLINE_VAR,
    UPDATE_CHECK_VAR,
    FIXTURE_ENV,
    SIMULATE_RTT_ENV,
];

/// Validated invocation context for one session.
///
/// A standalone process builds it with [`SessionContext::from_process`]. A
/// daemon builds one per connection with [`SessionContext::from_handshake`].
#[derive(Debug)]
pub(crate) struct SessionContext {
    /// The directory the caller invoked from. Absolute. Relative selectors
    /// resolve against this field, never against the process working
    /// directory.
    pub(crate) cwd: PathBuf,
    /// Server base URL override (`--server` / `SEMCTX_SERVER`). The config file
    /// default applies when this is `None`.
    pub(crate) server: Option<String>,
    /// Active tenant override (`--tenant` / `SEMCTX_TENANT`).
    pub(crate) tenant: Option<String>,
    /// Codebase pin up front (`--codebase` / `SEMCTX_CODEBASE`).
    pub(crate) codebase: Option<String>,
    /// How this session authorizes its requests.
    pub(crate) credentials: CredentialSource,
    /// Periodic re-sync interval in seconds. `None` means the indexing default.
    pub(crate) resync_secs: Option<u64>,
    /// How long one tool call may take. A call that has no answer by then ends
    /// with a failure the caller can act on.
    pub(crate) tool_deadline: Duration,
    /// Whether this session wants the startup update check.
    pub(crate) update_check: bool,
    /// Optional offline JSON graph fixture path (`SEMCTX_CODE_FIXTURE`).
    pub(crate) code_fixture: Option<PathBuf>,
    /// Optional simulated round-trip delay for offline fixture runs
    /// (`SEMCTX_CODE_SIMULATE_RTT_MS`).
    pub(crate) code_simulate_rtt: Duration,
}

/// One reading of the per-session environment variables.
///
/// Keeping the raw strings here lets [`SessionContext::build`] stay pure, so
/// the mapping and the parsing are testable without touching the real process.
struct Environment {
    credentials: CredentialSource,
    resync_secs: Option<String>,
    tool_deadline_secs: Option<String>,
    update_check: Option<String>,
    code_fixture: Option<String>,
    code_simulate_rtt_ms: Option<String>,
}

impl SessionContext {
    /// Build the context of a session that runs in this process.
    ///
    /// This is the single place that reads the working directory and the
    /// per-session environment variables. It fails when the working directory
    /// cannot be read, because a session with no directory cannot resolve a
    /// relative selector or a launch codebase.
    pub(crate) fn from_process(cli: &Cli) -> Result<Self> {
        // `current_dir` returns an absolute path, which is the `cwd` invariant.
        let cwd = std::env::current_dir().context("read working directory")?;
        let environment = Environment {
            credentials: CredentialSource::from_environment()?,
            resync_secs: std::env::var(RESYNC_SECS_VAR).ok(),
            tool_deadline_secs: std::env::var(TOOL_DEADLINE_VAR).ok(),
            update_check: std::env::var(UPDATE_CHECK_VAR).ok(),
            code_fixture: std::env::var(FIXTURE_ENV).ok(),
            code_simulate_rtt_ms: std::env::var(SIMULATE_RTT_ENV).ok(),
        };
        Ok(Self::build(cwd, cli, environment))
    }

    /// Build the context of a session that runs in another process.
    ///
    /// This is the daemon side of the attach handshake, and the only other way
    /// a context exists. The body is external data, so it is validated here:
    /// `cwd` must be absolute, because every relative selector resolves
    /// against it and the daemon never falls back to its own working
    /// directory.
    pub(crate) fn from_handshake(request: SessionRequest) -> Result<Self> {
        ensure!(
            request.cwd.is_absolute(),
            "session working directory {} is not absolute",
            request.cwd.display()
        );
        let code_fixture = request
            .code_fixture
            .filter(|path| !path.as_os_str().is_empty())
            .map(|path| resolve_fixture_path(&request.cwd, path));
        Ok(Self {
            cwd: request.cwd,
            // External data: the same rules as the flags of this process.
            server: present(values::checked(values::server, request.server)?),
            tenant: present(values::checked(values::tenant, request.tenant)?),
            codebase: present(values::checked(values::codebase, request.codebase)?),
            // One rule decides what counts as a credential, whether the token
            // came from this process or from an attach body.
            credentials: CredentialSource::from_token(request.token.as_ref().map(Token::expose))?,
            // External data, clamped exactly as the environment value is.
            resync_secs: clamp_resync_secs(request.resync_secs),
            tool_deadline: tool_deadline_from_secs(request.tool_deadline_secs),
            update_check: request.update_check,
            code_fixture,
            code_simulate_rtt: Duration::from_millis(request.code_simulate_rtt_ms),
        })
    }

    /// Apply `semctl code` CLI flag overrides when `CodeArgs` was already
    /// moved out of [`Cli`] by the command dispatcher.
    pub(crate) fn with_code_args(
        mut self,
        fixture: Option<&std::path::Path>,
        simulate_rtt_ms: u64,
    ) -> Self {
        if let Some(path) = fixture.filter(|path| !path.as_os_str().is_empty()) {
            self.code_fixture = Some(resolve_fixture_path(&self.cwd, path.to_path_buf()));
        }
        self.code_simulate_rtt = Duration::from_millis(simulate_rtt_ms);
        self
    }

    /// A context for tests that never act on its fields. The working directory
    /// is a path no test creates, so a test that starts reading the filesystem
    /// through it fails instead of finding the process working directory.
    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self {
            cwd: PathBuf::from("/semctl-test-session"),
            server: None,
            tenant: None,
            codebase: None,
            credentials: CredentialSource::Stored,
            resync_secs: None,
            tool_deadline: Duration::from_secs(DEFAULT_TOOL_DEADLINE_SECS),
            update_check: false,
            code_fixture: None,
            code_simulate_rtt: Duration::ZERO,
        }
    }

    /// The pure mapping from one working directory, the command-line
    /// overrides, and one environment snapshot to a context.
    ///
    /// `cwd` must be absolute. The callers that obtain it — the process reader
    /// above, and later the attach handshake — own that check.
    fn build(cwd: PathBuf, cli: &Cli, environment: Environment) -> Self {
        let (cli_fixture, cli_rtt_ms) = match &cli.command {
            Command::Code(args) => (args.fixture.clone(), Some(args.simulate_rtt_ms)),
            _ => (None, None),
        };
        let code_fixture = cli_fixture
            .filter(|path| !path.as_os_str().is_empty())
            .or_else(|| present(environment.code_fixture).map(PathBuf::from))
            .map(|path| resolve_fixture_path(&cwd, path));
        let code_simulate_rtt_ms = cli_rtt_ms.unwrap_or_else(|| {
            environment
                .code_simulate_rtt_ms
                .as_deref()
                .and_then(|value| value.trim().parse().ok())
                .unwrap_or(0)
        });
        Self {
            cwd,
            // clap already folded `SEMCTX_SERVER`, `SEMCTX_TENANT`, and
            // `SEMCTX_CODEBASE` into these fields and checked them with
            // `crate::cli::values`. A value that was only whitespace is blank
            // and falls through to the next configured source.
            server: present(cli.server.clone()),
            tenant: present(cli.tenant.clone()),
            codebase: present(cli.codebase.clone()),
            credentials: environment.credentials,
            resync_secs: parse_resync_secs(environment.resync_secs.as_deref()),
            tool_deadline: tool_deadline_from_secs(parse_tool_deadline_secs(
                environment.tool_deadline_secs.as_deref(),
            )),
            update_check: update_check_enabled(environment.update_check.as_deref()),
            code_fixture,
            code_simulate_rtt: Duration::from_millis(code_simulate_rtt_ms),
        }
    }
}

impl SessionRequest {
    /// The attach body that describes `context`.
    ///
    /// This is the client side of the same mapping
    /// [`SessionContext::from_handshake`] reads, and it lives beside it so the
    /// two cannot drift: what the client sends is exactly what the context
    /// holds.
    ///
    /// The in-memory [`credentials::Secret`] becomes a wire [`Token`] here,
    /// and nowhere else. The two types stay separate on purpose: one is
    /// serializable and one is not.
    pub(crate) fn from_context(context: &SessionContext) -> Self {
        Self {
            cwd: context.cwd.clone(),
            server: context.server.clone(),
            tenant: context.tenant.clone(),
            codebase: context.codebase.clone(),
            token: match &context.credentials {
                CredentialSource::Invocation(secret) => Some(Token::new(secret.expose())),
                CredentialSource::Stored => None,
            },
            resync_secs: context.resync_secs,
            tool_deadline_secs: Some(context.tool_deadline.as_secs()),
            update_check: context.update_check,
            code_fixture: context.code_fixture.clone(),
            code_simulate_rtt_ms: u64::try_from(context.code_simulate_rtt.as_millis())
                .unwrap_or(u64::MAX),
        }
    }
}

/// Parse the re-sync interval. An absent or unreadable value means "use the
/// indexing default", which keeps a typo from disabling the drift backstop.
fn parse_resync_secs(raw: Option<&str>) -> Option<u64> {
    clamp_resync_secs(raw.and_then(|value| value.trim().parse().ok()))
}

/// Hold a re-sync interval to [`MAX_RESYNC_SECS`].
///
/// One rule for both sources: the process environment and the attach body.
fn clamp_resync_secs(secs: Option<u64>) -> Option<u64> {
    secs.map(|secs| secs.min(MAX_RESYNC_SECS))
}

/// Parse the call deadline. An absent, zero, or unreadable value means the
/// default, so a typo cannot leave a call without a bound.
fn parse_tool_deadline_secs(raw: Option<&str>) -> Option<u64> {
    raw.and_then(|value| value.trim().parse().ok())
}

/// The call deadline of a session. `None` and `0` mean the default. Any other
/// value is held to [`MIN_TOOL_DEADLINE_SECS`] and [`MAX_TOOL_DEADLINE_SECS`].
///
/// One rule for both sources: the process environment and the attach body.
fn tool_deadline_from_secs(secs: Option<u64>) -> Duration {
    let secs = match secs {
        None | Some(0) => DEFAULT_TOOL_DEADLINE_SECS,
        Some(secs) => secs.clamp(MIN_TOOL_DEADLINE_SECS, MAX_TOOL_DEADLINE_SECS),
    };
    Duration::from_secs(secs)
}

/// An override that holds a value. A blank override falls through to the
/// next configured source.
fn present(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

/// Only the exact value `0` turns the update check off.
fn update_check_enabled(raw: Option<&str>) -> bool {
    raw != Some("0")
}

/// Resolve a relative fixture path against `cwd` so the daemon (whose own
/// working directory is its endpoint directory) reads the same file.
fn resolve_fixture_path(cwd: &std::path::Path, path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    }
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, time::Duration};

    use super::{
        CredentialSource, DEFAULT_TOOL_DEADLINE_SECS, Environment, MAX_RESYNC_SECS,
        MAX_TOOL_DEADLINE_SECS, MIN_TOOL_DEADLINE_SECS, PER_SESSION_VARS, SessionContext,
        SessionRequest, Token, parse_resync_secs, parse_tool_deadline_secs,
        tool_deadline_from_secs, update_check_enabled,
    };
    use crate::cli::{Cli, Command};

    fn cli(server: Option<&str>, tenant: Option<&str>, codebase: Option<&str>) -> Cli {
        Cli {
            server: server.map(str::to_string),
            tenant: tenant.map(str::to_string),
            codebase: codebase.map(str::to_string),
            command: Command::Mcp,
        }
    }

    fn environment(resync_secs: Option<&str>, update_check: Option<&str>) -> Environment {
        Environment {
            credentials: CredentialSource::Stored,
            resync_secs: resync_secs.map(str::to_string),
            tool_deadline_secs: None,
            update_check: update_check.map(str::to_string),
            code_fixture: None,
            code_simulate_rtt_ms: None,
        }
    }

    #[test]
    fn command_line_overrides_become_session_fields() {
        let context = SessionContext::build(
            PathBuf::from("/work/checkout"),
            &cli(Some("https://example.invalid"), Some("acme"), Some("id")),
            environment(Some("15"), Some("1")),
        );

        assert_eq!(context.cwd, PathBuf::from("/work/checkout"));
        assert_eq!(context.server.as_deref(), Some("https://example.invalid"));
        assert_eq!(context.tenant.as_deref(), Some("acme"));
        assert_eq!(context.codebase.as_deref(), Some("id"));
        assert_eq!(context.resync_secs, Some(15));
        assert!(context.update_check);
        assert!(matches!(context.credentials, CredentialSource::Stored));
    }

    /// Nothing set anywhere must leave every optional field unset and keep the
    /// update check on.
    #[test]
    fn an_empty_invocation_leaves_every_override_unset() {
        let context = SessionContext::build(
            PathBuf::from("/work"),
            &cli(None, None, None),
            environment(None, None),
        );

        assert_eq!(context.server, None);
        assert_eq!(context.tenant, None);
        assert_eq!(context.codebase, None);
        assert_eq!(context.resync_secs, None);
        assert_eq!(
            context.tool_deadline,
            Duration::from_secs(DEFAULT_TOOL_DEADLINE_SECS)
        );
        assert!(context.update_check);
    }

    #[test]
    fn resync_seconds_are_parsed_and_unreadable_values_keep_the_default() {
        assert_eq!(parse_resync_secs(Some("30")), Some(30));
        assert_eq!(parse_resync_secs(Some("  30\n")), Some(30));
        assert_eq!(
            parse_resync_secs(Some("0")),
            Some(0),
            "zero is a real setting: it disables the periodic re-sync"
        );
        assert_eq!(parse_resync_secs(None), None);
        assert_eq!(parse_resync_secs(Some("")), None);
        assert_eq!(parse_resync_secs(Some("soon")), None);
        assert_eq!(parse_resync_secs(Some("-5")), None);
    }

    /// The interval becomes an offset from now in a coordinator's periodic
    /// timer. A value near the numeric limit is external data, so it is held
    /// to the documented maximum on both paths into a context.
    #[test]
    fn an_impossible_resync_interval_is_held_to_the_maximum() {
        assert_eq!(parse_resync_secs(Some("604800")), Some(MAX_RESYNC_SECS));
        assert_eq!(
            parse_resync_secs(Some(&u64::MAX.to_string())),
            Some(MAX_RESYNC_SECS)
        );
        assert_eq!(parse_resync_secs(Some("604801")), Some(MAX_RESYNC_SECS));

        let context = SessionContext::from_handshake(SessionRequest {
            resync_secs: Some(u64::MAX),
            ..request("/work", None)
        })
        .expect("an absolute working directory is accepted");
        assert_eq!(context.resync_secs, Some(MAX_RESYNC_SECS));
    }

    #[test]
    fn tool_deadline_seconds_are_parsed_and_unreadable_values_are_absent() {
        assert_eq!(parse_tool_deadline_secs(Some("40")), Some(40));
        assert_eq!(parse_tool_deadline_secs(Some("  40\n")), Some(40));
        assert_eq!(parse_tool_deadline_secs(None), None);
        assert_eq!(parse_tool_deadline_secs(Some("")), None);
        assert_eq!(parse_tool_deadline_secs(Some("soon")), None);
        assert_eq!(parse_tool_deadline_secs(Some("-5")), None);
    }

    /// A deadline of `0` would remove the bound that the setting exists to
    /// give, so it means the default, as an unreadable value does.
    #[test]
    fn a_tool_deadline_is_held_between_its_documented_bounds() {
        let secs = |value: Option<u64>| tool_deadline_from_secs(value).as_secs();

        assert_eq!(secs(None), DEFAULT_TOOL_DEADLINE_SECS);
        assert_eq!(secs(Some(0)), DEFAULT_TOOL_DEADLINE_SECS);
        assert_eq!(secs(Some(1)), MIN_TOOL_DEADLINE_SECS);
        assert_eq!(
            secs(Some(MIN_TOOL_DEADLINE_SECS - 1)),
            MIN_TOOL_DEADLINE_SECS
        );
        assert_eq!(secs(Some(MIN_TOOL_DEADLINE_SECS)), MIN_TOOL_DEADLINE_SECS);
        assert_eq!(secs(Some(40)), 40);
        assert_eq!(secs(Some(MAX_TOOL_DEADLINE_SECS)), MAX_TOOL_DEADLINE_SECS);
        assert_eq!(
            secs(Some(MAX_TOOL_DEADLINE_SECS + 1)),
            MAX_TOOL_DEADLINE_SECS
        );
        assert_eq!(secs(Some(u64::MAX)), MAX_TOOL_DEADLINE_SECS);
    }

    #[test]
    fn the_tool_deadline_comes_from_the_environment_and_is_clamped() {
        let deadline = |raw: &str| {
            SessionContext::build(
                PathBuf::from("/work"),
                &cli(None, None, None),
                Environment {
                    tool_deadline_secs: Some(raw.to_string()),
                    ..environment(None, None)
                },
            )
            .tool_deadline
        };

        assert_eq!(deadline("40"), Duration::from_secs(40));
        assert_eq!(deadline("1"), Duration::from_secs(MIN_TOOL_DEADLINE_SECS));
        assert_eq!(
            deadline("100000"),
            Duration::from_secs(MAX_TOOL_DEADLINE_SECS)
        );
        for unreadable in ["0", "", "soon", "-5"] {
            assert_eq!(
                deadline(unreadable),
                Duration::from_secs(DEFAULT_TOOL_DEADLINE_SECS),
                "{unreadable:?} must give the default"
            );
        }
    }

    /// External data: the attach body is clamped as the environment value is,
    /// and a client that predates the field leaves the default.
    #[test]
    fn the_tool_deadline_of_an_attach_body_is_clamped_and_defaults_when_absent() {
        let deadline = |secs: Option<u64>| {
            SessionContext::from_handshake(SessionRequest {
                tool_deadline_secs: secs,
                ..request("/work", None)
            })
            .expect("an absolute working directory is accepted")
            .tool_deadline
        };

        assert_eq!(deadline(Some(90)), Duration::from_secs(90));
        assert_eq!(
            deadline(Some(u64::MAX)),
            Duration::from_secs(MAX_TOOL_DEADLINE_SECS)
        );
        assert_eq!(
            deadline(None),
            Duration::from_secs(DEFAULT_TOOL_DEADLINE_SECS)
        );
    }

    /// An absolute path on every platform. `/work` has no drive prefix, so
    /// `Path::is_absolute` is false on Windows and the handshake would refuse
    /// it before the behavior under test is reached.
    fn abs(path: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!("C:{path}"))
        } else {
            PathBuf::from(path)
        }
    }

    fn request(cwd: &str, token: Option<&str>) -> SessionRequest {
        SessionRequest {
            cwd: abs(cwd),
            server: Some("https://example.invalid".to_string()),
            tenant: Some("acme".to_string()),
            codebase: Some("id".to_string()),
            token: token.map(Token::new),
            resync_secs: Some(15),
            tool_deadline_secs: Some(40),
            update_check: false,
            code_fixture: None,
            code_simulate_rtt_ms: 0,
        }
    }

    #[test]
    fn an_attach_body_becomes_the_session_context() {
        let context = SessionContext::from_handshake(request("/work/checkout", Some("wire-token")))
            .expect("an absolute working directory is accepted");

        assert_eq!(context.cwd, abs("/work/checkout"));
        assert_eq!(context.server.as_deref(), Some("https://example.invalid"));
        assert_eq!(context.tenant.as_deref(), Some("acme"));
        assert_eq!(context.codebase.as_deref(), Some("id"));
        assert_eq!(context.resync_secs, Some(15));
        assert_eq!(context.tool_deadline, Duration::from_secs(40));
        assert!(!context.update_check);
        match context.credentials {
            CredentialSource::Invocation(secret) => assert_eq!(secret.expose(), "wire-token"),
            CredentialSource::Stored => panic!("the attach token must authorize this session"),
        }
    }

    /// The daemon resolves every relative selector against this field and must
    /// never fall back to its own working directory.
    #[test]
    fn a_relative_working_directory_is_refused() {
        let error = SessionContext::from_handshake(SessionRequest {
            cwd: PathBuf::from("relative/path"),
            ..request("/work", None)
        })
        .expect_err("a relative working directory cannot resolve a selector");

        assert!(error.to_string().contains("is not absolute"), "{error:#}");
    }

    #[test]
    fn an_absent_or_blank_attach_token_means_the_stored_login() {
        for token in [None, Some(""), Some("   ")] {
            let context = SessionContext::from_handshake(request("/work", token))
                .expect("an absolute working directory is accepted");
            assert!(
                matches!(context.credentials, CredentialSource::Stored),
                "{token:?} must not be treated as a credential"
            );
        }
    }

    /// The list is what a client strips from a daemon's environment. A missing
    /// entry would let the daemon describe every session with its own value.
    /// The client sends exactly what its context holds, and the daemon reads
    /// exactly that back. A field added to one side without the other would
    /// fail here.
    #[test]
    fn a_context_round_trips_through_an_attach_body() {
        let context = SessionContext::build(
            abs("/work/checkout"),
            &cli(Some("https://example.invalid"), Some("acme"), Some("id")),
            Environment {
                credentials: CredentialSource::from_test_token("round-trip-token"),
                resync_secs: Some("45".to_string()),
                tool_deadline_secs: Some("75".to_string()),
                update_check: Some("0".to_string()),
                code_fixture: Some("/tmp/fixture.json".to_string()),
                code_simulate_rtt_ms: Some("25".to_string()),
            },
        );

        let restored = SessionContext::from_handshake(SessionRequest::from_context(&context))
            .expect("the body of a valid context is valid");

        assert_eq!(restored.cwd, context.cwd);
        assert_eq!(restored.server, context.server);
        assert_eq!(restored.tenant, context.tenant);
        assert_eq!(restored.codebase, context.codebase);
        assert_eq!(restored.resync_secs, Some(45));
        assert_eq!(restored.tool_deadline, Duration::from_secs(75));
        assert!(!restored.update_check);
        assert_eq!(
            restored.code_fixture,
            Some(PathBuf::from("/tmp/fixture.json"))
        );
        assert_eq!(restored.code_simulate_rtt, Duration::from_millis(25));
        assert_eq!(restored.credentials.scope(), context.credentials.scope());
    }

    #[test]
    fn the_per_session_variables_are_the_documented_nine() {
        assert_eq!(
            PER_SESSION_VARS,
            [
                "SEMCTX_TOKEN",
                "SEMCTX_SERVER",
                "SEMCTX_TENANT",
                "SEMCTX_CODEBASE",
                "SEMCTX_MCP_RESYNC_SECS",
                "SEMCTX_TOOL_DEADLINE_SECS",
                "SEMCTX_MCP_UPDATE_CHECK",
                "SEMCTX_CODE_FIXTURE",
                "SEMCTX_CODE_SIMULATE_RTT_MS",
            ]
        );
    }

    #[test]
    fn only_zero_disables_the_update_check() {
        assert!(!update_check_enabled(Some("0")));
        assert!(update_check_enabled(None));
        assert!(update_check_enabled(Some("1")));
        assert!(update_check_enabled(Some("")));
        assert!(update_check_enabled(Some(" 0 ")));
    }

    #[test]
    fn relative_code_fixture_resolves_against_session_cwd() {
        let context = SessionContext::build(
            abs("/work/repo"),
            &cli(None, None, None),
            Environment {
                code_fixture: Some("fixtures/snap.json".to_string()),
                ..environment(None, None)
            },
        );
        assert_eq!(
            context.code_fixture,
            Some(abs("/work/repo").join("fixtures/snap.json"))
        );

        let overridden = context.with_code_args(Some(std::path::Path::new("other/snap.json")), 15);
        assert_eq!(
            overridden.code_fixture,
            Some(abs("/work/repo").join("other/snap.json"))
        );
        assert_eq!(overridden.code_simulate_rtt, Duration::from_millis(15));

        let from_wire = SessionContext::from_handshake(SessionRequest {
            code_fixture: Some(PathBuf::from("wire/snap.json")),
            ..request("/work/repo", None)
        })
        .expect("handshake decodes");
        assert_eq!(
            from_wire.code_fixture,
            Some(abs("/work/repo").join("wire/snap.json"))
        );
    }
}
