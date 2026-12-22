//! Where in a file an edit changed it, and which declarations it touched.

use crate::client::api::FileOutlineEntry;

/// The most declarations whose callers one event looks up.
pub(super) const MAX_EDITED_SYMBOLS: usize = 4;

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
