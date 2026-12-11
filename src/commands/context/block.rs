//! The agent-context block: its sections, its size bound, and the splice that
//! puts it between the `SEMCTX:START` and `SEMCTX:END` markers of a file.
//!
//! Everything here is pure. The same facts always render the same bytes, so a
//! regeneration that finds nothing new leaves the file untouched.

use std::fmt::Write;

use anyhow::{Result, bail};

pub(super) const START: &str = "<!-- SEMCTX:START -->";
pub(super) const END: &str = "<!-- SEMCTX:END -->";

/// The size bound of the block, in estimated model tokens.
pub(super) const MAX_TOKENS: usize = 250;
/// The most projects that the block names.
const MAX_PROJECTS: usize = 5;
/// The most entry points that the block names.
const MAX_ENTRY_POINTS: usize = 6;

/// One detected project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ProjectFact {
    pub(super) name: String,
    pub(super) kind: String,
    /// The project root, relative to the checkout. Empty for the root itself.
    pub(super) root: String,
    pub(super) files: u32,
}

/// What the block says. [`super::facts`] fills it from the server.
///
/// Extension point: hotspots, owners, and decisions become sections when the
/// server reports them. Each one adds a field here, filled from its endpoint,
/// a [`Section`] variant in [`SECTIONS`], and the arm that renders it. A
/// section with nothing to say renders nothing, so the block never carries a
/// placeholder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct ContextFacts {
    pub(super) codebase_id: String,
    /// Projects, largest first.
    pub(super) projects: Vec<ProjectFact>,
    /// Entry-point files, relative to the checkout.
    pub(super) entry_points: Vec<String>,
}

/// One part of the block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Overview,
    Projects,
    EntryPoints,
    ToolSteer,
    Freshness,
}

/// The sections, in block order.
const SECTIONS: [Section; 5] = [
    Section::Overview,
    Section::Projects,
    Section::EntryPoints,
    Section::ToolSteer,
    Section::Freshness,
];

/// A conservative estimate of the model tokens of `text`: each run of letters
/// and digits counts one token for every four characters, and each other
/// visible character counts one token. Real tokenizers merge more, so the
/// estimate is an upper bound for the English and code text of the block.
pub(super) fn estimate_tokens(text: &str) -> usize {
    let mut tokens = 0;
    let mut run: usize = 0;
    for c in text.chars() {
        if c.is_alphanumeric() {
            run += 1;
            continue;
        }
        tokens += run.div_ceil(4);
        run = 0;
        if !c.is_whitespace() {
            tokens += 1;
        }
    }
    tokens + run.div_ceil(4)
}

/// The lines of the block between the markers. The block drops entry points,
/// then projects, from the end until it fits [`MAX_TOKENS`].
pub(super) fn render(facts: &ContextFacts) -> Vec<String> {
    let mut projects = facts.projects.len().min(MAX_PROJECTS);
    let mut entry_points = facts.entry_points.len().min(MAX_ENTRY_POINTS);
    loop {
        let lines = render_with(facts, projects, entry_points);
        if estimate_tokens(&lines.join("\n")) <= MAX_TOKENS {
            return lines;
        }
        if entry_points > 0 {
            entry_points -= 1;
        } else if projects > 0 {
            projects -= 1;
        } else {
            return lines;
        }
    }
}

fn render_with(facts: &ContextFacts, projects: usize, entry_points: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for section in SECTIONS {
        match section {
            Section::Overview => {
                lines.push("## Code index (semctx)".into());
                lines.push(String::new());
                lines.push(format!(
                    "semctx indexes this repository as codebase `{}`.",
                    facts.codebase_id
                ));
            }
            Section::Projects if projects > 0 => {
                let mut line = String::from("Projects: ");
                let named: Vec<String> = facts.projects[..projects]
                    .iter()
                    .map(|project| {
                        let root = if project.root.is_empty() {
                            ".".to_string()
                        } else {
                            project.root.clone()
                        };
                        format!(
                            "`{}` ({}, `{root}`, {} files)",
                            project.name, project.kind, project.files
                        )
                    })
                    .collect();
                line.push_str(&named.join("; "));
                let more = facts.projects.len() - projects;
                if more > 0 {
                    write!(line, "; {more} more").expect("writing to a String cannot fail");
                }
                line.push('.');
                lines.push(line);
            }
            Section::EntryPoints if entry_points > 0 => {
                let named: Vec<String> = facts.entry_points[..entry_points]
                    .iter()
                    .map(|path| format!("`{path}`"))
                    .collect();
                lines.push(format!("Entry points: {}.", named.join(", ")));
            }
            Section::ToolSteer => lines.push(
                "Use the semctx MCP tools before broad file reads: `search_codebase` for \
                 concepts, `find_definition`, `find_references`, and `who_calls` for \
                 symbols, `file_context` before you edit a file, and `grep` for exact text."
                    .into(),
            ),
            Section::Freshness => lines.push(
                "semctl syncs the index while an agent session runs, and each tool result \
                 reports its index freshness. Call `sync_status` when a result looks stale."
                    .into(),
            ),
            Section::Projects | Section::EntryPoints => {}
        }
    }
    lines
}

/// The line ending of `text`: CRLF when the text uses it, else LF.
fn line_ending(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// `existing` with the block set to `lines`. A file without the markers gets
/// the block at its end, after one blank line. The block uses the line ending
/// of the file, and nothing outside the markers changes.
pub(super) fn splice(existing: &str, lines: &[String]) -> Result<String> {
    let eol = line_ending(existing);
    let mut block = String::from(START);
    for line in lines {
        block.push_str(eol);
        block.push_str(line);
    }
    block.push_str(eol);
    block.push_str(END);

    match (existing.find(START), existing.find(END)) {
        (Some(start), Some(end)) if start < end => {
            let mut out = String::with_capacity(existing.len() + block.len());
            out.push_str(&existing[..start]);
            out.push_str(&block);
            out.push_str(&existing[end + END.len()..]);
            Ok(out)
        }
        (None, None) => {
            let mut out = existing.to_string();
            if !out.is_empty() {
                if !out.ends_with('\n') {
                    out.push_str(eol);
                }
                out.push_str(eol);
            }
            out.push_str(&block);
            out.push_str(eol);
            Ok(out)
        }
        _ => {
            bail!("the {START} and {END} markers are incomplete or out of order; fix them by hand")
        }
    }
}

/// Whether `text` holds a block.
pub(super) fn has_block(text: &str) -> bool {
    text.contains(START)
}

#[cfg(test)]
mod tests {
    use super::{
        ContextFacts, END, MAX_TOKENS, ProjectFact, START, estimate_tokens, render, splice,
    };

    fn facts(projects: usize, entry_points: usize, name_len: usize) -> ContextFacts {
        ContextFacts {
            codebase_id: "0f4c2a9e-1b7d-4c8e-9a3f-5d6e7f8a9b0c".into(),
            projects: (0..projects)
                .map(|n| ProjectFact {
                    name: format!("{}{n}", "p".repeat(name_len)),
                    kind: "Rust".into(),
                    root: format!("crates/{}{n}", "r".repeat(name_len)),
                    files: 100 - u32::try_from(n).unwrap(),
                })
                .collect(),
            entry_points: (0..entry_points)
                .map(|n| format!("crates/{}{n}/src/main.rs", "e".repeat(name_len)))
                .collect(),
        }
    }

    #[test]
    fn the_block_stays_within_its_token_bound_for_any_input() {
        for (projects, entry_points, name_len) in
            [(0, 0, 1), (2, 2, 8), (5, 6, 12), (40, 40, 60), (3, 0, 400)]
        {
            let lines = render(&facts(projects, entry_points, name_len));
            let tokens = estimate_tokens(&lines.join("\n"));
            assert!(
                tokens <= MAX_TOKENS,
                "{projects} projects, {entry_points} entry points, names of {name_len}: \
                 {tokens} tokens\n{}",
                lines.join("\n")
            );
        }
    }

    #[test]
    fn the_block_names_projects_entry_points_steer_and_freshness_without_placeholders() {
        let text = render(&facts(2, 1, 4)).join("\n");
        assert!(
            text.contains("`pppp0` (Rust, `crates/rrrr0`, 100 files)"),
            "{text}"
        );
        assert!(
            text.contains("Entry points: `crates/eeee0/src/main.rs`."),
            "{text}"
        );
        assert!(text.contains("`file_context`"), "{text}");
        assert!(text.contains("`sync_status`"), "{text}");
        let empty = render(&facts(0, 0, 1)).join("\n");
        assert!(
            !empty.contains("Projects:") && !empty.contains("Entry points:"),
            "{empty}"
        );
    }

    #[test]
    fn a_new_block_is_appended_once_and_a_second_splice_changes_nothing() {
        let lines = render(&facts(1, 1, 4));
        let original = "# Rules\n\nKeep it short.\n";
        let first = splice(original, &lines).unwrap();
        assert!(first.starts_with(original), "{first}");
        assert_eq!(first.matches(START).count(), 1);
        assert!(first.ends_with(&format!("{END}\n")));
        assert_eq!(splice(&first, &lines).unwrap(), first);
    }

    #[test]
    fn a_refresh_replaces_only_the_block_and_keeps_crlf_line_endings() {
        let old = vec!["old fact".to_string()];
        let original = format!("# Rules\r\n\r\n{START}\r\nold fact\r\n{END}\r\n\r\nTail.\r\n");
        assert_eq!(splice(&original, &old).unwrap(), original);

        let lines = render(&facts(1, 1, 4));
        let refreshed = splice(&original, &lines).unwrap();
        assert!(refreshed.starts_with("# Rules\r\n\r\n"));
        assert!(refreshed.ends_with(&format!("{END}\r\n\r\nTail.\r\n")));
        assert!(!refreshed.contains("old fact"));
        assert_eq!(
            refreshed.matches('\n').count(),
            refreshed.matches("\r\n").count(),
            "every line ending stays CRLF"
        );
    }

    #[test]
    fn a_file_without_content_gets_only_the_block() {
        let lines = vec!["fact".to_string()];
        assert_eq!(
            splice("", &lines).unwrap(),
            format!("{START}\nfact\n{END}\n")
        );
    }

    #[test]
    fn broken_markers_are_refused_rather_than_rewritten() {
        let lines = vec!["fact".to_string()];
        assert!(splice(&format!("{START}\nno end\n"), &lines).is_err());
        assert!(splice(&format!("{END}\n{START}\n"), &lines).is_err());
    }

    #[test]
    fn the_estimate_counts_long_words_as_several_tokens() {
        assert_eq!(estimate_tokens("a bc"), 2);
        assert_eq!(estimate_tokens("abcdefgh."), 3);
        assert_eq!(estimate_tokens("`x`"), 3);
    }
}
