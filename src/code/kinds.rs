//! Canonical symbol-kind normalization, query expansion, and small syntax
//! helpers shared across the `code` backends, renderer, and JS bridge.

/// Member symbol kinds requested from `/graph/symbols` when discovering
/// out-of-line members of a type, omitting method-local `param` and `var` noise.
pub(crate) const TYPE_MEMBER_KINDS: &[&str] = &[
    "function",
    "method",
    "constructor",
    "field",
    "property",
    "const",
    "constant",
    "static",
    "type",
    "type_alias",
    "struct",
    "enum",
    "class",
    "record",
    "interface",
];

/// Normalize a backend symbol kind string to the canonical REPL spelling.
pub(crate) fn normalize_kind(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "function" | "method" | "constructor" | "fn" => "fn".to_owned(),
        "struct" => "struct".to_owned(),
        "enum" => "enum".to_owned(),
        "trait" => "trait".to_owned(),
        "interface" => "interface".to_owned(),
        "class" | "record" => "class".to_owned(),
        "union" => "union".to_owned(),
        "constant" | "const" => "const".to_owned(),
        "static" => "static".to_owned(),
        "module" | "namespace" | "mod" => "mod".to_owned(),
        "field" | "property" => "field".to_owned(),
        "typealias" | "type_alias" | "type" => "type".to_owned(),
        "macro" => "macro".to_owned(),
        other => other.to_owned(),
    }
}

/// Whether a canonical kind represents a nominal or alias type declaration.
pub(crate) fn is_type_kind(kind: &str) -> bool {
    matches!(
        kind,
        "struct" | "enum" | "trait" | "class" | "interface" | "union" | "type"
    )
}

/// Whether a canonical kind represents a callable declaration.
pub(crate) fn is_callable_kind(kind: &str) -> bool {
    matches!(kind, "fn" | "method")
}

/// Whether a raw or normalized kind represents a function-local variable or parameter.
pub(crate) fn is_local_var_kind(kind: &str) -> bool {
    matches!(
        kind.trim().to_ascii_lowercase().as_str(),
        "param" | "parameter" | "var" | "variable" | "local"
    )
}

/// Expand a user-supplied kind filter (singular, plural, or alias) into
/// canonical REPL kinds used by `.kind(...)` and offline symbol search.
pub(crate) fn expand_canonical_kinds(raw: &str) -> Vec<String> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return Vec::new();
    }
    let slice: &[&str] = match lower.as_str() {
        "fn" | "fns" | "func" | "funcs" | "function" | "functions" | "method" | "methods"
        | "constructor" | "constructors" => &["fn", "method"],
        "type" | "types" => &[
            "struct",
            "enum",
            "trait",
            "class",
            "interface",
            "union",
            "type",
        ],
        "type_alias" | "type_aliases" | "typealias" | "typealiases" => &["type"],
        "class" | "classes" | "record" | "records" => &["class"],
        "struct" | "structs" => &["struct"],
        "enum" | "enums" => &["enum"],
        "trait" | "traits" => &["trait"],
        "interface" | "interfaces" => &["interface"],
        "union" | "unions" => &["union"],
        "const" | "consts" | "constant" | "constants" => &["const", "static"],
        "static" | "statics" => &["static"],
        "mod" | "mods" | "module" | "modules" | "namespace" | "namespaces" => &["mod"],
        "field" | "fields" | "property" | "properties" => &["field"],
        "macro" | "macros" => &["macro"],
        "file" | "files" => &["file"],
        "line" | "lines" => &["line", "lines"],
        _ => return vec![lower],
    };
    slice.iter().map(|s| (*s).to_owned()).collect()
}

/// Expand a user-supplied kind filter into `/graph/symbols?kinds=...` wire spellings.
pub(crate) fn expand_wire_kinds(raw: &str) -> Vec<String> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return Vec::new();
    }
    let slice: &[&str] = match lower.as_str() {
        "fn" | "fns" | "func" | "funcs" | "function" | "functions" => {
            &["function", "method", "constructor"]
        }
        "method" | "methods" => &["method"],
        "constructor" | "constructors" => &["constructor"],
        "const" | "consts" | "constant" | "constants" => &["const", "constant", "static"],
        "static" | "statics" => &["static"],
        "mod" | "mods" | "module" | "modules" | "namespace" | "namespaces" => {
            &["module", "namespace"]
        }
        "type" | "types" => &[
            "struct",
            "enum",
            "trait",
            "interface",
            "class",
            "record",
            "union",
            "type",
            "type_alias",
        ],
        "type_alias" | "type_aliases" | "typealias" | "typealiases" => &["type", "type_alias"],
        "class" | "classes" | "record" | "records" => &["class", "record"],
        "struct" | "structs" => &["struct"],
        "enum" | "enums" => &["enum"],
        "trait" | "traits" => &["trait"],
        "interface" | "interfaces" => &["interface"],
        "union" | "unions" => &["union"],
        "field" | "fields" | "property" | "properties" => &["field", "property"],
        "macro" | "macros" => &["macro"],
        _ => return vec![lower],
    };
    slice.iter().map(|s| (*s).to_owned()).collect()
}

/// Extract the immediate enclosing owner segment from a qualified symbol name.
pub(crate) fn owner_from_qual(qual: &str) -> String {
    let split_at = match (qual.rfind("::"), qual.rfind('.')) {
        (Some(colons), Some(dot)) => Some(colons.max(dot)),
        (Some(colons), None) => Some(colons),
        (None, Some(dot)) => Some(dot),
        (None, None) => None,
    };
    split_at
        .and_then(|idx| qual[..idx].rsplit([':', '.']).find(|seg| !seg.is_empty()))
        .unwrap_or_default()
        .to_owned()
}

/// Whether a trimmed source line is a doc comment, block comment, or attribute.
pub(crate) fn is_doc_or_attr_line(line: &str) -> bool {
    line.starts_with("//")
        || line.starts_with("/*")
        || line.starts_with('*')
        || (line.starts_with('[') && line.ends_with(']'))
        || line.starts_with('@')
        || line.starts_with('#')
}
