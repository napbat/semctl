//! Decide whether a tool call is a "built-in search" the nudge should react to,
//! and of what kind: a search tool of the host, or a shell command that runs a
//! search binary. A shell command can also run a semctx tool.
//!
//! The **kind** (content vs filename) drives the message: nudging a filename
//! enumeration (`find`, `fd`, `Get-ChildItem -Recurse`) toward a content
//! search tool like `grep` is actively wrong advice, so those route to the
//! file-listing tools instead.
//!
//! Best-effort, v1. The command sniffers peel the common wrappers (env prefixes,
//! `git grep`, `xargs`, `find -exec`, absolute paths, a case-insensitive `.exe`)
//! but do **not** parse the shell — commands hidden in subshells / command
//! substitution, behind aliases/functions, or a search binary named only inside
//! a quoted string are out of scope (and may false-positive on the last). Those
//! misses are asserted in the tests so the boundary is explicit, not silent.

use std::borrow::Cow;

use super::event::{SearchKind, Shell, ToolUse, names_semctx_tool};
use crate::host::mcp_config::SERVER_NAME;

/// An eligible built-in search, with its kind and a best-effort pattern for
/// message tailoring.
pub struct SearchCall<'a> {
    pub kind: SearchKind,
    pub pattern: Option<Cow<'a, str>>,
}

/// `Some` when `tool` is a search we should consider nudging on. Pure and
/// network-free — safe to run on every tool call before any state or
/// availability work.
pub fn eligible_search(tool: &ToolUse) -> Option<SearchCall<'_>> {
    match tool {
        ToolUse::Search(search) => Some(SearchCall {
            kind: search.kind,
            pattern: Some(Cow::Borrowed(&search.pattern)),
        }),
        ToolUse::Shell { command, shell } => {
            // The platform shell is PowerShell on Windows, so a PowerShell-idiom
            // search (`Select-String`, `findstr`, `Get-ChildItem -Recurse`) can
            // arrive as a command of the platform shell. Real Unix searches match
            // first, and `grep` and `rg` match on the first pass on every platform.
            let kind = match shell {
                Shell::Platform => {
                    bash_search_kind(command).or_else(|| powershell_search_kind(command))
                }
                Shell::PowerShell => powershell_search_kind(command),
            };
            kind.map(|kind| SearchCall {
                kind,
                pattern: (kind == SearchKind::Content)
                    .then(|| extract_shell_pattern(command).map(Cow::Owned))
                    .flatten(),
            })
        }
        _ => None,
    }
}

/// The subcommands of `semctl` that answer a question about a codebase.
const QUERY_COMMANDS: &[&str] = &["code", "search", "graph", "files", "inspect", "edit"];

/// Whether a shell command runs a semctx tool. A host can offer the MCP tools as
/// commands: one command for the server with a subcommand for each tool, or one
/// command for each tool. An agent can also run `semctl` itself.
pub(super) fn runs_semctx_tool(command: &str) -> bool {
    split_pipeline(command).into_iter().any(|segment| {
        let mut words = segment
            .split_whitespace()
            .skip_while(|word| is_env_assignment(word));
        let Some(program) = words.next().map(basename) else {
            return false;
        };
        if names_semctx_tool(program) {
            return true;
        }
        words.next().is_some_and(|word| {
            (program.contains(SERVER_NAME) && crate::mcp::registry::spec(word).is_some())
                || (program == "semctl" && QUERY_COMMANDS.contains(&word))
        })
    })
}

/// Content-search binaries an agent shells out to in Bash.
const CONTENT_BINS: &[&str] = &["grep", "egrep", "fgrep", "rg", "ripgrep", "ag", "ack"];
/// Filename-enumeration binaries.
const FILENAME_BINS: &[&str] = &["find", "fd", "fdfind"];

/// The kind of Bash search, if any. Content wins over filename: `find … | grep …`
/// and `find … -exec grep …` are both really content searches.
fn bash_search_kind(command: &str) -> Option<SearchKind> {
    let mut saw_filename = false;
    for seg in split_pipeline(command) {
        if let Some(cmd) = effective_command(seg) {
            if CONTENT_BINS.contains(&cmd) {
                return Some(SearchKind::Content);
            }
            if FILENAME_BINS.contains(&cmd) {
                // `find … -exec grep …` / `-execdir` runs a content search.
                if find_exec_runs_content(seg) {
                    return Some(SearchKind::Content);
                }
                saw_filename = true;
            }
        }
    }
    saw_filename.then_some(SearchKind::Filename)
}

/// Whether a `find`/`fd` segment hands off to a content-search binary via
/// `-exec`/`-execdir` (`find . -name '*.rs' -exec grep foo {} +`).
fn find_exec_runs_content(segment: &str) -> bool {
    let mut tokens = segment.split_whitespace();
    while let Some(tok) = tokens.next() {
        if (tok == "-exec" || tok == "-execdir")
            && tokens
                .next()
                .map(basename)
                .is_some_and(|b| CONTENT_BINS.contains(&b))
        {
            return true;
        }
    }
    false
}

/// The effective command word of one pipeline segment, after peeling leading
/// `VAR=val` / `env`, simple wrappers (`sudo`, `xargs`, …), and `git [opts]`
/// so `git grep` reports `grep`. Borrows from `segment` (no allocation).
fn effective_command(segment: &str) -> Option<&str> {
    let mut tokens = segment.split_whitespace().peekable();

    // Leading environment: `env`, `VAR=value`.
    while let Some(tok) = tokens.peek() {
        if *tok == "env" || is_env_assignment(tok) {
            tokens.next();
        } else {
            break;
        }
    }

    // Simple command wrappers. `xargs` / `time` (and friends) are followed by
    // the real command, possibly after their own flags.
    loop {
        match tokens.peek().copied() {
            Some("sudo" | "command" | "nice" | "nohup" | "time" | "stdbuf" | "setsid") => {
                tokens.next();
            }
            Some("xargs") => {
                tokens.next();
                while tokens.peek().is_some_and(|t| t.starts_with('-')) {
                    // Drop xargs flags; `-I{}` / `-n1` carry their arg inline.
                    tokens.next();
                }
            }
            _ => break,
        }
    }

    // `git [global opts] <subcommand>` — report the subcommand (catches `git grep`).
    if tokens.peek().map(|t| basename(t)) == Some("git") {
        tokens.next();
        while let Some(tok) = tokens.peek().copied() {
            if tok == "-C" || tok == "-c" {
                tokens.next(); // option
                tokens.next(); // its argument
            } else if tok.starts_with('-') {
                tokens.next();
            } else {
                break;
            }
        }
        return tokens.next().map(basename);
    }

    tokens.next().map(basename)
}

fn is_env_assignment(tok: &str) -> bool {
    match tok.split_once('=') {
        Some((name, _)) => {
            !name.is_empty()
                && name
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        None => false,
    }
}

/// Last path component, cross-platform (`/usr/bin/grep` / `C:\tools\rg.exe`),
/// with a trailing `.exe` stripped case-insensitively (`rg.exe`→`rg`). Casing of
/// the *name* is preserved: the Bash sniffer compares case-sensitively (Unix),
/// while the PowerShell sniffer lowercases the result, so an all-caps `RG.EXE`
/// resolves only on the PowerShell path.
fn basename(tok: &str) -> &str {
    let base = tok.rsplit(['/', '\\']).next().unwrap_or(tok);
    match base.rfind('.') {
        Some(dot) if base[dot..].eq_ignore_ascii_case(".exe") => &base[..dot],
        _ => base,
    }
}

/// Best-effort extraction of the searched pattern from a shell `rg`/`grep`/
/// `git grep`/`ag`/`ack` command, preserving quoted alternations such as
/// `rg -n "Foo|Bar" src`.
fn extract_shell_pattern(command: &str) -> Option<String> {
    for words in split_shell_segments(command) {
        let Some(args) = content_search_args(&words) else {
            continue;
        };
        if let Some(pattern) = first_search_pattern(args) {
            return Some(pattern);
        }
    }
    None
}

/// Split `command` on unquoted pipeline/sequence separators (`|`, `&`, `;`) into
/// per-segment word vectors, stripping outer quotes while keeping quoted `|`.
fn split_shell_segments(command: &str) -> Vec<Vec<String>> {
    let mut segments = Vec::new();
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for ch in command.chars() {
        match (quote, ch) {
            (Some(open), _) if ch == open => quote = None,
            (None, '\'' | '"') => {
                quote = Some(ch);
                word.get_or_insert_default();
            }
            (None, '|' | '&' | ';') => {
                words.extend(word.take());
                if !words.is_empty() {
                    segments.push(std::mem::take(&mut words));
                }
            }
            (None, _) if ch.is_whitespace() => words.extend(word.take()),
            _ => word.get_or_insert_default().push(ch),
        }
    }
    words.extend(word);
    if !words.is_empty() {
        segments.push(words);
    }
    segments
}

/// Return the argument slice after a content-search binary (`rg`, `grep`,
/// `git grep`, `ag`, `ack`) in one shell segment.
fn content_search_args(words: &[String]) -> Option<&[String]> {
    let mut index = 0;
    while let Some(tok) = words.get(index) {
        if tok == "env" || is_env_assignment(tok) {
            index += 1;
        } else {
            break;
        }
    }
    while let Some(tok) = words.get(index).map(String::as_str) {
        if matches!(
            tok,
            "sudo" | "command" | "nice" | "nohup" | "time" | "stdbuf" | "setsid"
        ) {
            index += 1;
        } else {
            break;
        }
    }
    let head = words.get(index).map(|tok| basename(tok))?;
    if head == "git" {
        index += 1;
        while let Some(tok) = words.get(index).map(String::as_str) {
            if tok == "-C" || tok == "-c" {
                index += 2;
            } else if tok.starts_with('-') {
                index += 1;
            } else {
                break;
            }
        }
        let sub = words.get(index).map(|tok| basename(tok))?;
        return CONTENT_BINS.contains(&sub).then(|| &words[index + 1..]);
    }
    let lowered = head.to_ascii_lowercase();
    CONTENT_BINS
        .contains(&lowered.as_str())
        .then(|| &words[index + 1..])
}

/// Extract `-e PATTERN` or the first positional pattern token from `args`.
fn first_search_pattern(args: &[String]) -> Option<String> {
    let mut index = 0;
    let mut after_double_dash = false;
    while let Some(arg) = args.get(index).map(String::as_str) {
        if after_double_dash {
            return (!arg.trim().is_empty()).then(|| arg.to_owned());
        }
        if arg == "--" {
            after_double_dash = true;
            index += 1;
            continue;
        }
        if matches!(arg, "-e" | "--regexp") {
            return args
                .get(index + 1)
                .filter(|pat| !pat.trim().is_empty())
                .cloned();
        }
        if let Some(pat) = arg.strip_prefix("--regexp=") {
            return (!pat.trim().is_empty()).then(|| pat.to_owned());
        }
        if matches!(
            arg,
            "-A" | "--after-context"
                | "-B"
                | "--before-context"
                | "-C"
                | "--context"
                | "-m"
                | "--max-count"
                | "-g"
                | "--glob"
                | "--iglob"
                | "-t"
                | "--type"
                | "-T"
                | "--type-not"
                | "-f"
                | "--file"
                | "--include"
                | "--exclude"
                | "--exclude-dir"
                | "--color"
        ) {
            index += 2;
            continue;
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        return (!arg.trim().is_empty()).then(|| arg.to_owned());
    }
    None
}

/// Split on the pipeline / sequence operators `| || && ;`. Naive char split —
/// quoting is not honored (an accepted v1 limitation).
fn split_pipeline(command: &str) -> Vec<&str> {
    command
        .split(['|', '&', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// The kind of PowerShell search, if any. `Get-ChildItem` (and its aliases)
/// only count when recursing — a plain listing is not drift. Content wins over
/// filename when both appear.
fn powershell_search_kind(command: &str) -> Option<SearchKind> {
    let mut saw_filename = false;
    for seg in split_pipeline(command) {
        let Some(first) = seg.split_whitespace().next() else {
            continue;
        };
        match basename(first).to_ascii_lowercase().as_str() {
            "select-string" | "sls" | "findstr" | "rg" | "ripgrep" | "grep" | "egrep" | "fgrep" => {
                return Some(SearchKind::Content);
            }
            "get-childitem" | "gci" | "dir" | "ls" if has_recurse_flag(seg) => {
                saw_filename = true;
            }
            _ => {}
        }
    }
    saw_filename.then_some(SearchKind::Filename)
}

fn has_recurse_flag(segment: &str) -> bool {
    segment.split_whitespace().any(|t| {
        let t = t.to_ascii_lowercase();
        t == "-r" || t.starts_with("-rec") // -r, -Recurse (and unambiguous prefixes)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(command: &str, shell: Shell) -> Option<SearchKind> {
        let tool = ToolUse::Shell {
            command: command.into(),
            shell,
        };
        eligible_search(&tool).map(|call| call.kind)
    }
    fn bash(cmd: &str) -> Option<SearchKind> {
        kind(cmd, Shell::Platform)
    }
    fn pwsh(cmd: &str) -> Option<SearchKind> {
        kind(cmd, Shell::PowerShell)
    }

    #[test]
    fn a_search_tool_gives_its_kind_and_pattern_and_other_tools_are_no_search() {
        let search = ToolUse::Search(crate::commands::hook::event::Search {
            kind: SearchKind::Filename,
            pattern: "*.rs".into(),
            path: None,
        });
        let call = eligible_search(&search).expect("a search");
        assert_eq!(
            (call.kind, call.pattern.as_deref()),
            (SearchKind::Filename, Some("*.rs"))
        );
        for tool in [
            ToolUse::Semctx,
            ToolUse::File("a.rs".into()),
            ToolUse::Edit(Vec::new()),
            ToolUse::Other,
        ] {
            assert!(eligible_search(&tool).is_none(), "{tool:?}");
        }
    }

    #[test]
    fn shell_content_search_extracts_quoted_and_flag_preceded_patterns() {
        let pattern_of = |command: &str| {
            let tool = ToolUse::Shell {
                command: command.into(),
                shell: Shell::Platform,
            };
            eligible_search(&tool).and_then(|call| call.pattern.map(Cow::into_owned))
        };
        assert_eq!(
            pattern_of(r#"rg -n "TransformPass<|ModulePass<" crates/"#).as_deref(),
            Some("TransformPass<|ModulePass<")
        );
        assert_eq!(
            pattern_of("cd crates/reify-transform/src; rg -n -A8 'const PARTS' .").as_deref(),
            Some("const PARTS")
        );
        assert_eq!(
            pattern_of("grep -rn -e parse_config src").as_deref(),
            Some("parse_config")
        );
        assert_eq!(
            pattern_of("git -C repo grep --type rust SimplifyCfg").as_deref(),
            Some("SimplifyCfg")
        );
        assert_eq!(pattern_of("find . -name '*.rs'"), None);
    }

    #[test]
    fn a_shell_command_that_runs_a_semctx_tool_is_recognized() {
        for command in [
            "mcp-semctx_semctx code 'find(\"foo\")'",
            "mcp-semctx code 'find(\"foo\")' | grep bar",
            "cd ../other && mcp__semctx_semctx_code foo",
            "FOO=1 semctl code 'find(\"retry\")'",
            "/home/me/.cargo/bin/semctl graph callers foo",
        ] {
            assert!(runs_semctx_tool(command), "{command}");
        }
        for command in [
            "rg code .",
            "cd semctx && rg code",
            "code src/main.rs",
            "semctl --version",
            "semctl daemon status",
            "mcp-other code foo",
            "echo semctx code",
        ] {
            assert!(!runs_semctx_tool(command), "{command}");
        }
    }

    #[test]
    fn bash_search_commands_and_kinds() {
        assert_eq!(bash("grep -r foo ."), Some(SearchKind::Content));
        assert_eq!(bash("rg foo"), Some(SearchKind::Content));
        assert_eq!(bash("cat a.txt | grep b"), Some(SearchKind::Content)); // mid-pipeline
        assert_eq!(bash("git grep foo"), Some(SearchKind::Content));
        assert_eq!(bash("git -C some/repo grep foo"), Some(SearchKind::Content));
        assert_eq!(bash("FOO=1 BAR=2 rg needle"), Some(SearchKind::Content)); // env prefix
        assert_eq!(bash("env rg needle"), Some(SearchKind::Content));
        assert_eq!(bash("xargs grep foo"), Some(SearchKind::Content)); // xargs wrapper
        assert_eq!(bash("/usr/bin/grep foo"), Some(SearchKind::Content)); // absolute path
        assert_eq!(bash("rg.exe foo"), Some(SearchKind::Content)); // .exe stripped
        // The bash heuristic is case-sensitive (Unix): `RG.EXE`→`RG` ≠ `rg`. But
        // the PowerShell fallback lowercases, so an all-caps `RG.EXE` is still
        // caught as a search.
        assert_eq!(bash("RG.EXE foo"), Some(SearchKind::Content));
        // filename enumeration
        assert_eq!(bash("find . -name '*.rs'"), Some(SearchKind::Filename));
        assert_eq!(bash("fd -e rs"), Some(SearchKind::Filename));
        // both present → content wins
        assert_eq!(
            bash("find . -name '*.rs' | grep foo"),
            Some(SearchKind::Content)
        );
        // find -exec/-execdir handing off to a content bin → content
        assert_eq!(
            bash("find . -name '*.rs' -exec grep -n foo {} +"),
            Some(SearchKind::Content)
        );
        assert_eq!(
            bash("find . -execdir rg foo {} ;"),
            Some(SearchKind::Content)
        );
        // find -exec running a non-search stays filename enumeration
        assert_eq!(
            bash("find . -name '*.tmp' -exec rm {} +"),
            Some(SearchKind::Filename)
        );
    }

    #[test]
    fn bash_non_search_commands_are_not_eligible() {
        for cmd in [
            "ls -la",
            "cargo build",
            "git status",
            "git commit -m x",
            "npm test",
            "cat file.txt",
            "echo grepping is fun",
        ] {
            assert_eq!(bash(cmd), None, "{cmd}");
        }
    }

    // The platform shell runs PowerShell on Windows, so PowerShell-idiom searches
    // must still nudge there.
    #[test]
    fn powershell_searches_in_the_platform_shell_are_eligible() {
        assert_eq!(bash("Select-String foo *.rs"), Some(SearchKind::Content));
        assert_eq!(bash("findstr foo file.txt"), Some(SearchKind::Content));
        assert_eq!(bash("sls needle"), Some(SearchKind::Content));
        assert_eq!(
            bash("Get-ChildItem -Recurse -Filter *.rs"),
            Some(SearchKind::Filename)
        );
        // A real Unix bash search still matches via the bash heuristic first.
        assert_eq!(bash("rg foo"), Some(SearchKind::Content));
        // The fallback stays conservative: non-search bash commands don't fire,
        // even when a PowerShell tool name appears only inside a string.
        assert_eq!(bash("cargo build"), None);
        assert_eq!(bash("echo select-string is a tool"), None);
    }

    #[test]
    fn powershell_search_commands_and_kinds() {
        assert_eq!(pwsh("Select-String foo *.rs"), Some(SearchKind::Content));
        assert_eq!(pwsh("sls foo"), Some(SearchKind::Content));
        assert_eq!(pwsh("findstr foo file.txt"), Some(SearchKind::Content));
        assert_eq!(pwsh("rg foo"), Some(SearchKind::Content));
        assert_eq!(
            pwsh("Get-Content x | Select-String foo"),
            Some(SearchKind::Content)
        );
        // PowerShell lowercases, so a Windows `RG.EXE` invocation is recognized.
        assert_eq!(pwsh("RG.EXE foo"), Some(SearchKind::Content));
        assert_eq!(
            pwsh("Get-ChildItem -Recurse -Filter *.rs"),
            Some(SearchKind::Filename)
        );
        assert_eq!(pwsh("gci -r"), Some(SearchKind::Filename));
    }

    #[test]
    fn powershell_non_search_commands_are_not_eligible() {
        for cmd in [
            "Get-ChildItem",
            "gci",
            "Get-Content file.txt",
            "Write-Output hi",
        ] {
            assert_eq!(pwsh(cmd), None, "{cmd}");
        }
    }

    #[test]
    fn documented_v1_misses() {
        // We do not parse the shell, so these known cases are missed. Asserted
        // so the boundary stays explicit rather than becoming an accidental
        // regression if the sniffer is later "improved".
        assert_eq!(bash("echo $(grep foo bar)"), None); // command substitution
        assert_eq!(bash("(grep foo bar)"), None); // subshell — leading token is `(grep`
    }
}
