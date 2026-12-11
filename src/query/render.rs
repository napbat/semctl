//! Pure result-rendering: format the typed `api::…` responses (and plain
//! strings) the query operations receive into the text an MCP host shows the
//! model. No `Client`, no `async`, no network — just formatting, so this
//! layer is cheap to unit-test in isolation.
//!
//! Every rendered file name is the codebase-relative path that the server
//! reports, never a host path: the root of a checkout is a fact of the
//! session, not of each hit, and repeating it costs about 75 characters per
//! hit. [`hit_location`] and [`api::located`] format every location.

use std::borrow::Cow;
use std::fmt::Write;
use std::path::Path;

use crate::client::api;

use super::completeness::write_expansion_marker;
use super::inspection::GRAPH_LIST_CAP;
use super::source::HitSource;

/// The codebase that a result answers about. Source verification reads local
/// bytes only for hits of the selected checkout. The renderer labels a hit of
/// any other codebase, because each path is relative to its own codebase root.
#[derive(Clone, Copy)]
pub(super) struct HitContext<'a> {
    root: Option<&'a Path>,
    codebase_id: Option<&'a str>,
    allow_unidentified: bool,
}

impl<'a> HitContext<'a> {
    /// A result of the `codebase_id` codebase that no source check reads.
    pub(super) fn selected(codebase_id: Option<&'a str>) -> Self {
        Self {
            root: None,
            codebase_id,
            allow_unidentified: true,
        }
    }

    pub(super) fn search(
        root: Option<&'a Path>,
        codebase_id: Option<&'a str>,
        scoped: bool,
    ) -> Self {
        Self {
            root,
            codebase_id,
            allow_unidentified: scoped,
        }
    }

    pub(super) fn root_for(self, hit: &api::SearchHit) -> Option<&'a Path> {
        match (hit.codebase_id.as_deref(), self.codebase_id) {
            (Some(hit_id), Some(selected)) if hit_id == selected => self.root,
            (None, _) | (Some(_), None) if self.allow_unidentified => self.root,
            _ => None,
        }
    }

    /// Whether `hit` names a codebase other than the selected one. Its path
    /// is then relative to that other codebase, so the hit names it.
    fn foreign(self, hit: &api::SearchHit) -> bool {
        hit.codebase_id
            .as_deref()
            .is_some_and(|id| Some(id) != self.codebase_id)
    }
}

/// Drop Windows' `\\?\` extended-length ("verbatim") prefix that
/// `fs::canonicalize` stamps onto the checkout root: terminals and editors don't
/// treat a `\\?\C:\…` path as clickable. The binding reports of
/// `current_context` and the inspector identity show the root this way.
/// `\\?\C:\x` -> `C:\x`; `\\?\UNC\srv\share` -> `\\srv\share`. No-op otherwise
/// (and on non-Windows, where the prefix never appears).
pub(super) fn strip_verbatim_prefix(p: String) -> String {
    if let Some(rest) = p.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = p.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        p
    }
}

/// Compact one-line-plus-signature renderer for a borrowed hit list — used by
/// `trace` for the caller/callee groups, where the full snippet block of
/// [`render_hits`] would bury the structure.
pub(super) fn render_compact(hits: &[api::SearchHit], empty_msg: &str) -> String {
    if hits.is_empty() {
        return format!("{empty_msg}\n");
    }
    let mut out = String::from("| Location | Symbol | Access |\n| --- | --- | --- |\n");
    for h in hits {
        let marker = write_marker(h);
        writeln!(
            out,
            "| {} | {} | {} |",
            markdown_cell(&hit_location(h)),
            markdown_cell(&hit_symbol(h)),
            markdown_cell(if marker.is_empty() {
                "-"
            } else {
                marker.trim()
            })
        )
        .expect("writing to a String cannot fail");
    }
    out
}

/// Render a plain list of external-boundary monikers (the `reaches` /
/// `flows_into` value-flow results), one per line.
pub(super) fn render_boundaries(boundaries: &[String], empty_msg: &str) -> String {
    if boundaries.is_empty() {
        return format!("{empty_msg}\n");
    }
    let mut out = String::new();
    for b in boundaries {
        writeln!(out, "- {}", markdown_code(b)).expect("writing to a String cannot fail");
    }
    writeln!(
        out,
        "\n({} boundar{})",
        boundaries.len(),
        if boundaries.len() == 1 { "y" } else { "ies" }
    )
    .expect("writing to a String cannot fail");
    out
}

/// Render a file list (sorted by path).
pub(super) fn render_files(files: &[api::CodebaseFile]) -> String {
    let mut out = String::from("| Path | Bytes |\n| --- | ---: |\n");
    for f in files {
        writeln!(out, "| {} | {} |", markdown_cell(&f.path), f.size)
            .expect("writing to a String cannot fail");
    }
    out
}

/// Keep outline depth explicit and declaration bodies separate from metadata.
pub(super) fn render_outline(outline: &api::FileOutline) -> String {
    let location = outline.path.as_str();
    let mut out = format!(
        "{} · {} outline entries\n\n| Depth | Position | Kind | Symbol |\n| ---: | --- | --- | --- |\n",
        markdown_code(location),
        outline.entries.len(),
    );
    for entry in &outline.entries {
        let symbol = entry
            .qualified_symbol
            .as_deref()
            .or(entry.symbol.as_deref())
            .unwrap_or("-");
        writeln!(
            out,
            "| {} | {} | {} | {} |",
            entry.depth,
            entry.anchor(),
            markdown_cell(entry.symbol_kind.as_deref().unwrap_or(&entry.kind)),
            markdown_cell(symbol)
        )
        .expect("writing to a String cannot fail");
    }
    out.push('\n');
    for entry in &outline.entries {
        if let Some(body) = &entry.body {
            writeln!(
                out,
                "### {}\n",
                markdown_code(&api::located(location, Some(entry.anchor())))
            )
            .expect("writing to a String cannot fail");
            render_fenced(&mut out, body, source_language_hint(&outline.path));
            out.push('\n');
        }
    }
    out
}

/// Render project fields as Markdown tables. Tables also remain readable in
/// ordinary terminal output.
pub fn render_projects(graph: &api::ProjectGraph) -> String {
    if graph.projects.is_empty() && graph.groups.is_empty() {
        return "(no projects detected — synced files may not include manifests)".into();
    }
    let mut out = String::new();
    if !graph.groups.is_empty() {
        out.push_str("| Group | Kind | Root | Members |\n| --- | --- | --- | ---: |\n");
        for g in &graph.groups {
            writeln!(
                out,
                "| {} | {} | {} | {} |",
                markdown_cell(&g.name),
                markdown_cell(&g.kind),
                markdown_cell(&g.root),
                g.children.len()
            )
            .expect("writing to a String cannot fail");
        }
        out.push('\n');
    }
    if !graph.projects.is_empty() {
        out.push_str(
            "| Project | Kind | Root | Files | Config |\n| --- | --- | --- | ---: | --- |\n",
        );
        for p in &graph.projects {
            writeln!(
                out,
                "| {} | {} | {} | {} | {} |",
                markdown_cell(&p.name),
                markdown_cell(&p.kind),
                markdown_cell(&p.root),
                p.file_count,
                markdown_cell(p.config_file.as_deref().unwrap_or("-"))
            )
            .expect("writing to a String cannot fail");
        }
    }
    out
}

/// Append a note when the listing was capped below the reported total.
pub(super) fn truncation_note(out: &mut String, shown: usize, total: u32) {
    if shown < total as usize {
        write!(
            out,
            "\n(showing {shown} of {total} — capped at {GRAPH_LIST_CAP}; narrow the codebase to see the rest)\n"
        )
        .expect("writing to a String cannot fail");
    }
}

/// Render a file tree depth-first with two-space indentation; directories get a
/// trailing `/`.
pub(super) fn render_tree(nodes: &[api::FileTreeNode], depth: usize, out: &mut String) {
    for n in nodes {
        let pad = "  ".repeat(depth);
        if n.is_directory {
            writeln!(out, "{pad}{}/", n.name).expect("writing to a String cannot fail");
            if let Some(children) = &n.children {
                render_tree(children, depth + 1, out);
            }
        } else {
            writeln!(out, "{pad}{}", n.name).expect("writing to a String cannot fail");
        }
    }
}

/// Render a hit list as Markdown. The count and first location lead the output.
/// Each hit has a heading, a fenced snippet, and source metadata.
///
/// `show_score` gates the relevance score: it's meaningful for `search`
/// (ranked by hybrid similarity) but a constant 0.000 for the symbol-graph
/// lookups (`find_definition` / `find_references`), where printing it is
/// noise that invites the reader to mistrust a deterministic result.
pub(super) fn render_hits(
    hits: &[api::SearchHit],
    empty_msg: &str,
    codebase_id: Option<&str>,
    show_score: bool,
) -> String {
    render_hits_inner(
        hits,
        empty_msg,
        HitContext::selected(codebase_id),
        show_score,
        &[],
        false,
    )
}

/// As [`render_hits`], but includes the per-hit source-binding outcome before
/// indexed evidence. `full_body` prints the full returned snippet; source
/// validation never replaces or relocates that evidence.
pub(super) fn render_hits_inner(
    hits: &[api::SearchHit],
    empty_msg: &str,
    context: HitContext<'_>,
    show_score: bool,
    sources: &[HitSource],
    full_body: bool,
) -> String {
    if hits.is_empty() {
        return empty_msg.to_string();
    }
    let mut out = format!(
        "**{} {}**",
        hits.len(),
        if hits.len() == 1 { "match" } else { "matches" }
    );
    out.push('\n');
    if show_score {
        render_search_table(&mut out, hits, sources);
    }
    for (index, h) in hits.iter().enumerate() {
        if show_score {
            writeln!(out, "\n**{}**", index + 1).expect("writing to a String cannot fail");
        } else {
            render_hit_heading(&mut out, h);
        }
        // The preview starts at the first nonblank line. Expanded bodies retain
        // all source bytes, including leading blank lines and indentation.
        let snippet = if full_body {
            Cow::Borrowed(h.snippet.as_str())
        } else {
            Cow::Owned(
                h.snippet
                    .lines()
                    .skip_while(|line| line.trim().is_empty())
                    .take(4)
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        };
        if !snippet.is_empty() {
            render_fenced(&mut out, &snippet, h.language.as_deref());
        }
        render_hit_metadata(&mut out, h, context.foreign(h));
        if show_score {
            writeln!(out, "Score: {:.3}", h.score).expect("writing to a String cannot fail");
        }
        if let Some(source) = sources.get(index) {
            if matches!(
                source,
                HitSource::ChangedLocal | HitSource::IndexedRangeMismatch
            ) && let Some(reason) = source.warning()
            {
                writeln!(out, "Source detail: {reason}").expect("writing to a String cannot fail");
            }
            render_source_diagnostic(&mut out, h.path.as_deref().unwrap_or("(no path)"), source);
        }
        out.push('\n');
    }
    if sources
        .iter()
        .any(|source| matches!(source, HitSource::Bound))
    {
        out.push_str("Verified source means matching ready-source bytes and reported coordinates, not semantic symbol/focus identity.\n");
    }
    out
}

/// Rank rows summarize the same evidence retained in the source previews below.
fn render_search_table(out: &mut String, hits: &[api::SearchHit], sources: &[HitSource]) {
    // Both scales match the native inspector and are query-relative, not confidence.
    // Nonnegative scores use ratios; signed scores use the result set's range.
    let scale = score_scale(hits);
    out.push_str("\n| | Match | Source |\n| --- | --- | --- |\n");
    for (index, hit) in hits.iter().enumerate() {
        let binding = match sources.get(index) {
            Some(HitSource::Bound) => "bound",
            Some(HitSource::ChangedLocal) => "changed",
            Some(HitSource::IndexedRangeMismatch) => "range mismatch",
            Some(HitSource::Unverified(_)) => "unverified",
            None => "not probed",
        };
        write!(
            out,
            "| {}\u{a0}{} | {} — {}",
            index + 1,
            score_bar(hit.score, scale),
            markdown_code(&hit_location(hit)).replace('|', "\\|"),
            markdown_code(&format!("{}{}", hit_symbol(hit), write_marker(hit))).replace('|', "\\|"),
        )
        .expect("writing to a String cannot fail");
        write_expansion_marker(out, hit);
        writeln!(out, " | {binding} |").expect("writing to a String cannot fail");
    }
}

#[derive(Clone, Copy)]
enum ScoreScale {
    Ratio(f64),
    Range { min: f64, max: f64 },
}

fn score_scale(hits: &[api::SearchHit]) -> Option<ScoreScale> {
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    for hit in hits {
        if !hit.score.is_finite() {
            return None;
        }
        min = min.min(hit.score);
        max = max.max(hit.score);
    }
    if min >= 0.0 {
        (max > 0.0).then_some(ScoreScale::Ratio(max))
    } else {
        (max - min > 1e-12).then_some(ScoreScale::Range { min, max })
    }
}

fn score_bar(score: f64, scale: Option<ScoreScale>) -> &'static str {
    const BARS: [&str; 6] = ["▱▱▱▱▱", "▰▱▱▱▱", "▰▰▱▱▱", "▰▰▰▱▱", "▰▰▰▰▱", "▰▰▰▰▰"];
    scale.map_or("—", |scale| {
        let strength = match scale {
            ScoreScale::Ratio(max) => score / max,
            ScoreScale::Range { min, max } => 0.1 + 0.9 * (score - min) / (max - min),
        };
        BARS[[0.0, 0.2, 0.4, 0.6, 0.8].partition_point(|threshold| strength > *threshold)]
    })
}

fn render_hit_heading(out: &mut String, hit: &api::SearchHit) {
    out.push_str("### ");
    write!(
        out,
        "{} — {}",
        markdown_code(&hit_location(hit)),
        markdown_code(&hit_symbol(hit))
    )
    .expect("writing to a String cannot fail");
    let marker = write_marker(hit);
    if !marker.is_empty() {
        write!(out, " {}", markdown_code(marker.trim())).expect("writing to a String cannot fail");
    }
    write_expansion_marker(out, hit);
    out.push('\n');
}

/// Raw failures follow the preview and remain fenced, including hostile Markdown.
pub(crate) fn render_source_diagnostic(out: &mut String, path: &str, source: &HitSource) {
    if let HitSource::Unverified(reason) = source {
        writeln!(
            out,
            "\nSource verification diagnostic for {}:",
            markdown_code(path)
        )
        .expect("writing to a String cannot fail");
        render_fenced(out, reason, Some("text"));
    }
}

/// `foreign` names the codebase of a hit outside the selected codebase. A hit
/// of the selected codebase leaves it out: the session already knows it.
fn render_hit_metadata(out: &mut String, hit: &api::SearchHit, foreign: bool) {
    write!(out, "Domain: {}", markdown_code(&hit.domain_id))
        .expect("writing to a String cannot fail");
    if !hit.kind.is_empty() {
        write!(out, " · Kind: {}", markdown_code(&hit.kind))
            .expect("writing to a String cannot fail");
    }
    if let Some(codebase) = hit.codebase_id.as_deref().filter(|_| foreign) {
        write!(out, " · Codebase: {}", markdown_code(codebase))
            .expect("writing to a String cannot fail");
    }
    out.push('\n');
}

/// Keep untrusted values on one line and outside Markdown syntax.
pub(super) fn markdown_code(value: &str) -> String {
    if value.is_empty() {
        return "(empty)".into();
    }
    let mut text = String::new();
    for character in value.chars() {
        if character.is_control() {
            text.extend(character.escape_default());
        } else {
            text.push(character);
        }
    }
    let fence = "`".repeat(longest_backtick_run(&text).saturating_add(1));
    // Padding separates delimiter backticks and preserves surrounding spaces.
    // CommonMark removes one padding space at each end of a code span.
    let needs_padding = text.starts_with('`')
        || text.ends_with('`')
        || (text.starts_with(' ') && text.ends_with(' ') && !text.trim().is_empty());
    let padding = if needs_padding { " " } else { "" };
    format!("{fence}{padding}{text}{padding}{fence}")
}

/// Keep pipe escapes outside code spans, including values ending in backslashes.
pub(super) fn markdown_cell(value: &str) -> String {
    if !value.contains('|') {
        return markdown_code(value);
    }
    let mut out = String::new();
    for (index, part) in value.split('|').enumerate() {
        if index > 0 {
            out.push_str("\\|");
        }
        if !part.is_empty() {
            out.push_str(&markdown_code(part));
        }
    }
    out
}

/// Pass suffixes as display-only hints to the host's grammar-alias resolver.
/// This does not identify a parser language; absent or unsafe hints render text.
pub(super) fn source_language_hint(path: &str) -> Option<&str> {
    let path = Path::new(path);
    match path.file_name()?.to_str()? {
        "CMakeLists.txt" => return Some("cmake"),
        "Makefile" | "makefile" => return Some("makefile"),
        "Dockerfile" => return Some("dockerfile"),
        _ => {}
    }
    let suffix = path.extension()?.to_str()?;
    // Fence normalization lowercases hints. Preserve the C++ meaning of `.C`.
    Some(if suffix == "C" { "cpp" } else { suffix })
}

/// Protect whitespace and source delimiters without changing the body bytes.
pub(super) fn render_fenced(out: &mut String, body: &str, language: Option<&str>) {
    let fence = "`".repeat(longest_backtick_run(body).saturating_add(1).max(3));
    let language = fence_language(language);
    write!(out, "{fence}{language}\n{body}").expect("writing to a String cannot fail");
    if !body.ends_with('\n') {
        out.push('\n');
    }
    writeln!(out, "{fence}").expect("writing to a String cannot fail");
}

fn longest_backtick_run(value: &str) -> usize {
    value
        .split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or(0)
}

/// Keep source literal even when the host reserves a fence for rich rendering.
fn fence_language(language: Option<&str>) -> Cow<'_, str> {
    let language = language
        .filter(|value| {
            !value.is_empty()
                && value.chars().all(|character| {
                    character.is_ascii_alphanumeric()
                        || matches!(character, '_' | '-' | '+' | '#' | '.')
                })
        })
        .unwrap_or("text");
    if language.eq_ignore_ascii_case("mermaid") {
        Cow::Borrowed("text")
    } else if language.eq_ignore_ascii_case("svg") {
        Cow::Borrowed("xml")
    } else if language.bytes().any(|byte| byte.is_ascii_uppercase()) {
        Cow::Owned(language.to_ascii_lowercase())
    } else {
        Cow::Borrowed(language)
    }
}

/// The symbol column: the MATCHED symbol, qualified by the declaration that
/// contains it when the server reports one (`dispatch in run_until`). Without
/// the qualifier a references list reads as the same symbol repeated at
/// unrelated lines — indistinguishable from a stale index.
///
/// A declaration hit (a definition or a caller) names itself as its own
/// enclosing declaration, so `charge in charge` adds nothing and reads like a
/// call site. Only a reference carries a read or write mark, so a recursive
/// reference keeps its qualifier.
fn hit_symbol(h: &api::SearchHit) -> String {
    let sym = h.symbol.as_deref().unwrap_or("-");
    match h.enclosing_symbol.as_deref() {
        Some(enclosing) if enclosing != sym || h.is_write.is_some() => {
            format!("{sym} in {enclosing}")
        }
        _ => sym.to_string(),
    }
}

/// Marks a reference site that WRITES the symbol; empty for a read or for a hit
/// carrying no classification (search / definition).
fn write_marker(h: &api::SearchHit) -> String {
    let mut parts = Vec::new();
    if let Some(is_write) = h.is_write {
        parts.push(if is_write {
            "write".to_string()
        } else {
            "read".to_string()
        });
    }
    if let Some(namespace) = &h.reference_namespace {
        parts.push(namespace.to_ascii_lowercase());
    }
    if let Some(kind) = &h.reference_kind {
        parts.push(kind.clone());
    }
    if let Some(target) = &h.qualified_symbol {
        parts.push(format!("-> {target}"));
    } else if let Some(target) = &h.external_target {
        parts.push(format!("-> {target}"));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" ({})", parts.join("; "))
    }
}

/// `path:line:column` for a hit, or `path:start-end` for a chunk. The path is
/// the codebase-relative path of the server. Shared by every hit renderer.
pub(crate) fn hit_location(h: &api::SearchHit) -> String {
    match &h.path {
        Some(p) => api::located(p, h.anchor()),
        None => "(no location)".into(),
    }
}

#[cfg(test)]
mod tests {

    use super::{HitContext, api, render_hits_inner, strip_verbatim_prefix};
    use crate::query::HitSource;

    /// A chunk `SearchHit` with a chosen chunk id + path — for the render test
    /// that keys on those.
    fn node(id: &str, path: &str) -> api::SearchHit {
        api::SearchHit {
            domain_id: "code".into(),
            id: id.into(),
            score: 0.0,
            path: Some(path.into()),
            range: None,
            name_range: None,
            chunk: Some(api::ChunkSpan {
                line_start: 1,
                line_end: 2,
                byte_start: 0,
                byte_end: 1,
            }),
            snippet_line_start: Some(1),
            snippet_line_end: Some(2),
            snippet_byte_start: Some(0),
            snippet_byte_end: Some(1),
            language: Some("rust".into()),
            symbol: Some(id.into()),
            qualified_symbol: None,
            enclosing_symbol: None,
            is_write: None,
            reference_namespace: None,
            reference_kind: None,
            external_target: None,
            codebase_id: None,
            kind: "function".into(),
            snippet: String::new(),
            expanded: None,
            expansion_reason: None,
        }
    }

    /// A hit whose expanded body has `lines` lines of 10 characters each.
    fn body(id: &str, lines: usize) -> api::SearchHit {
        let mut hit = node(id, &format!("{id}.rs"));
        hit.snippet = format!("{id}-body-ln\n").repeat(lines);
        hit
    }

    fn expanded(hits: &[api::SearchHit]) -> String {
        render_hits_inner(hits, "none", HitContext::selected(None), true, &[], true)
    }

    fn assert_score_bars(scores: &[f64], bars: &[&str]) {
        assert_eq!(scores.len(), bars.len());
        let hits: Vec<_> = scores
            .iter()
            .map(|&score| {
                let mut hit = node("result", "source.rs");
                hit.score = score;
                hit
            })
            .collect();
        let mut output = String::new();
        super::render_search_table(&mut output, &hits, &[]);
        for (index, bar) in bars.iter().enumerate() {
            assert!(
                output.contains(&format!("| {}\u{a0}{bar} |", index + 1)),
                "{output}"
            );
        }
    }

    #[test]
    fn search_bars_keep_nonnegative_ratio_thresholds() {
        assert_score_bars(
            &[1.0, 0.8, 0.6, 0.4, 0.2, 0.0],
            &["▰▰▰▰▰", "▰▰▰▰▱", "▰▰▰▱▱", "▰▰▱▱▱", "▰▱▱▱▱", "▱▱▱▱▱"],
        );
        assert_score_bars(&[2.0, 1.0], &["▰▰▰▰▰", "▰▰▰▱▱"]);
    }

    #[test]
    fn search_bars_scale_all_negative_scores_across_the_result_range() {
        assert_score_bars(&[-1.59, -3.865, -6.14], &["▰▰▰▰▰", "▰▰▰▱▱", "▰▱▱▱▱"]);
    }

    #[test]
    fn search_bars_scale_mixed_scores_across_the_result_range() {
        assert_score_bars(&[2.0, 0.0, -2.0], &["▰▰▰▰▰", "▰▰▰▱▱", "▰▱▱▱▱"]);
    }

    #[test]
    fn search_bars_are_unavailable_for_every_hit_when_any_score_is_nonfinite() {
        for score in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_score_bars(&[1.0, score, -2.0], &["—", "—", "—"]);
        }
    }

    #[test]
    fn search_bars_are_unavailable_without_a_nonzero_scale() {
        assert_score_bars(&[0.0, 0.0], &["—", "—"]);
        assert_score_bars(&[-2.0, -2.0], &["—", "—"]);
        assert_score_bars(&[-2.0], &["—"]);
        assert_score_bars(&[-2.0, -2.0 + 5e-13], &["—", "—"]);
        assert_score_bars(&[-2.0, -2.0 + 2e-12], &["▰▱▱▱▱", "▰▰▰▰▰"]);
    }

    /// The hits of a Symbol search as the server sends them: one expanded hit,
    /// one hit for each reason, and one hit without the fields.
    fn symbol_search_hits() -> Vec<api::SearchHit> {
        let hit = |id: &str, fields: &str| {
            format!(
                r#"{{"domainId":"code","id":"{id}","score":1.0,"path":"{id}.rs",
                    "chunk":{{"lineStart":1,"lineEnd":2,"byteStart":0,"byteEnd":1}},
                    "kind":"block","snippet":"{id}-snippet\n"{fields}}}"#
            )
        };
        let mut hits = vec![hit("body", r#","expanded":true"#)];
        for reason in [
            "SymbolChunk",
            "NoEnclosingSymbol",
            "GraphLoading",
            "Deadline",
            "ContentBudget",
            "MultipleProjects",
        ] {
            hits.push(hit(
                reason,
                &format!(r#","expanded":false,"expansionReason":"{reason}""#),
            ));
        }
        hits.push(hit("unspecified", r#","expanded":false"#));
        hits.push(hit("plain", ""));
        serde_json::from_str(&format!("[{}]", hits.join(",")))
            .expect("the hits of a Symbol search parse")
    }

    #[test]
    fn an_expanded_search_tells_for_each_hit_whether_it_is_the_symbol_body_and_why_not() {
        let out = expanded(&symbol_search_hits());
        let header = |id: &str| {
            out.lines()
                .find(|line| line.contains(&format!("`{id}.rs:1-2`")))
                .unwrap_or_else(|| panic!("no header for {id}: {out}"))
        };

        assert!(header("body").contains(" [expanded] |"), "{out}");
        assert!(header("unspecified").contains(" [not expanded] |"), "{out}");
        for (reason, why) in [
            (
                "SymbolChunk",
                "the snippet is the function or type chunk itself",
            ),
            ("NoEnclosingSymbol", "no named declaration contains the hit"),
            (
                "GraphLoading",
                "the graph is not ready; search again later for the body",
            ),
            (
                "Deadline",
                "the expansion deadline passed; use expand_chunk for more context",
            ),
            (
                "ContentBudget",
                "the body does not fit in the content budget of the server; use expand_chunk",
            ),
            (
                "MultipleProjects",
                "a search of more than one codebase does not expand hits",
            ),
        ] {
            assert!(
                header(reason).contains(&format!(" [not expanded: {reason} — {why}] |")),
                "{out}"
            );
        }
        assert!(!header("plain").contains("expanded"), "{out}");
    }

    #[test]
    fn expanded_bodies_render_in_full_because_the_server_owns_the_budget() {
        let out = expanded(&[body("a", 2_000), body("b", 1_500), body("c", 500)]);

        assert_eq!(out.matches("a-body-ln").count(), 2_000);
        assert_eq!(out.matches("b-body-ln").count(), 1_500);
        assert_eq!(out.matches("c-body-ln").count(), 500);
        assert!(!out.contains("shown as snippets"), "{out}");
    }

    #[test]
    fn search_locations_stay_codebase_relative_and_name_only_a_foreign_codebase() {
        let root = std::path::Path::new("checkout-a");
        let mut local = node("local", "src/lib.rs");
        local.codebase_id = Some("a".into());
        let mut remote = node("remote", "src/lib.rs");
        remote.codebase_id = Some("b".into());
        let unidentified = node("unidentified", "src/lib.rs");
        let context = HitContext::search(Some(root), Some("a"), false);
        let sources = [HitSource::ChangedLocal];
        let output = render_hits_inner(
            &[local, remote, unidentified],
            "none",
            context,
            true,
            &sources,
            false,
        );
        for symbol in ["`local`", "`remote`", "`unidentified`"] {
            let row = output.lines().find(|line| line.contains(symbol)).unwrap();
            assert!(row.contains("`src/lib.rs:1-2`"), "{output}");
        }
        assert!(!output.contains("checkout-a"), "{output}");
        assert!(!output.contains("Codebase: `a`"), "{output}");
        assert!(output.contains("Codebase: `b`"), "{output}");
    }

    #[test]
    fn graph_hits_name_the_relative_path_and_no_codebase_of_the_session() {
        let mut hit = node("dispatch", "src/run.rs");
        hit.codebase_id = Some("a".into());
        let output = super::render_hits(&[hit], "none", Some("a"), false);
        assert!(
            output.contains("### `src/run.rs:1-2` — `dispatch`"),
            "{output}"
        );
        assert!(!output.contains("Codebase:"), "{output}");
    }

    #[test]
    fn legacy_search_hits_use_local_paths_only_for_a_scoped_request() {
        let root = std::path::Path::new("checkout");
        let hit = node("legacy", "source.rs");
        let scoped = HitContext::search(Some(root), Some("a"), true);
        let broad = HitContext::search(Some(root), Some("a"), false);
        assert_eq!(scoped.root_for(&hit), Some(root));
        assert_eq!(broad.root_for(&hit), None);
    }

    #[test]
    fn render_qualifies_a_reference_and_marks_a_write() {
        let mut read = node("dispatch", "run.rs");
        read.enclosing_symbol = Some("run_until".into());
        read.is_write = Some(false);
        let mut write = node("dispatch", "run.rs");
        write.enclosing_symbol = Some("reset".into());
        write.is_write = Some(true);
        write.reference_namespace = Some("Value".into());
        write.reference_kind = Some("assignment".into());
        write.qualified_symbol = Some("crate::dispatch".into());

        let out = render_hits_inner(
            &[read, write],
            "none",
            HitContext::selected(None),
            false,
            &[],
            false,
        );
        let lines: Vec<&str> = out.lines().filter(|l| l.contains("run.rs")).collect();

        assert!(lines[0].contains("dispatch in run_until"), "{out}");
        assert!(lines[0].contains("(read)"), "{out}");
        assert!(lines[1].contains("dispatch in reset"), "{out}");
        assert!(
            lines[1].contains("(write; value; assignment; -> crate::dispatch)"),
            "{out}"
        );
        assert!(
            !out.contains("hybrid score"),
            "graph hits have no relevance score: {out}"
        );
    }

    #[test]
    fn render_names_a_declaration_once_and_keeps_a_recursive_reference_qualified() {
        let mut caller = node("charge", "billing.rs");
        caller.enclosing_symbol = Some("charge".into());
        let mut recursive = node("walk", "tree.rs");
        recursive.enclosing_symbol = Some("walk".into());
        recursive.is_write = Some(false);

        let out = render_hits_inner(
            &[caller, recursive],
            "none",
            HitContext::selected(None),
            false,
            &[],
            false,
        );

        assert!(out.contains("`charge`"), "{out}");
        assert!(!out.contains("charge in charge"), "{out}");
        assert!(out.contains("walk in walk"), "{out}");
    }

    /// `fn 😀é() { é😀(); }` on line 3 after `// ü\n// 日本\n`: the emoji is one
    /// character, two UTF-16 units, and four bytes.
    fn non_ascii_hits() -> Vec<api::SearchHit> {
        serde_json::from_value(serde_json::json!([
            {"domainId": "code", "id": "definition", "score": 1.0, "path": "src/ü.rs",
             "kind": "function", "snippet": "", "symbol": "😀é",
             "range": {"start": {"line": 3, "column": 1, "columnUtf16": 1, "byte": 16},
                       "end": {"line": 4, "column": 1, "columnUtf16": 1, "byte": 42}},
             "nameRange": {"start": {"line": 3, "column": 4, "columnUtf16": 4, "byte": 19},
                           "end": {"line": 3, "column": 6, "columnUtf16": 7, "byte": 25}}},
            {"domainId": "code", "id": "reference", "score": 1.0, "path": "src/ü.rs",
             "kind": "reference", "snippet": "", "symbol": "é😀",
             "range": {"start": {"line": 3, "column": 11, "columnUtf16": 12, "byte": 30},
                       "end": {"line": 3, "column": 13, "columnUtf16": 15, "byte": 36}}}
        ]))
        .expect("non-ASCII hits parse")
    }

    #[test]
    fn hit_locations_print_the_character_column_of_the_name_or_the_occurrence() {
        let hits = non_ascii_hits();
        assert_eq!(super::hit_location(&hits[0]), "src/ü.rs:3:4");
        assert_eq!(super::hit_location(&hits[1]), "src/ü.rs:3:11");
        let out = super::render_compact(&hits, "none");
        assert!(out.contains("| `src/ü.rs:3:4` | `😀é` |"), "{out}");
        assert!(out.contains("| `src/ü.rs:3:11` | `é😀` |"), "{out}");
    }

    #[test]
    fn source_diagnostics_preserve_raw_failure_after_source_without_markdown_injection() {
        let mut hit = node("original", "source.rs");
        hit.snippet = "fn original() {}".into();
        let diagnostic = "FileNotIndexed Pending\n```\n# injected heading\n````\n";
        let output = render_hits_inner(
            &[hit],
            "none",
            HitContext::selected(None),
            false,
            &[HitSource::Unverified(diagnostic.into())],
            true,
        );
        assert!(output.contains("source.rs:1-2") && output.contains("fn original() {}"));
        assert!(output.find("fn original() {}").unwrap() < output.find("FileNotIndexed").unwrap());
        assert!(output.contains(&format!("`````text\n{diagnostic}`````\n")));
    }

    #[test]
    fn render_fences_preserve_snippet_markdown_and_preview_line_selection() {
        let mut hit = node("snippet", "source.rs");
        hit.snippet =
            "\n  \nfn example() {\n    ```rust\n    ~~~\n    **text** <tag>  \n    omitted\n}"
                .into();
        let output = render_hits_inner(
            &[hit],
            "none",
            HitContext::selected(None),
            false,
            &[],
            false,
        );
        assert!(
            output.contains(
                "\n````rust\nfn example() {\n    ```rust\n    ~~~\n    **text** <tag>  \n````\n"
            ),
            "{output}"
        );
        assert!(!output.contains("omitted"), "{output}");
    }

    #[test]
    fn render_expanded_body_preserves_all_source_bytes() {
        let mut hit = node("expanded", "source.rs");
        let source = "\r\n  fn example() {\r\n    one\r\n    two\r\n    three\r\n    four\r\n    `````\r\n  }\r\n";
        hit.snippet = source.into();
        let output =
            render_hits_inner(&[hit], "none", HitContext::selected(None), false, &[], true);
        assert!(
            output.contains(&format!("\n``````rust\n{source}``````\n")),
            "{output}"
        );
    }

    #[test]
    fn render_untrusted_values_cannot_open_markdown_blocks() {
        let mut hit = node("`symbol`|\n<!--", "`source`|\n```\n.rs");
        hit.language = Some("rust\n```".into());
        hit.domain_id = "<details>\n```".into();
        hit.codebase_id = Some("a`\r\n# hidden".into());
        hit.snippet = "let value = 1;".into();
        let output =
            render_hits_inner(&[hit], "none", HitContext::selected(None), true, &[], false);
        let row = output
            .lines()
            .find(|line| line.contains("`symbol`"))
            .unwrap();
        assert!(row.contains("```` `source`\\|\\n```\\n.rs:1-2 ````"));
        assert!(row.contains("`` `symbol`\\|\\n<!-- ``"));
        assert!(output.contains("Codebase: ``a`\\r\\n# hidden``"));
        assert!(output.contains("\n```text\nlet value = 1;\n```\n"));
    }

    #[test]
    fn render_empty_results_preserves_the_exact_message() {
        for message in ["no results", "nothing calls `run`", ""] {
            assert_eq!(
                render_hits_inner(&[], message, HitContext::selected(None), true, &[], false,),
                message
            );
        }
    }

    #[test]
    fn render_missing_and_empty_values_remain_visible() {
        let mut hit = node("", "source.rs");
        hit.path = None;
        hit.domain_id.clear();
        hit.language = None;
        hit.kind.clear();
        let output = render_hits_inner(
            &[hit],
            "none",
            HitContext::selected(None),
            false,
            &[],
            false,
        );
        assert!(output.contains("`(no location)` — (empty)"));
        assert!(output.contains("Domain: (empty)"));
    }

    #[test]
    fn strips_drive_verbatim_prefix() {
        assert_eq!(
            strip_verbatim_prefix(r"\\?\C:\Users\dev\repo\src\lib.rs".into()),
            r"C:\Users\dev\repo\src\lib.rs"
        );
    }

    #[test]
    fn rewrites_unc_verbatim_prefix() {
        assert_eq!(
            strip_verbatim_prefix(r"\\?\UNC\server\share\file.rs".into()),
            r"\\server\share\file.rs"
        );
    }

    #[test]
    fn leaves_plain_paths_untouched() {
        // Already-clean Windows paths and POSIX paths pass through verbatim.
        assert_eq!(
            strip_verbatim_prefix(r"C:\already\clean.rs".into()),
            r"C:\already\clean.rs"
        );
        assert_eq!(
            strip_verbatim_prefix("/home/dev/repo/src/lib.rs".into()),
            "/home/dev/repo/src/lib.rs"
        );
    }
}
