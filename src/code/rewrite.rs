//! Linear-time, non-recursive REPL rewriter for user JavaScript/TypeScript.
//!
//! Splits top-level statements in a single O(N) lexical pass with an explicit
//! heap stack for template literal interpolations (zero C-stack recursion),
//! strips standalone `await` and leading `return `, and wraps top-level
//! expression statements in `__print(label, (expr));`. Syntax validation and
//! TypeScript type erasure are performed by `dquickts` itself under its own
//! stack and memory limits.

/// Result of preparing raw user input for evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreparedProgram {
    /// Trimmed source after stripping any outer Markdown fence.
    pub(crate) stripped: String,
    /// Rewritten source ready for `dquickts` evaluation.
    pub(crate) rewritten: String,
    /// Whether `stripped` may fall back to `find(stripped)` if `dquickts`
    /// reports a `SyntaxError` (e.g. a natural-language phrase or `file:line`).
    pub(crate) allow_bare_fallback: bool,
}

/// Prepare raw user input into executable JavaScript/TypeScript with REPL
/// auto-printing.
pub(crate) fn prepare_program(raw: &str) -> PreparedProgram {
    let stripped = strip_fences(raw.trim());
    if stripped.is_empty() {
        return PreparedProgram {
            stripped: String::new(),
            rewritten: String::new(),
            allow_bare_fallback: false,
        };
    }
    if is_bare_identifier(stripped) {
        return PreparedProgram {
            stripped: stripped.to_owned(),
            rewritten: wrap_find_literal(stripped),
            allow_bare_fallback: false,
        };
    }
    let rewritten = rewrite_statements(stripped);
    PreparedProgram {
        stripped: stripped.to_owned(),
        rewritten,
        allow_bare_fallback: looks_like_bare_query(stripped),
    }
}

/// Wrap raw text `input` as a single auto-printed `find(...)` call.
pub(crate) fn wrap_find_literal(input: &str) -> String {
    let json = serde_json::to_string(input).unwrap_or_else(|_| "\"\"".to_owned());
    format!("__print({json}, (find({json})));")
}

/// Remove a single outer Markdown fenced code block (` ```js ... ``` `).
fn strip_fences(input: &str) -> &str {
    let Some(after_open) = input.strip_prefix("```") else {
        return input;
    };
    let Some(newline) = after_open.find('\n') else {
        return input;
    };
    let body = &after_open[newline + 1..];
    body.strip_suffix("```").unwrap_or(body).trim()
}

/// Return true for a single symbol identifier like `search_scope` or `Client::send`.
fn is_bare_identifier(input: &str) -> bool {
    !input.is_empty()
        && input
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | ':' | '$'))
}

/// Return true when invalid JS looks like a bare path or natural-language phrase.
fn looks_like_bare_query(input: &str) -> bool {
    !input
        .chars()
        .any(|ch| matches!(ch, '(' | ')' | '{' | '}' | ';' | '='))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokKind {
    Ident,
    Number,
    String,
    Regex,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Semi,
    Comma,
    Dot,
    Arrow,
    Assign,
    IncDec,
    Op,
}

#[derive(Debug, Clone, Copy)]
struct Token {
    kind: TokKind,
    start: usize,
    end: usize,
    newline_before: bool,
}

/// Tokenize `input` in a single O(N) pass, tracking regex-vs-division context
/// and template-literal `${...}` nesting without recursion.
fn tokenize(input: &str) -> Vec<Token> {
    let bytes = input.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    let mut template_braces: Vec<usize> = Vec::new();
    let mut brace_depth: usize = 0;
    let mut prev_allows_regex = true;

    while i < bytes.len() {
        let (next_i, newline_before) = skip_trivia(bytes, i);
        i = next_i;
        if i >= bytes.len() {
            break;
        }
        let (tok, next_i, allows_regex) = scan_next_token(
            input,
            i,
            newline_before,
            prev_allows_regex,
            &mut brace_depth,
            &mut template_braces,
        );
        tokens.push(tok);
        i = next_i;
        prev_allows_regex = allows_regex;
    }

    tokens
}

fn skip_trivia(bytes: &[u8], mut i: usize) -> (usize, bool) {
    let mut newline = false;
    let len = bytes.len();
    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            if b == b'\n' || b == b'\r' {
                newline = true;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' || bytes[i] == b'\r' {
                    newline = true;
                }
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        break;
    }
    (i, newline)
}

fn scan_next_token(
    input: &str,
    start: usize,
    newline_before: bool,
    prev_allows_regex: bool,
    brace_depth: &mut usize,
    template_braces: &mut Vec<usize>,
) -> (Token, usize, bool) {
    let bytes = input.as_bytes();
    let b = bytes[start];
    let mk = |kind, end| Token {
        kind,
        start,
        end,
        newline_before,
    };

    if b == b'\'' || b == b'"' {
        let end = scan_quoted(bytes, start, b);
        return (mk(TokKind::String, end), end, false);
    }
    if b == b'`' {
        let (end, opened) = scan_template_chunk(bytes, start + 1);
        let kind = if opened {
            template_braces.push(*brace_depth);
            *brace_depth += 1;
            TokKind::LBrace
        } else {
            TokKind::String
        };
        return (mk(kind, end), end, opened);
    }
    if b == b'}'
        && template_braces
            .last()
            .is_some_and(|&d| *brace_depth == d + 1)
    {
        *brace_depth -= 1;
        let (end, opened) = scan_template_chunk(bytes, start + 1);
        let kind = if opened {
            *brace_depth += 1;
            TokKind::Op
        } else {
            template_braces.pop();
            TokKind::RBrace
        };
        return (mk(kind, end), end, opened);
    }
    if b == b'/' && prev_allows_regex {
        let end = scan_regex(bytes, start);
        return (mk(TokKind::Regex, end), end, false);
    }
    if is_ident_start(b) || !b.is_ascii() {
        let end = scan_ident(input, start);
        return (
            mk(TokKind::Ident, end),
            end,
            keyword_allows_regex(&input[start..end]),
        );
    }
    if b.is_ascii_digit() {
        let end = scan_number(bytes, start);
        return (mk(TokKind::Number, end), end, false);
    }

    let (kind, end) = scan_punct(bytes, start);
    if kind == TokKind::LBrace {
        *brace_depth += 1;
    } else if kind == TokKind::RBrace {
        *brace_depth = brace_depth.saturating_sub(1);
    }
    let allows = !matches!(kind, TokKind::RParen | TokKind::RBracket | TokKind::IncDec);
    (mk(kind, end), end, allows)
}

fn scan_quoted(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == quote {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn scan_template_chunk(bytes: &[u8], mut i: usize) -> (usize, bool) {
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' {
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'`' {
            return (i + 1, false);
        }
        if b == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            return (i + 2, true);
        }
        i += 1;
    }
    (bytes.len(), false)
}

fn scan_regex(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    let mut escaped = false;
    let mut in_class = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' {
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'[' {
            in_class = true;
        } else if b == b']' {
            in_class = false;
        } else if b == b'/' && !in_class {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            return i;
        } else if b == b'\n' {
            return i;
        }
        i += 1;
    }
    bytes.len()
}

fn scan_ident(input: &str, mut i: usize) -> usize {
    let bytes = input.as_bytes();
    while i < bytes.len() {
        let b = bytes[i];
        if is_ident_continue(b) {
            i += 1;
        } else if !b.is_ascii() {
            let Some(ch) = input[i..].chars().next() else {
                break;
            };
            if ch.is_alphanumeric() || ch == '_' || ch == '$' {
                i += ch.len_utf8();
            } else {
                break;
            }
        } else {
            break;
        }
    }
    i
}

fn scan_number(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'_')) {
        if matches!(bytes[i], b'e' | b'E')
            && i + 1 < bytes.len()
            && matches!(bytes[i + 1], b'+' | b'-')
        {
            i += 2;
            continue;
        }
        i += 1;
    }
    i
}

fn scan_punct(bytes: &[u8], i: usize) -> (TokKind, usize) {
    let rest = &bytes[i..];
    for &(lit, kind) in &[
        (b">>>=".as_slice(), TokKind::Assign),
        (b"===".as_slice(), TokKind::Op),
        (b"!==".as_slice(), TokKind::Op),
        (b"<<=".as_slice(), TokKind::Assign),
        (b">>=".as_slice(), TokKind::Assign),
        (b"**=".as_slice(), TokKind::Assign),
        (b"&&=".as_slice(), TokKind::Assign),
        (b"||=".as_slice(), TokKind::Assign),
        (b"??=".as_slice(), TokKind::Assign),
        (b"...".as_slice(), TokKind::Op),
        (b"=>".as_slice(), TokKind::Arrow),
        (b"==".as_slice(), TokKind::Op),
        (b"!=".as_slice(), TokKind::Op),
        (b"<=".as_slice(), TokKind::Op),
        (b">=".as_slice(), TokKind::Op),
        (b"&&".as_slice(), TokKind::Op),
        (b"||".as_slice(), TokKind::Op),
        (b"??".as_slice(), TokKind::Op),
        (b"?.".as_slice(), TokKind::Dot),
        (b"++".as_slice(), TokKind::IncDec),
        (b"--".as_slice(), TokKind::IncDec),
        (b"+=".as_slice(), TokKind::Assign),
        (b"-=".as_slice(), TokKind::Assign),
        (b"*=".as_slice(), TokKind::Assign),
        (b"/=".as_slice(), TokKind::Assign),
        (b"%=".as_slice(), TokKind::Assign),
        (b"&=".as_slice(), TokKind::Assign),
        (b"|=".as_slice(), TokKind::Assign),
        (b"^=".as_slice(), TokKind::Assign),
    ] {
        if rest.starts_with(lit) {
            return (kind, i + lit.len());
        }
    }
    let kind = match bytes[i] {
        b'(' => TokKind::LParen,
        b')' => TokKind::RParen,
        b'[' => TokKind::LBracket,
        b']' => TokKind::RBracket,
        b'{' => TokKind::LBrace,
        b'}' => TokKind::RBrace,
        b';' => TokKind::Semi,
        b',' => TokKind::Comma,
        b'.' => TokKind::Dot,
        b'=' => TokKind::Assign,
        _ => TokKind::Op,
    };
    (kind, i + 1)
}

const fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

const fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn keyword_allows_regex(word: &str) -> bool {
    matches!(
        word,
        "return"
            | "case"
            | "throw"
            | "in"
            | "of"
            | "typeof"
            | "void"
            | "delete"
            | "new"
            | "yield"
            | "await"
            | "else"
            | "do"
    )
}

/// Split `input` into top-level statement token ranges and rewrite expression
/// statements into `__print(label, (expr));` in O(N) time.
fn rewrite_statements(input: &str) -> String {
    let tokens = tokenize(input);
    if tokens.is_empty() {
        return String::new();
    }

    // Check balanced delimiters; if unbalanced, pass through untouched so
    // `dquickts` reports the exact `SyntaxError` (or triggers bare fallback).
    if !delimiters_balanced(&tokens) {
        return input.to_owned();
    }

    let spans = split_top_level_statements(input, &tokens);
    let mut out = String::with_capacity(input.len() + spans.len() * 32);

    for (start_idx, end_idx) in spans {
        let slice = &tokens[start_idx..end_idx];
        if slice.is_empty() {
            continue;
        }
        let cleaned = render_without_await(input, slice);
        let trimmed = cleaned.trim();
        let trimmed = trimmed.strip_suffix(';').unwrap_or(trimmed).trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("return ") {
            let expr = rest.trim();
            if !expr.is_empty() {
                push_print(&mut out, expr);
            }
            continue;
        }
        if should_wrap_as_print(input, slice) {
            push_print(&mut out, trimmed);
        } else {
            out.push_str(cleaned.trim());
            if !cleaned.trim_end().ends_with([';', '}']) {
                out.push(';');
            }
            out.push('\n');
        }
    }

    out
}

fn push_print(out: &mut String, expr: &str) {
    let label = serde_json::to_string(expr).unwrap_or_else(|_| "\"\"".to_owned());
    out.push_str("__print(");
    out.push_str(&label);
    out.push_str(", (");
    out.push_str(expr);
    out.push_str("));\n");
}

fn delimiters_balanced(tokens: &[Token]) -> bool {
    let (mut paren, mut bracket, mut brace) = (0usize, 0usize, 0usize);
    for tok in tokens {
        match tok.kind {
            TokKind::LParen => paren += 1,
            TokKind::RParen => {
                let Some(next) = paren.checked_sub(1) else {
                    return false;
                };
                paren = next;
            }
            TokKind::LBracket => bracket += 1,
            TokKind::RBracket => {
                let Some(next) = bracket.checked_sub(1) else {
                    return false;
                };
                bracket = next;
            }
            TokKind::LBrace => brace += 1,
            TokKind::RBrace => {
                let Some(next) = brace.checked_sub(1) else {
                    return false;
                };
                brace = next;
            }
            _ => {}
        }
    }
    paren == 0 && bracket == 0 && brace == 0
}

fn split_top_level_statements(input: &str, tokens: &[Token]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let (mut paren, mut bracket, mut brace) = (0usize, 0usize, 0usize);
    let mut stmt_start = 0usize;

    for idx in 0..tokens.len() {
        let tok = tokens[idx];
        let at_top = paren == 0 && bracket == 0 && brace == 0;

        if at_top && idx > stmt_start {
            let prev = tokens[idx - 1];
            let block_closed = prev.kind == TokKind::RBrace
                && stmt_starts_with_block_form(input, tokens[stmt_start])
                && !continues_block(input, tok);
            let asi_break = tok.newline_before
                && !prev_continues_across_newline(input, prev)
                && !next_continues_across_newline(input, tok);
            if block_closed || asi_break {
                spans.push((stmt_start, idx));
                stmt_start = idx;
            }
        }

        if at_top && tok.kind == TokKind::Semi {
            if idx > stmt_start {
                spans.push((stmt_start, idx));
            }
            stmt_start = idx + 1;
            continue;
        }

        match tok.kind {
            TokKind::LParen => paren += 1,
            TokKind::RParen => paren = paren.saturating_sub(1),
            TokKind::LBracket => bracket += 1,
            TokKind::RBracket => bracket = bracket.saturating_sub(1),
            TokKind::LBrace => brace += 1,
            TokKind::RBrace => brace = brace.saturating_sub(1),
            _ => {}
        }
    }

    if stmt_start < tokens.len() {
        spans.push((stmt_start, tokens.len()));
    }
    spans
}

fn is_real_lbrace(input: &str, tok: Token) -> bool {
    tok.kind == TokKind::LBrace && input.as_bytes().get(tok.start) == Some(&b'{')
}

fn stmt_starts_with_block_form(input: &str, first: Token) -> bool {
    if is_real_lbrace(input, first) {
        return true;
    }
    first.kind == TokKind::Ident
        && matches!(
            &input[first.start..first.end],
            "function"
                | "async"
                | "class"
                | "abstract"
                | "for"
                | "while"
                | "do"
                | "if"
                | "switch"
                | "try"
                | "interface"
                | "enum"
                | "namespace"
        )
}

fn continues_block(input: &str, tok: Token) -> bool {
    if matches!(
        tok.kind,
        TokKind::Dot | TokKind::LParen | TokKind::LBracket | TokKind::Semi
    ) {
        return true;
    }
    tok.kind == TokKind::Ident
        && matches!(
            &input[tok.start..tok.end],
            "else" | "catch" | "finally" | "while"
        )
}

fn prev_continues_across_newline(input: &str, prev: Token) -> bool {
    if matches!(
        prev.kind,
        TokKind::Assign
            | TokKind::Comma
            | TokKind::Dot
            | TokKind::Arrow
            | TokKind::Op
            | TokKind::LParen
            | TokKind::LBracket
            | TokKind::LBrace
    ) {
        return true;
    }
    prev.kind == TokKind::Ident
        && matches!(
            &input[prev.start..prev.end],
            "const"
                | "let"
                | "var"
                | "typeof"
                | "void"
                | "delete"
                | "new"
                | "await"
                | "in"
                | "instanceof"
                | "of"
                | "else"
                | "do"
                | "async"
                | "export"
                | "import"
        )
}

fn next_continues_across_newline(input: &str, tok: Token) -> bool {
    if matches!(
        tok.kind,
        TokKind::Dot | TokKind::Arrow | TokKind::Assign | TokKind::Comma | TokKind::Semi
    ) {
        return true;
    }
    if tok.kind == TokKind::Op {
        let text = &input[tok.start..tok.end];
        // Unary `+`, `-`, `!`, `~` can start a new expression on the next line;
        // binary-only operators (`&&`, `||`, `??`, `?`, `:`, `*`, `/`, `%`,
        // equality/comparison) continue the prior expression.
        return !matches!(text, "!" | "~" | "+" | "-");
    }
    tok.kind == TokKind::Ident
        && matches!(
            &input[tok.start..tok.end],
            "else" | "catch" | "finally" | "in" | "instanceof" | "as" | "satisfies"
        )
}

/// Render the source range covered by `slice` while removing standalone
/// `await` keywords (never touching strings, regexes, or member names like
/// `foo.await`).
fn render_without_await(input: &str, slice: &[Token]) -> String {
    let first = slice[0].start;
    let last = slice[slice.len() - 1].end;
    let mut out = String::with_capacity(last - first);
    let mut cursor = first;

    for (idx, tok) in slice.iter().enumerate() {
        let is_await = tok.kind == TokKind::Ident
            && &input[tok.start..tok.end] == "await"
            && (idx == 0 || slice[idx - 1].kind != TokKind::Dot);
        if is_await {
            out.push_str(&input[cursor..tok.start]);
            cursor = tok.end;
            // Swallow one trailing space so `= await find()` becomes `= find()`.
            if cursor < last && input.as_bytes()[cursor] == b' ' {
                cursor += 1;
            }
        }
    }
    out.push_str(&input[cursor..last]);
    out
}

/// Return true when a top-level statement is a plain expression (not a
/// declaration, control-flow statement, block, or top-level assignment).
fn should_wrap_as_print(input: &str, slice: &[Token]) -> bool {
    let first = slice[0];
    if is_real_lbrace(input, first) {
        return false;
    }
    if first.kind == TokKind::Ident {
        let kw = &input[first.start..first.end];
        if matches!(
            kw,
            "const"
                | "let"
                | "var"
                | "function"
                | "class"
                | "for"
                | "while"
                | "do"
                | "if"
                | "switch"
                | "try"
                | "throw"
                | "break"
                | "continue"
                | "debugger"
                | "import"
                | "export"
                | "interface"
                | "enum"
                | "namespace"
                | "declare"
                | "abstract"
                | "using"
        ) {
            return false;
        }
        // `async function ...` is a declaration; `type Foo = ...` is a TS alias.
        if kw == "async"
            && slice
                .get(1)
                .is_some_and(|t| t.kind == TokKind::Ident && &input[t.start..t.end] == "function")
        {
            return false;
        }
        if kw == "type" && slice.get(1).is_some_and(|t| t.kind == TokKind::Ident) {
            return false;
        }
    }

    // Do not auto-print top-level assignment statements (`x = 1`, `x += 2`).
    let (mut paren, mut bracket, mut brace) = (0usize, 0usize, 0usize);
    for tok in slice {
        match tok.kind {
            TokKind::LParen => paren += 1,
            TokKind::RParen => paren = paren.saturating_sub(1),
            TokKind::LBracket => bracket += 1,
            TokKind::RBracket => bracket = bracket.saturating_sub(1),
            TokKind::LBrace => brace += 1,
            TokKind::RBrace => brace = brace.saturating_sub(1),
            TokKind::Assign if paren == 0 && bracket == 0 && brace == 0 => return false,
            _ => {}
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::prepare_program;

    #[test]
    fn rewrites_expression_statements_and_leaves_declarations_intact() {
        let js = r#"
const dead = find("src/net.rs").members().kind("fn");
dead.sigs()
"#;
        let out = prepare_program(js).rewritten;
        assert!(out.contains("const dead ="), "{out}");
        assert!(
            out.contains("__print(\"dead.sigs()\", (dead.sigs()));"),
            "{out}"
        );
    }

    #[test]
    fn preserves_string_escapes_and_utf8_and_member_brackets() {
        let js = r#"["a → b", "c 🚀 d"].join("\n"); find(/./)[0]"#;
        let out = prepare_program(js).rewritten;
        assert!(out.contains("a → b"), "{out}");
        assert!(out.contains("c 🚀 d"), "{out}");
        assert!(out.contains(r#".join("\n")"#), "{out}");
        assert!(
            out.contains(r#"__print("find(/./)[0]", (find(/./)[0]));"#),
            "{out}"
        );
    }

    #[test]
    fn handles_multiline_chaining_and_asi_and_typescript() {
        let ts = r#"
type Pair = { name: string };
const xs: Pair[] = find("foo")
  .not("tests")
  .lines()
  as Pair[]
xs.map((p: Pair) => p.name)
"#;
        let out = prepare_program(ts).rewritten;
        assert!(!out.contains("__print(\"type Pair"), "{out}");
        assert!(!out.contains("__print(\"const xs"), "{out}");
        assert!(out.contains("const xs: Pair[] = find(\"foo\")"), "{out}");
        assert!(out.contains("as Pair[];"), "{out}");
        assert!(
            out.contains(
                r#"__print("xs.map((p: Pair) => p.name)", (xs.map((p: Pair) => p.name)));"#
            ),
            "{out}"
        );
    }

    #[test]
    fn strips_fences_and_wraps_bare_identifiers() {
        assert_eq!(
            prepare_program("Client::send").rewritten,
            "__print(\"Client::send\", (find(\"Client::send\")));"
        );
        let phrase = prepare_program("how are retries capped");
        assert!(phrase.allow_bare_fallback);
        let fenced = "```ts\nfind(\"foo\")\n```";
        assert!(
            prepare_program(fenced)
                .rewritten
                .contains("__print(\"find(\\\"foo\\\")\", (find(\"foo\")));")
        );
    }

    #[test]
    fn strips_await_outside_strings_only() {
        let js = r#"const x = await find("await retry"); x.lines()"#;
        let out = prepare_program(js).rewritten;
        assert!(out.contains("\"await retry\""), "{out}");
        assert!(!out.contains("= await "), "{out}");
    }

    #[test]
    fn auto_prints_top_level_template_literals_with_interpolations() {
        let js = r"const n = 3; `${n} callers`";
        let out = prepare_program(js).rewritten;
        assert!(
            out.contains(r#"__print("`${n} callers`", (`${n} callers`));"#),
            "{out}"
        );
    }

    #[test]
    fn handles_deep_nesting_and_many_statements_without_stack_overflow() {
        let deep = format!("{}1{}", "(".repeat(10_000), ")".repeat(10_000));
        let prepared = prepare_program(&deep);
        assert!(prepared.rewritten.starts_with("__print("));

        let many = "1;".repeat(25_000);
        let prepared = prepare_program(&many);
        assert!(prepared.rewritten.contains("__print(\"1\", (1));"));
    }
}
