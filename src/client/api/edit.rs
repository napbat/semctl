//! What a client reads from an edit plan, and the text form of its target.

use std::fmt;

use super::position::Anchor;
use super::{EditSite, SymbolTargetRequest, WorkspaceEditPlan, located};

impl SymbolTargetRequest {
    /// The target that `text` names: `path:line:column`, as [`located`] prints
    /// a symbol, else a qualified name.
    pub(crate) fn from_text(text: &str) -> Self {
        let text = text.trim();
        let mut parts = text.rsplitn(3, ':');
        let mut number = || parts.next().and_then(|part| part.parse::<u32>().ok());
        if let (Some(column), Some(line)) = (number(), number())
            && let Some(path) = parts.next().filter(|path| !path.is_empty())
        {
            return Self {
                qualified_name: None,
                path: Some(path.to_owned()),
                line: Some(line),
                column: Some(column),
            };
        }
        Self {
            qualified_name: Some(text.to_owned()),
            path: None,
            line: None,
            column: None,
        }
    }
}

impl WorkspaceEditPlan {
    /// The sites that the server did not bind, or bound with a doubt.
    pub(crate) fn open_sites(&self) -> impl Iterator<Item = &EditSite> {
        self.unresolved_sites.iter().chain(&self.uncertain_sites)
    }
}

impl fmt::Display for EditSite {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let place = located(&self.path, Anchor::symbol(None, self.range.as_ref()));
        write!(formatter, "{place}  {}: {}", self.category, self.reason)
    }
}

#[cfg(test)]
mod tests {
    use super::SymbolTargetRequest;

    #[test]
    fn a_target_text_is_a_position_only_with_a_path_a_line_and_a_column() {
        for (text, position) in [
            ("src/a.rs:3:9", Some(("src/a.rs", 3, 9))),
            ("crate::net::Client::send", None),
            ("src/a.rs:3", None),
            ("Client", None),
        ] {
            let target = SymbolTargetRequest::from_text(text);
            let found = target
                .path
                .as_deref()
                .map(|path| (path, target.line.unwrap(), target.column.unwrap()));
            assert_eq!(found, position, "{text}");
            assert_eq!(
                target.qualified_name.as_deref(),
                position.is_none().then_some(text),
                "{text}"
            );
        }
    }
}
