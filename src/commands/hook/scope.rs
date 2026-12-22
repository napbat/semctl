//! Scope classification for built-in filesystem and shell searches.

use std::path::PathBuf;

use super::event::{SearchKind, ToolUse};

/// Observable scope of an eligible search. The hook cannot know the provider's
/// active context, but it can distinguish a current single-file operation from
/// broad repository discovery without guessing about model state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SearchScope {
    BroadOrUnknown,
    SingleFile,
    OutsideRepo,
}

/// Resolve tool paths against the repository. Missing/non-existent/ambiguous
/// paths stay broad so a malformed or complex command never gains a false
/// single-file exemption.
pub(super) fn search_scope(tool: &ToolUse, cwd: &str) -> SearchScope {
    let Some(root) = repo_root(cwd) else {
        return SearchScope::BroadOrUnknown;
    };
    let cwd = std::path::Path::new(cwd);
    let search = match tool {
        ToolUse::Search(search) => search,
        ToolUse::Shell { command, .. } => return shell_search_scope(command, cwd, &root),
        _ => return SearchScope::BroadOrUnknown,
    };
    let base = search.path.as_deref().map(std::path::Path::new);
    if let Some(base) = base {
        let scope = path_scope(base, cwd, &root);
        if scope != SearchScope::BroadOrUnknown {
            return scope;
        }
    }
    // The path of a file-name search is normally a directory. An exact pattern
    // can still identify one file beneath it. Wildcards remain repository or
    // directory work.
    if search.kind == SearchKind::Filename && !has_glob_meta(&search.pattern) {
        let base = base.map_or_else(|| cwd.to_path_buf(), |base| cwd.join(base));
        return resolved_path_scope(&base.join(&search.pattern), &root);
    }
    SearchScope::BroadOrUnknown
}

fn has_glob_meta(path: &str) -> bool {
    path.contains(['*', '?', '[', ']', '{', '}'])
}

fn path_scope(
    path: &std::path::Path,
    cwd: &std::path::Path,
    root: &std::path::Path,
) -> SearchScope {
    let candidate = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    resolved_path_scope(&candidate, root)
}

fn resolved_path_scope(path: &std::path::Path, root: &std::path::Path) -> SearchScope {
    let (Ok(path), Ok(root)) = (std::fs::canonicalize(path), std::fs::canonicalize(root)) else {
        return SearchScope::BroadOrUnknown;
    };
    if !path.starts_with(root) {
        SearchScope::OutsideRepo
    } else if path.is_file() {
        SearchScope::SingleFile
    } else {
        SearchScope::BroadOrUnknown
    }
}

/// Recognize simple shell forms whose path operand is unambiguous:
/// `rg pattern file`, `grep pattern file`, `find path`, or `fd pattern path`.
/// A small no-argument flag allowlist is safe; unknown options, pipelines,
/// sequences, multiple positional targets, and missing paths remain broad.
fn shell_search_scope(command: &str, cwd: &std::path::Path, root: &std::path::Path) -> SearchScope {
    let Some(tokens) = simple_command(command) else {
        return SearchScope::BroadOrUnknown;
    };
    let Some(command_index) = tokens.iter().position(|token| is_shell_search_bin(token)) else {
        return SearchScope::BroadOrUnknown;
    };
    let command_name = shell_basename(&tokens[command_index]).to_ascii_lowercase();
    let args = &tokens[command_index + 1..];
    let target = if command_name == "find" {
        args.first().filter(|arg| !arg.starts_with('-'))
    } else {
        if args
            .iter()
            .any(|arg| arg.starts_with('-') && !is_no_arg_search_flag(arg))
        {
            return SearchScope::BroadOrUnknown;
        }
        let mut positional = args.iter().filter(|arg| !arg.starts_with('-'));
        match (positional.next(), positional.next(), positional.next()) {
            (Some(_pattern), Some(target), None) => Some(target),
            _ => None,
        }
    };
    let Some(target) = target else {
        return SearchScope::BroadOrUnknown;
    };
    if target.is_empty() || has_glob_meta(target) {
        return SearchScope::BroadOrUnknown;
    }
    path_scope(std::path::Path::new(target), cwd, root)
}

/// The words of a command, or `None` for a pipeline or a sequence. A quoted part
/// stays in one word, without its quotes.
fn simple_command(command: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for letter in command.chars() {
        match (quote, letter) {
            (Some(open), _) if letter == open => quote = None,
            (None, '\'' | '"') => {
                quote = Some(letter);
                word.get_or_insert_default();
            }
            (None, '|' | '&' | ';') => return None,
            (None, _) if letter.is_whitespace() => words.extend(word.take()),
            _ => word.get_or_insert_default().push(letter),
        }
    }
    words.extend(word);
    Some(words)
}

fn is_no_arg_search_flag(arg: &str) -> bool {
    matches!(
        arg,
        "-n" | "--line-number"
            | "-i"
            | "--ignore-case"
            | "-F"
            | "--fixed-strings"
            | "-w"
            | "--word-regexp"
    )
}

fn is_shell_search_bin(token: &str) -> bool {
    matches!(
        shell_basename(token).to_ascii_lowercase().as_str(),
        "grep"
            | "egrep"
            | "fgrep"
            | "rg"
            | "ripgrep"
            | "ag"
            | "ack"
            | "find"
            | "fd"
            | "fdfind"
            | "select-string"
            | "sls"
            | "findstr"
    )
}

fn shell_basename(token: &str) -> &str {
    let base = token.rsplit(['/', '\\']).next().unwrap_or(token);
    match base.rfind('.') {
        Some(dot) if base[dot..].eq_ignore_ascii_case(".exe") => &base[..dot],
        _ => base,
    }
}

/// The repo root for `cwd`: the nearest ancestor containing a `.git` entry (a
/// dir, or a file for worktrees/submodules), else `cwd` itself. `None` for an
/// empty cwd.
fn repo_root(cwd: &str) -> Option<PathBuf> {
    if cwd.is_empty() {
        return None;
    }
    let start = PathBuf::from(cwd);
    let mut cur: &std::path::Path = &start;
    loop {
        if cur.join(".git").exists() {
            return Some(cur.to_path_buf());
        }
        let Some(p) = cur.parent() else { break };
        cur = p;
    }
    Some(start)
}
