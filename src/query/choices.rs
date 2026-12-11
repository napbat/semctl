//! The closed vocabularies of query arguments, and the one rule that applies
//! them.
//!
//! Each [`ChoiceSet`] lists the values that one argument accepts, the aliases
//! of each value, and the spelling that the server expects. The rule is
//! tolerant: a value outside the set is dropped and reported as an
//! [`IgnoredArgument`] that names the valid values, so one bad value never
//! costs a failed call. The MCP tools report it in their result; the command
//! line prints it as a warning. No tool or command parses an enumerated
//! argument by itself.

use std::fmt;

/// One accepted value of an argument.
#[derive(Debug)]
pub(crate) struct Choice {
    /// The documented spelling.
    pub(crate) name: &'static str,
    /// Other spellings that mean the same value.
    aliases: &'static [&'static str],
    /// The spelling that a request to the server carries.
    pub(crate) wire: &'static str,
}

/// The accepted values of one argument.
#[derive(Debug)]
pub(crate) struct ChoiceSet {
    /// The argument name, as tools and commands spell it.
    pub(crate) argument: &'static str,
    choices: &'static [Choice],
}

/// A value that an argument does not accept. The call continued without it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IgnoredArgument {
    pub(crate) argument: &'static str,
    pub(crate) value: String,
    pub(crate) valid: Vec<&'static str>,
}

impl fmt::Display for IgnoredArgument {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}={:?} (valid: {})",
            self.argument,
            self.value,
            self.valid.join(", ")
        )
    }
}

impl ChoiceSet {
    /// The value that `raw` names. Case and surrounding blanks do not matter.
    pub(crate) fn resolve(&self, raw: &str) -> Option<&'static Choice> {
        let raw = raw.trim();
        self.choices.iter().find(|choice| {
            choice.name.eq_ignore_ascii_case(raw)
                || choice
                    .aliases
                    .iter()
                    .any(|alias| alias.eq_ignore_ascii_case(raw))
        })
    }

    /// The documented spellings, in order.
    pub(crate) fn names(&self) -> Vec<&'static str> {
        self.choices.iter().map(|choice| choice.name).collect()
    }

    /// The server spelling of `raw`, or `None` when `raw` is absent, blank, or
    /// outside the set. A value outside the set goes to `ignored`.
    pub(crate) fn tolerant(
        &self,
        raw: Option<&str>,
        ignored: &mut Vec<IgnoredArgument>,
    ) -> Option<&'static str> {
        let raw = raw.map(str::trim).filter(|raw| !raw.is_empty())?;
        let Some(choice) = self.resolve(raw) else {
            ignored.push(IgnoredArgument {
                argument: self.argument,
                value: raw.to_string(),
                valid: self.names(),
            });
            return None;
        };
        Some(choice.wire)
    }

    /// [`Self::tolerant`] for a list argument: the accepted values, in order and
    /// without repeats.
    pub(crate) fn tolerant_list(
        &self,
        raw: &[String],
        ignored: &mut Vec<IgnoredArgument>,
    ) -> Vec<&'static str> {
        let mut accepted = Vec::with_capacity(raw.len());
        for value in raw {
            if let Some(wire) = self.tolerant(Some(value), ignored)
                && !accepted.contains(&wire)
            {
                accepted.push(wire);
            }
        }
        accepted
    }
}

const fn choice(name: &'static str, wire: &'static str) -> Choice {
    Choice {
        name,
        aliases: &[],
        wire,
    }
}

/// Which copy of a checkout answers: the working tree or the published branch.
pub(crate) const COPY: ChoiceSet = ChoiceSet {
    argument: "copy",
    choices: &[
        choice("checkout", "checkout"),
        choice("canonical", "canonical"),
    ],
};

/// The ranking bias of a search.
pub(crate) const PREFER: ChoiceSet = ChoiceSet {
    argument: "prefer",
    choices: &[
        choice("code", "Code"),
        Choice {
            name: "docs",
            aliases: &["doc"],
            wire: "Docs",
        },
    ],
};

/// The server visibility lens of a search.
pub(crate) const SCOPE: ChoiceSet = ChoiceSet {
    argument: "scope",
    choices: &[
        choice("local", "Local"),
        choice("personal", "Personal"),
        Choice {
            name: "organization",
            aliases: &["organisation", "org"],
            wire: "Organization",
        },
        choice("global", "Global"),
    ],
};

/// The chunk kinds that a search can keep.
pub(crate) const CHUNK_KIND: ChoiceSet = ChoiceSet {
    argument: "kinds",
    choices: &[
        choice("function", "function"),
        choice("container", "container"),
        choice("block", "block"),
    ],
};

/// The grammar namespace of a reference.
pub(crate) const REFERENCE_NAMESPACE: ChoiceSet = ChoiceSet {
    argument: "namespace",
    choices: &[
        choice("Type", "Type"),
        choice("Value", "Value"),
        choice("Macro", "Macro"),
        choice("Module", "Module"),
    ],
};

/// How a symbol search matches names.
pub(crate) const SYMBOL_MODE: ChoiceSet = ChoiceSet {
    argument: "mode",
    choices: &[
        choice("Exact", "Exact"),
        choice("Prefix", "Prefix"),
        choice("Substring", "Substring"),
        choice("Glob", "Glob"),
        choice("Fuzzy", "Fuzzy"),
    ],
};

/// The direction of a type-hierarchy walk.
pub(crate) const HIERARCHY_DIRECTION: ChoiceSet = ChoiceSet {
    argument: "direction",
    choices: &[
        choice("Supertypes", "Supertypes"),
        choice("Subtypes", "Subtypes"),
        choice("Both", "Both"),
    ],
};

/// The direction of a call-graph walk.
pub(crate) const CALL_DIRECTION: ChoiceSet = ChoiceSet {
    argument: "direction",
    choices: &[
        choice("Callers", "Callers"),
        choice("Callees", "Callees"),
        choice("Both", "Both"),
    ],
};

/// The parts that `file_context` can add to its cards.
pub(crate) const FILE_CONTEXT_PART: ChoiceSet = ChoiceSet {
    argument: "include",
    choices: &[
        choice("outline", "outline"),
        choice("callers", "callers"),
        choice("imports", "imports"),
        choice("external_links", "external_links"),
    ],
};

#[cfg(test)]
mod tests {
    use super::{CHUNK_KIND, PREFER, SCOPE, SYMBOL_MODE};

    #[test]
    fn a_value_resolves_by_name_or_alias_in_any_case_to_its_server_spelling() {
        assert_eq!(PREFER.resolve("  CODE ").map(|c| c.wire), Some("Code"));
        assert_eq!(PREFER.resolve("doc").map(|c| c.wire), Some("Docs"));
        assert_eq!(
            SCOPE.resolve("Organization").map(|c| c.wire),
            Some("Organization")
        );
        assert_eq!(SYMBOL_MODE.resolve("fuzzy").map(|c| c.wire), Some("Fuzzy"));
        assert!(PREFER.resolve("nonsense").is_none());
        assert!(SCOPE.resolve("src/").is_none());
    }

    #[test]
    fn the_names_list_documented_spellings_without_aliases() {
        assert_eq!(PREFER.names(), ["code", "docs"]);
        assert_eq!(CHUNK_KIND.names(), ["function", "container", "block"]);
    }

    #[test]
    fn an_invalid_value_is_dropped_and_reported_with_the_valid_values() {
        let mut ignored = Vec::new();
        assert_eq!(SCOPE.tolerant(Some("src/"), &mut ignored), None);
        assert_eq!(
            SCOPE.tolerant(Some(" org "), &mut ignored),
            Some("Organization")
        );
        assert_eq!(SCOPE.tolerant(Some("  "), &mut ignored), None);
        assert_eq!(
            CHUNK_KIND.tolerant_list(
                &["function".into(), "method".into(), "FUNCTION".into()],
                &mut ignored
            ),
            ["function"]
        );
        let reported: Vec<String> = ignored.iter().map(ToString::to_string).collect();
        assert_eq!(
            reported,
            [
                r#"scope="src/" (valid: local, personal, organization, global)"#,
                r#"kinds="method" (valid: function, container, block)"#,
            ]
        );
    }
}
