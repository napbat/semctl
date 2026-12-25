//! `semctl code` — run a short JavaScript program over the local working tree
//! and the code graph.

use std::io::Read;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Args;

use crate::cli::Cli;
use crate::code::service::{self, CodeExecution, CodeInput, ExecutionMode};
use crate::engine::{Engine, EngineSettings};
use crate::query::ToolError;
use crate::session::SessionContext;

/// Environment variable that points `code` at an exported JSON graph fixture
/// instead of the live server, for offline proof-of-concept evaluation.
pub(crate) const FIXTURE_ENV: &str = "SEMCTX_CODE_FIXTURE";

/// Environment variable adding simulated per-batch network latency (ms) to a
/// fixture backend, for testing replay-and-batch UX.
pub(crate) const SIMULATE_RTT_ENV: &str = "SEMCTX_CODE_SIMULATE_RTT_MS";

/// Arguments for `semctl code`.
#[derive(Debug, Args)]
pub struct CodeArgs {
    /// TypeScript or JavaScript program to evaluate, or `-` to read the program from stdin.
    #[arg(value_name = "JS")]
    pub js: String,

    /// Maximum approximate tokens to return (clamped to 400..=32000; default 3000).
    #[arg(long, value_name = "TOKENS")]
    pub budget: Option<u32>,

    /// Path to an exported JSON graph fixture for offline proof-of-concept runs.
    #[arg(long, env = FIXTURE_ENV, value_name = "PATH")]
    pub fixture: Option<PathBuf>,

    /// Optional simulated round-trip delay in milliseconds when using `--fixture`.
    #[arg(long, env = SIMULATE_RTT_ENV, value_name = "MS", default_value_t = 0)]
    pub simulate_rtt_ms: u64,

    /// Emit JSON containing the rendered output, freshness, warnings, and execution metrics.
    #[arg(long)]
    pub json: bool,
}

/// Resolve the program source, reading standard input when `raw` is `"-"`.
pub(crate) fn read_program_source(raw: &str) -> Result<String> {
    if raw == "-" {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .context("read program from stdin")?;
        Ok(buf)
    } else {
        Ok(raw.to_owned())
    }
}

/// Render a completed [`CodeExecution`] to standard output as plain text or JSON.
pub(crate) fn print_execution(execution: &CodeExecution, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(execution)?);
    } else {
        let rendered = execution.render_plain_text();
        print!("{rendered}");
        if !rendered.is_empty() && !rendered.ends_with('\n') {
            println!();
        }
    }
    Ok(())
}

/// Format a [`ToolError`] for CLI output. `--json` callers (such as host
/// adapters) receive the full MCP-style error and `next:` guidance; plain CLI
/// callers receive the CLI-tailored error.
pub(crate) fn format_tool_error(error: ToolError, json: bool) -> anyhow::Error {
    if json {
        anyhow::Error::msg(error.to_string())
    } else {
        error.into_cli_error()
    }
}

/// Run `semctl code` standalone (when `SEMCTX_MCP_DAEMON=off`).
pub async fn run(args: CodeArgs, cli: &Cli) -> Result<()> {
    let js = read_program_source(&args.js)?;
    run_with_source(
        js,
        args.budget,
        args.json,
        args.fixture.as_deref(),
        args.simulate_rtt_ms,
        cli,
    )
    .await
}

/// Run `semctl code` in this process with an already-read program source.
pub(crate) async fn run_with_source(
    js: String,
    budget: Option<u32>,
    json: bool,
    fixture: Option<&std::path::Path>,
    simulate_rtt_ms: u64,
    cli: &Cli,
) -> Result<()> {
    let context = SessionContext::from_process(cli)?.with_code_args(fixture, simulate_rtt_ms);
    let engine = Engine::new(EngineSettings::from_environment())?;
    let execution = service::execute(
        &context,
        &engine,
        CodeInput {
            js,
            budget,
            codebase: None,
        },
        ExecutionMode::Standalone,
    )
    .await
    .map_err(|error| format_tool_error(error, json))?;
    print_execution(&execution, json)
}
