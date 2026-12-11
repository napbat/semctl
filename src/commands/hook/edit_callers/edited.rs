//! What one edit tool call changed: the files, and where in each file.
//!
//! Claude Code reports `Edit`, `MultiEdit`, and `Write` with structured
//! input. Codex reports every file edit as `apply_patch`, with the patch text
//! in `tool_input.command`. Both reduce to the same shape: a file, and either
//! the new text of each change or the whole file.

use serde_json::Value;

use crate::client::api::FileOutlineEntry;

/// The most declarations whose callers one event looks up.
pub(super) const MAX_EDITED_SYMBOLS: usize = 4;

/// One edited file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EditedFile {
    /// The path as the tool call names it.
    pub(super) path: String,
    pub(super) change: Change,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Change {
    /// The call wrote the whole file.
    Whole,
    /// The new text of each change, as it now stands in the file.
    Snippets(Vec<String>),
}

/// The files that one tool call edited. Empty for a call that is not an edit.
pub(super) fn edited_files(tool_name: &str, input: &Value) -> Vec<EditedFile> {
    let path = || {
        input
            .get("file_path")
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let text = |value: &Value| {
        value
            .get("new_string")
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    match tool_name {
        "Write" => path()
            .map(|path| EditedFile {
                path,
                change: Change::Whole,
            })
            .into_iter()
            .collect(),
        "Edit" => path()
            .map(|path| EditedFile {
                path,
                change: Change::Snippets(text(input).into_iter().collect()),
            })
            .into_iter()
            .collect(),
        "MultiEdit" => path()
            .map(|path| {
                let snippets = input
                    .get("edits")
                    .and_then(Value::as_array)
                    .map_or_else(Vec::new, |edits| edits.iter().filter_map(text).collect());
                EditedFile {
                    path,
                    change: Change::Snippets(snippets),
                }
            })
            .into_iter()
            .collect(),
        "apply_patch" => input
            .get("command")
            .and_then(Value::as_str)
            .map_or_else(Vec::new, patch_files),
        _ => Vec::new(),
    }
}

/// The files of an `apply_patch` patch. An added file is a whole write. An
/// updated file contributes each run of added lines as one snippet. A deleted
/// file has no declarations left to call.
fn patch_files(patch: &str) -> Vec<EditedFile> {
    let mut files: Vec<EditedFile> = Vec::new();
    let mut run: Vec<&str> = Vec::new();
    let flush = |files: &mut Vec<EditedFile>, run: &mut Vec<&str>| {
        if let Some(EditedFile {
            change: Change::Snippets(snippets),
            ..
        }) = files.last_mut()
            && !run.is_empty()
        {
            snippets.push(run.join("\n"));
        }
        run.clear();
    };
    for line in patch.lines() {
        if let Some(path) = line.strip_prefix("*** Add File: ") {
            flush(&mut files, &mut run);
            files.push(EditedFile {
                path: path.trim().to_string(),
                change: Change::Whole,
            });
        } else if let Some(path) = line.strip_prefix("*** Update File: ") {
            flush(&mut files, &mut run);
            files.push(EditedFile {
                path: path.trim().to_string(),
                change: Change::Snippets(Vec::new()),
            });
        } else if let Some(path) = line.strip_prefix("*** Move to: ") {
            if let Some(file) = files.last_mut() {
                file.path = path.trim().to_string();
            }
        } else if line.starts_with("*** ") {
            flush(&mut files, &mut run);
        } else if let Some(added) = line.strip_prefix('+') {
            if matches!(files.last(), Some(file) if file.change != Change::Whole) {
                run.push(added);
            }
        } else {
            flush(&mut files, &mut run);
        }
    }
    flush(&mut files, &mut run);
    files
}

/// The 1-based line ranges that the snippets now occupy in `content`. A
/// snippet that is blank or no longer in the file has no range.
pub(super) fn snippet_ranges(content: &str, snippets: &[String]) -> Vec<(u32, u32)> {
    snippets
        .iter()
        .filter(|snippet| !snippet.trim().is_empty())
        .filter_map(|snippet| {
            let offset = content.find(snippet.as_str())?;
            let start = content[..offset].matches('\n').count() + 1;
            let end = start + snippet.trim_end_matches('\n').matches('\n').count();
            Some((u32::try_from(start).ok()?, u32::try_from(end).ok()?))
        })
        .collect()
}

/// The declarations that an edit touched. For a whole write, the top-level
/// declarations. For line ranges, the innermost declarations that overlap
/// each range: a method, not the type that holds it.
pub(super) fn edited_symbols<'a>(
    entries: &'a [FileOutlineEntry],
    ranges: Option<&[(u32, u32)]>,
) -> Vec<&'a FileOutlineEntry> {
    let named = entries.iter().filter(|entry| entry.symbol.is_some());
    let mut chosen: Vec<&FileOutlineEntry> = Vec::new();
    match ranges {
        None => {
            let top = named.clone().map(|entry| entry.depth).min();
            chosen.extend(named.filter(|entry| Some(entry.depth) == top));
        }
        Some(ranges) => {
            for &(start, end) in ranges {
                let overlapping: Vec<&FileOutlineEntry> = named
                    .clone()
                    .filter(|entry| {
                        entry.range.start.line <= end && entry.range.last_line() >= start
                    })
                    .collect();
                let deepest = overlapping.iter().map(|entry| entry.depth).max();
                for entry in overlapping {
                    if Some(entry.depth) == deepest
                        && !chosen.iter().any(|seen| seen.chunk_id == entry.chunk_id)
                    {
                        chosen.push(entry);
                    }
                }
            }
        }
    }
    chosen.truncate(MAX_EDITED_SYMBOLS);
    chosen
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A declaration of lines `start..=end`. Its range ends with a newline, so
    /// its exclusive end is column 1 of the next line.
    fn entry(symbol: &str, start: u32, end: u32, depth: u32) -> FileOutlineEntry {
        let at = |line: u32, column: u32| json!({"line": line, "column": column, "columnUtf16": column, "byte": 0});
        serde_json::from_value(json!({
            "chunkId": symbol,
            "nameRange": {"start": at(start, 4), "end": at(start, 4)},
            "range": {"start": at(start, 1), "end": at(end + 1, 1)},
            "kind": "function", "symbol": symbol, "depth": depth,
        }))
        .expect("an outline entry")
    }

    fn snippets(lines: &[&str]) -> Change {
        Change::Snippets(lines.iter().map(ToString::to_string).collect())
    }

    #[test]
    fn claude_edit_tools_name_their_file_and_new_text() {
        assert_eq!(
            edited_files(
                "Edit",
                &json!({"file_path": "a.rs", "old_string": "x", "new_string": "y"})
            ),
            [EditedFile {
                path: "a.rs".into(),
                change: snippets(&["y"])
            }]
        );
        assert_eq!(
            edited_files(
                "MultiEdit",
                &json!({"file_path": "a.rs", "edits": [{"new_string": "p"}, {"new_string": "q"}]})
            ),
            [EditedFile {
                path: "a.rs".into(),
                change: snippets(&["p", "q"])
            }]
        );
        assert_eq!(
            edited_files("Write", &json!({"file_path": "a.rs", "content": "all"})),
            [EditedFile {
                path: "a.rs".into(),
                change: Change::Whole
            }]
        );
        assert_eq!(edited_files("Read", &json!({"file_path": "a.rs"})), []);
    }

    #[test]
    fn a_codex_patch_names_each_file_and_each_run_of_added_lines() {
        let patch = "*** Begin Patch\n\
                     *** Update File: src/lib.rs\n\
                     @@ fn run\n\
                     -    old();\n\
                     +    new_one();\n\
                     +    new_two();\n\
                     \x20   keep();\n\
                     +    tail();\n\
                     *** Add File: src/new.rs\n\
                     +fn added() {}\n\
                     *** Update File: src/old.rs\n\
                     *** Move to: src/moved.rs\n\
                     +moved();\n\
                     *** Delete File: src/gone.rs\n\
                     *** End Patch";

        let files = edited_files("apply_patch", &json!({"command": patch}));

        assert_eq!(
            files,
            [
                EditedFile {
                    path: "src/lib.rs".into(),
                    change: snippets(&["    new_one();\n    new_two();", "    tail();"]),
                },
                EditedFile {
                    path: "src/new.rs".into(),
                    change: Change::Whole
                },
                EditedFile {
                    path: "src/moved.rs".into(),
                    change: snippets(&["moved();"])
                },
            ]
        );
    }

    #[test]
    fn snippets_map_to_the_lines_they_now_occupy() {
        let content = "fn a() {}\nfn b() {\n    one();\n    two();\n}\n";

        let ranges = snippet_ranges(
            content,
            &[
                "    one();\n    two();\n".into(),
                "missing".into(),
                "  ".into(),
            ],
        );

        assert_eq!(ranges, [(3, 4)]);
    }

    #[test]
    fn a_range_selects_the_innermost_declaration_and_a_write_the_top_level() {
        let entries = [
            entry("Server", 1, 20, 0),
            entry("start", 2, 8, 1),
            entry("stop", 10, 18, 1),
            entry("helper", 22, 30, 0),
        ];

        let names = |chosen: Vec<&FileOutlineEntry>| -> Vec<String> {
            chosen
                .iter()
                .filter_map(|entry| entry.symbol.clone())
                .collect()
        };
        assert_eq!(names(edited_symbols(&entries, Some(&[(4, 5)]))), ["start"]);
        assert_eq!(
            names(edited_symbols(&entries, Some(&[(25, 26), (4, 4)]))),
            ["helper", "start"]
        );
        assert_eq!(names(edited_symbols(&entries, None)), ["Server", "helper"]);
        assert_eq!(
            names(edited_symbols(&entries, Some(&[(40, 41)]))),
            Vec::<String>::new()
        );
    }
}
