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

/// Maximum explicit file targets in one shell search that still counts as a
/// narrow local file check rather than repository-wide discovery.
const MAX_NARROW_FILES: usize = 3;

/// Recognize simple shell forms whose path operands are unambiguous narrow file
/// checks: `rg [narrow-flags] pattern file1 [file2 file3]`, `grep ...`, `find
/// file`, or `fd pattern file`. Recursive flags (`-r`/`-R`), glob filters
/// (`-g`/`--glob`), unknown options, pipelines, sequences, directories, and
/// missing paths stay broad so real repository sweeps still count.
fn shell_search_scope(command: &str, cwd: &std::path::Path, root: &std::path::Path) -> SearchScope {
    let Some(tokens) = simple_command(command) else {
        return SearchScope::BroadOrUnknown;
    };
    let Some(command_index) = tokens.iter().position(|token| is_shell_search_bin(token)) else {
        return SearchScope::BroadOrUnknown;
    };
    let command_name = shell_basename(&tokens[command_index]).to_ascii_lowercase();
    let args = &tokens[command_index + 1..];
    let Some(targets) = narrow_shell_targets(&command_name, args) else {
        return SearchScope::BroadOrUnknown;
    };
    if targets.is_empty() || targets.len() > MAX_NARROW_FILES {
        return SearchScope::BroadOrUnknown;
    }
    let mut all_inside_files = true;
    let mut all_outside = true;
    for target in targets {
        if target.is_empty() || has_glob_meta(target) {
            return SearchScope::BroadOrUnknown;
        }
        match path_scope(std::path::Path::new(target), cwd, root) {
            SearchScope::SingleFile => all_outside = false,
            SearchScope::OutsideRepo => all_inside_files = false,
            SearchScope::BroadOrUnknown => return SearchScope::BroadOrUnknown,
        }
    }
    if all_inside_files {
        SearchScope::SingleFile
    } else if all_outside {
        SearchScope::OutsideRepo
    } else {
        SearchScope::BroadOrUnknown
    }
}

/// Extract explicit path operands from a narrow shell search, or `None` when
/// any recursive/glob/unknown option is present.
fn narrow_shell_targets<'a>(command_name: &str, args: &'a [String]) -> Option<Vec<&'a str>> {
    if command_name == "find" {
        let mut paths = Vec::new();
        for arg in args {
            if arg.starts_with('-') {
                break;
            }
            paths.push(arg.as_str());
        }
        return Some(paths);
    }

    let mut positionals: Vec<&'a str> = Vec::new();
    let mut saw_explicit_pattern = false;
    let mut after_double_dash = false;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if after_double_dash || !arg.starts_with('-') || arg == "-" {
            positionals.push(arg);
            index += 1;
            continue;
        }
        if arg == "--" {
            after_double_dash = true;
            index += 1;
            continue;
        }
        if matches!(arg, "-e" | "--regexp") {
            saw_explicit_pattern = true;
            index += 2;
            continue;
        }
        if arg.starts_with("--regexp=") || (arg.starts_with("-e") && arg.len() > 2) {
            saw_explicit_pattern = true;
            index += 1;
            continue;
        }
        if is_no_arg_search_flag(arg) || is_inline_value_search_flag(arg) {
            index += 1;
            continue;
        }
        if is_separate_value_search_flag(arg) {
            index += 2;
            continue;
        }
        return None;
    }

    if saw_explicit_pattern {
        Some(positionals)
    } else if positionals.len() >= 2 {
        Some(positionals[1..].to_vec())
    } else {
        None
    }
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
    if matches!(
        arg,
        "--line-number"
            | "--ignore-case"
            | "--fixed-strings"
            | "--word-regexp"
            | "--files-with-matches"
            | "--with-filename"
            | "--no-filename"
            | "--count"
            | "--smart-case"
            | "--case-sensitive"
            | "--invert-match"
            | "--only-matching"
            | "--no-heading"
            | "--heading"
            | "--quiet"
    ) {
        return true;
    }
    // Single or combined short boolean flags (explicitly excluding `-r`/`-R`).
    arg.strip_prefix('-').is_some_and(|short| {
        !short.is_empty()
            && !short.starts_with('-')
            && short.chars().all(|c| {
                matches!(
                    c,
                    'n' | 'i' | 'F' | 'w' | 'l' | 'H' | 'h' | 'c' | 'S' | 's' | 'v' | 'o' | 'q'
                )
            })
    })
}

fn is_separate_value_search_flag(arg: &str) -> bool {
    matches!(
        arg,
        "-A" | "--after-context"
            | "-B"
            | "--before-context"
            | "-C"
            | "--context"
            | "-m"
            | "--max-count"
            | "--color"
    )
}

fn is_inline_value_search_flag(arg: &str) -> bool {
    if [
        "--after-context=",
        "--before-context=",
        "--context=",
        "--max-count=",
        "--color=",
    ]
    .iter()
    .any(|prefix| arg.starts_with(prefix))
    {
        return true;
    }
    let bytes = arg.as_bytes();
    bytes.len() >= 3
        && bytes[0] == b'-'
        && matches!(bytes[1], b'A' | b'B' | b'C' | b'm')
        && bytes[2..].iter().all(u8::is_ascii_digit)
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
