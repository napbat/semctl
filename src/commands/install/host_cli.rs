//! The command line of a host that installs semctl through its own plugin
//! marketplace: `claude`, `codex`, and `omp`.
//!
//! One [`HostCli`] runs every subcommand of one host program, so the PATH
//! lookup, the Windows npm shims, and the terminal handling exist once.

use std::{
    io::Write,
    process::{Command, ExitStatus, Stdio},
};

use anyhow::{Context, Result, bail};

/// How a host program shares the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CliStdio {
    /// The program writes to the terminal of semctl.
    Inherit,
    /// The program runs without a terminal, and semctl replays its output.
    ///
    /// Claude Code probes terminal capabilities when stdout or stderr is a
    /// terminal. Some terminals answer those probes on the shared input queue
    /// after Claude exits, which leaves escape replies for the user's shell to
    /// execute. Capturing both streams suppresses the probes.
    Captured,
}

/// One host program.
#[derive(Debug, Clone, Copy)]
pub(super) struct HostCli {
    pub(super) program: &'static str,
    pub(super) stdio: CliStdio,
}

impl HostCli {
    /// Run one subcommand and return its exit status.
    pub(super) fn run(self, args: &[&str]) -> Result<ExitStatus> {
        let mut command = tool_cmd(self.program);
        command.args(args);
        let status = match self.stdio {
            CliStdio::Inherit => command.status(),
            CliStdio::Captured => run_captured(command),
        };
        status.with_context(|| format!("run `{}` — is the CLI on PATH?", self.program))
    }

    /// Like [`Self::run`], but a non-zero exit is an error.
    pub(super) fn checked(self, args: &[&str]) -> Result<()> {
        let status = self.run(args)?;
        if !status.success() {
            bail!("`{} {}` failed ({status})", self.program, args.join(" "));
        }
        Ok(())
    }

    /// Run a step whose failure the next checked step reports. A marketplace
    /// refresh fails offline, and a removal fails when nothing is installed.
    pub(super) fn tolerate(self, args: &[&str]) {
        let _ = self.run(args);
    }

    /// Register the marketplace, best effort and without output. `add` fails
    /// when the marketplace is already registered, which is the normal case,
    /// so its error text would only alarm the user. A real problem shows in
    /// the next step, which is checked.
    pub(super) fn register_marketplace(self, slug: &str) {
        let _ = tool_cmd(self.program)
            .args(["plugin", "marketplace", "add", slug])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    /// The stdout of `plugin list --json`, or the reason the host is
    /// unavailable. Every failure is a reason, never an error: one host's odd
    /// or old CLI must not abort the whole `semctl install`.
    pub(super) fn plugin_list(self, update_hint: &str) -> std::result::Result<Vec<u8>, String> {
        if !is_on_path(self.program) {
            return Err(format!(
                "`{}` CLI not on PATH — install {update_hint}",
                self.program
            ));
        }
        let Ok(out) = tool_cmd(self.program)
            .args(["plugin", "list", "--json"])
            .stdin(Stdio::null())
            .output()
        else {
            return Err(format!(
                "`{}` CLI could not be run — check the {update_hint} install",
                self.program
            ));
        };
        if !out.status.success() {
            // Also catches a CLI too old to have `plugin` subcommands.
            return Err(format!(
                "`{} plugin list` failed — update {update_hint}",
                self.program
            ));
        }
        Ok(out.stdout)
    }
}

fn run_captured(mut command: Command) -> std::io::Result<ExitStatus> {
    let out = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;
    std::io::stdout().write_all(&out.stdout)?;
    std::io::stderr().write_all(&out.stderr)?;
    Ok(out.status)
}

/// Whether `program` resolves on PATH. On Windows this honors PATHEXT (and the
/// npm `.ps1` shim), so an npm-installed CLI counts — `Command::new(program)`
/// alone only finds a real `program.exe`, so a `.cmd`/`.ps1`-only install would
/// look missing.
pub(super) fn is_on_path(program: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    let names = candidate_names(program);
    std::env::split_paths(&path).any(|dir| names.iter().any(|n| dir.join(n).is_file()))
}

/// The filenames `program` might have on disk. On Windows an npm CLI is a
/// `.cmd`/`.ps1` shim (no `.exe`), so include the PATHEXT extensions and `.ps1`.
#[cfg(windows)]
fn candidate_names(program: &str) -> Vec<String> {
    let mut names = vec![program.to_string()];
    let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    for ext in exts.split(';').filter(|e| !e.is_empty()) {
        names.push(format!("{program}{}", ext.to_ascii_lowercase()));
    }
    names.push(format!("{program}.ps1")); // npm shim; `.ps1` isn't in PATHEXT
    names
}

#[cfg(not(windows))]
fn candidate_names(program: &str) -> Vec<String> {
    vec![program.to_string()]
}

/// A `Command` for a CLI that may be installed as a Windows npm shim. npm ships
/// clis as `foo.cmd`/`foo.ps1` (no `foo.exe`), which `Command::new("foo")` can't
/// spawn — `CreateProcess` only appends `.exe`. On Windows we route through
/// `cmd /C foo …` so the shim resolves via PATHEXT; elsewhere we spawn directly.
/// (Args here are fixed literals with no shell metacharacters, so `cmd /C` is
/// safe.)
#[cfg(windows)]
fn tool_cmd(program: &str) -> Command {
    let mut c = Command::new("cmd");
    c.arg("/C").arg(program);
    c
}

#[cfg(not(windows))]
fn tool_cmd(program: &str) -> Command {
    Command::new(program)
}

#[cfg(test)]
mod tests {
    use std::io::IsTerminal;
    use std::process::Command;

    use super::run_captured;

    #[test]
    fn claude_child_observes_non_terminal_stdio() {
        if std::env::var_os("SEMCTX_TEST_CLAUDE_CHILD").is_none() {
            return;
        }
        assert!(!std::io::stdin().is_terminal());
        assert!(!std::io::stdout().is_terminal());
        assert!(!std::io::stderr().is_terminal());
    }

    #[test]
    fn captured_runner_detaches_child_from_terminal() {
        let mut child = Command::new(std::env::current_exe().expect("current test binary"));
        child.args([
            "--exact",
            "commands::install::host_cli::tests::claude_child_observes_non_terminal_stdio",
            "--nocapture",
        ]);
        child.env("SEMCTX_TEST_CLAUDE_CHILD", "1");

        let status = run_captured(child).expect("run child test");
        assert!(status.success(), "child saw terminal-attached stdio");
    }
}
