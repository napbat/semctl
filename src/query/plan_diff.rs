//! The readable form of the diff of an edit plan.
//!
//! The server renders each changed file as one hunk that removes and adds the
//! whole file. This module makes the usual hunks with context from it.

use std::iter::Peekable;
use std::str::SplitInclusive;

use similar::TextDiff;

type Lines<'a> = Peekable<SplitInclusive<'a, char>>;

/// `diff` with the changed lines and their context alone. A diff in another
/// form stays as it is.
pub(super) fn compact(diff: String) -> String {
    hunks(&diff).unwrap_or(diff)
}

fn hunks(diff: &str) -> Option<String> {
    let mut out = String::with_capacity(diff.len().min(4096));
    let mut lines = diff.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        let before_name = line.strip_prefix("--- ")?.trim_end();
        let after_name = lines.next()?.strip_prefix("+++ ")?.trim_end();
        let (removed, added) = line_counts(lines.next()?)?;
        let before = side(&mut lines, '-', removed)?;
        let after = side(&mut lines, '+', added)?;
        out.push_str(
            &TextDiff::from_lines(&before, &after)
                .unified_diff()
                .header(before_name, after_name)
                .to_string(),
        );
    }
    Some(out)
}

/// The line counts of `@@ -1,<removed> +1,<added> @@`.
fn line_counts(header: &str) -> Option<(usize, usize)> {
    let (removed, added) = header
        .strip_prefix("@@ -")?
        .split_once(" @@")?
        .0
        .split_once(" +")?;
    let count = |range: &str| range.split_once(',')?.1.parse().ok();
    Some((count(removed)?, count(added)?))
}

/// The text of the `count` lines that start with `mark`. The marker line
/// `\ No newline at end of file` removes the last line break.
fn side(lines: &mut Lines<'_>, mark: char, count: usize) -> Option<String> {
    let mut text = String::new();
    for _ in 0..count {
        text.push_str(lines.next()?.strip_prefix(mark)?);
    }
    if lines.next_if(|line| line.starts_with('\\')).is_some() {
        text.pop();
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::compact;

    #[test]
    fn a_whole_file_hunk_becomes_the_changed_lines_with_context() {
        let numbers: Vec<String> = (1..=20).map(|n| format!("-{n}\n")).collect();
        let numbers = numbers.concat();
        let after = numbers.replace('-', "+").replace("+10\n", "+ten\n");
        let whole = format!(
            "--- a/n.txt\n+++ b/n.txt\n@@ -1,20 +1,20 @@\n{numbers}{after}\
             --- a/m.txt\n+++ b/m.txt\n@@ -1,1 +1,1 @@\n--- a/x\n\
             \\ No newline at end of file\n+y\n\\ No newline at end of file\n"
        );
        let compacted = compact(whole);
        assert!(
            compacted.starts_with(
                "--- a/n.txt\n+++ b/n.txt\n@@ -7,7 +7,7 @@\n 7\n 8\n 9\n-10\n+ten\n 11\n 12\n 13\n\
                 --- a/m.txt\n"
            ),
            "{compacted}"
        );
        assert!(compacted.contains("\n--- a/x\n"), "{compacted}");

        let usual = "--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n same\n-a\n+b\n";
        assert_eq!(compact(usual.to_owned()), usual);
    }
}
