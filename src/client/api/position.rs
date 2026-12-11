//! Source positions of the semctx API, and the one place that turns them into
//! text.

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    FileOutlineEntry, NativeLanding, SearchHit, SymbolEdge, SymbolSearchHit, TypeHierarchyNode,
};

/// One point in a source file. `line`, `column`, and `column_utf16` count
/// from 1. `column` counts Unicode scalar values (characters). `column_utf16`
/// counts UTF-16 code units, so an LSP character is `column_utf16 - 1`. `byte`
/// is the UTF-8 byte offset in the file, from 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SourcePosition {
    pub line: u32,
    pub column: u32,
    pub column_utf16: u32,
    pub byte: u32,
}

/// An exact source extent. `end` is exclusive: a range that ends with a
/// newline ends at column 1 of the next line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourceRange {
    pub start: SourcePosition,
    pub end: SourcePosition,
}

impl SourceRange {
    /// The last line that holds a character of the range.
    pub(crate) fn last_line(&self) -> u32 {
        if self.end.column == 1 && self.end.line > self.start.line {
            self.end.line - 1
        } else {
            self.end.line
        }
    }
}

/// The lines and bytes of an indexed chunk. A chunk is not a symbol, and the
/// server reports no columns for it. Lines are inclusive and count from 1;
/// bytes count from 0 and `byte_end` is exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ChunkSpan {
    pub line_start: u32,
    pub line_end: u32,
    pub byte_start: u32,
    pub byte_end: u32,
}

/// Where a result points in its file: an exact position, or the lines of a
/// chunk that has no columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Anchor<'a> {
    Position(&'a SourcePosition),
    Lines { start: u32, end: u32 },
}

impl<'a> Anchor<'a> {
    /// The anchor of a symbol: the start of its name for a declaration, else
    /// the start of its range (a reference or another occurrence).
    pub(crate) fn symbol(
        name_range: Option<&'a SourceRange>,
        range: Option<&'a SourceRange>,
    ) -> Option<Self> {
        name_range
            .or(range)
            .map(|range| Self::Position(&range.start))
    }

    fn chunk(chunk: &ChunkSpan) -> Self {
        Self::Lines {
            start: chunk.line_start,
            end: chunk.line_end,
        }
    }
}

/// `line:column` (character column) for a position, `start-end` for the
/// lines of a chunk. A chunk of one line keeps `start-start`, so it cannot be
/// read as a position.
impl fmt::Display for Anchor<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Position(position) => write!(f, "{}:{}", position.line, position.column),
            Self::Lines { start, end } => write!(f, "{start}-{end}"),
        }
    }
}

/// `path:line:column`, `path:start-end`, or `path` alone without an anchor.
/// Every text output that names a symbol, an occurrence, or a chunk uses it.
pub(crate) fn located(path: &str, anchor: Option<Anchor<'_>>) -> String {
    match anchor {
        Some(anchor) => format!("{path}:{anchor}"),
        None => path.to_owned(),
    }
}

impl SearchHit {
    /// The symbol anchor of the hit, else the lines of its chunk.
    pub(crate) fn anchor(&self) -> Option<Anchor<'_>> {
        Anchor::symbol(self.name_range.as_ref(), self.range.as_ref())
            .or_else(|| self.chunk.as_ref().map(Anchor::chunk))
    }
}

impl FileOutlineEntry {
    pub(crate) fn anchor(&self) -> Anchor<'_> {
        Anchor::Position(&self.name_range.start)
    }
}

impl SymbolSearchHit {
    pub(crate) fn anchor(&self) -> Anchor<'_> {
        Anchor::Position(&self.name_range.start)
    }
}

impl TypeHierarchyNode {
    pub(crate) fn anchor(&self) -> Option<Anchor<'_>> {
        Anchor::symbol(self.name_range.as_ref(), self.range.as_ref())
    }
}

impl SymbolEdge {
    /// The definition, in `to_file`.
    pub(crate) fn anchor(&self) -> Anchor<'_> {
        Anchor::Position(&self.name_range.start)
    }
}

impl NativeLanding {
    pub(crate) fn anchor(&self) -> Option<Anchor<'_>> {
        Anchor::symbol(self.name_range.as_ref(), self.range.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn position(line: u32, column: u32, column_utf16: u32, byte: u32) -> SourcePosition {
        SourcePosition {
            line,
            column,
            column_utf16,
            byte,
        }
    }

    #[test]
    fn a_symbol_anchor_prefers_the_name_and_prints_the_character_column() {
        // `let 😀 = é_name;`: the emoji is 1 character, 2 UTF-16 units, 4 bytes.
        let name = SourceRange {
            start: position(3, 9, 10, 40),
            end: position(3, 15, 16, 47),
        };
        let declaration = SourceRange {
            start: position(2, 1, 1, 20),
            end: position(4, 1, 1, 60),
        };
        let anchor = Anchor::symbol(Some(&name), Some(&declaration));
        assert_eq!(located("src/é.rs", anchor), "src/é.rs:3:9");
        assert_eq!(
            located("a.rs", Anchor::symbol(None, Some(&declaration))),
            "a.rs:2:1"
        );
        assert_eq!(located("a.rs", Anchor::symbol(None, None)), "a.rs");
    }

    #[test]
    fn a_chunk_anchor_prints_its_line_span() {
        assert_eq!(
            located("a.rs", Some(Anchor::Lines { start: 4, end: 9 })),
            "a.rs:4-9"
        );
        assert_eq!(
            located("a.rs", Some(Anchor::Lines { start: 4, end: 4 })),
            "a.rs:4-4"
        );
    }

    #[test]
    fn a_range_that_ends_with_a_newline_ends_on_the_previous_line() {
        let range = SourceRange {
            start: position(2, 5, 5, 10),
            end: position(5, 1, 1, 80),
        };
        assert_eq!(range.last_line(), 4);
        let inline = SourceRange {
            start: position(2, 5, 5, 10),
            end: position(2, 9, 9, 14),
        };
        assert_eq!(inline.last_line(), 2);
    }
}
