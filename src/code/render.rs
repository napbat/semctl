//! Token-budgeted renderer for printed `code` tool results.
//!
//! Rendering reads graph metadata (caller/ref counts, inline small constants,
//! file outlines, attached methods) through [`GraphCache`], recording any cache
//! misses into `missing` so the replay loop fetches them in the same batch.

use std::collections::{BTreeSet, HashSet};
use std::fmt::Write;

use super::kinds::{is_callable_kind, is_doc_or_attr_line, is_type_kind};
use super::local::{LocalTree, is_test_symbol};
use super::model::{
    CodeRequest, GraphCache, LookupKey, PrintedItem, PrintedPlace, PrintedSet, PrintedValue,
    RenderLevel, Site, Symbol, enclosing_symbol,
};

/// Approximate character count per model token used to size output budgets.
pub(super) const CHARS_PER_TOKEN: usize = 4;

/// Minimum remaining character floor given to subsequent printed statements.
const MIN_STATEMENT_ROOM_CHARS: usize = 800;

/// Minimum per-body character share when rendering multiple full bodies.
const MIN_BODY_SHARE_CHARS: usize = 1_500;

/// Maximum constant/static declaration lines inlined beneath a function body.
const MAX_INLINE_CONST_LINES: usize = 12;

/// Maximum referenced constants inlined per rendered symbol.
const MAX_INLINE_CONSTS: usize = 6;

/// Maximum attached methods printed in a summary line beneath a type body.
const MAX_METHODS_PREVIEW: usize = 30;

/// Maximum call sites printed under one symbol in `sig` or `around` mode.
const MAX_SITES_PER_PLACE: usize = 4;

/// Maximum source snippet length when rendering non-symbol `sig` places.
const NON_SYM_SIG_CHARS: usize = 1_200;

/// Maximum label length printed as `expr = value` for plain results.
const MAX_PLAIN_LABEL_CHARS: usize = 70;

/// Maximum symbols in one `sig` list for which the renderer fetches per-symbol
/// incoming reference summaries (`· N refs`). Larger lists skip eager per-item
/// fan-out so listing a file outline or broad `.impls()` stays fast.
const MAX_SIG_EDGE_SUMMARIES: usize = 12;

/// Maximum files in one file-only set for which auto/sig rendering fetches and
/// prints full file outlines. Larger directory listings render as a compact
/// one-line-per-file list to avoid N outline RPCs and truncated output.
const MAX_AUTO_OUTLINE_FILES: usize = 3;

/// Maximum distinct files for which line-mode rendering fetches file outlines
/// solely to annotate visible lines with their enclosing symbol (`‹owner›`).
const MAX_ENCLOSING_OUTLINE_FILES: usize = 6;

/// Render all printed statements within `budget_tokens`.
///
/// Any graph lookup needed for summaries (such as caller counts or inline
/// constants) that is not yet cached is added to `missing`.
pub(crate) fn render_output(
    printed: &[PrintedItem],
    notes: &[String],
    failure: Option<&str>,
    budget_tokens: u32,
    cache: &GraphCache,
    local: &mut LocalTree,
    missing: &mut BTreeSet<LookupKey>,
) -> String {
    let mut ctx = RenderCtx {
        cache,
        local,
        missing,
        enclosing_outline_files: HashSet::new(),
    };
    let mut out = Vec::new();
    let mut left = CodeRequest::budget_chars(budget_tokens);

    for (index, item) in printed.iter().enumerate() {
        let remaining_items = printed.len() - index;
        let room = ((left / remaining_items) + (left / 6)).min(left);
        let text = match &item.value {
            PrintedValue::Places(set) => ctx.render_set(set, room),
            PrintedValue::Plain { text } => render_plain(&item.label, text, room),
        };
        left = left
            .saturating_sub(text.len())
            .max(MIN_STATEMENT_ROOM_CHARS);
        out.push(text);
    }

    if !notes.is_empty() {
        out.push(format!("{}\n", notes.join("\n")));
    }
    if let Some(err) = failure {
        out.push(format!("{err}\n"));
    }
    if out.is_empty() {
        "The program printed nothing. End with an expression, such as find(\"name\").".to_owned()
    } else {
        out.join("\n")
    }
}

fn render_plain(label: &str, text: &str, room: usize) -> String {
    let mut rendered = if !label.is_empty() && label.len() < MAX_PLAIN_LABEL_CHARS {
        format!("{label} = {text}\n")
    } else {
        format!("{text}\n")
    };
    if rendered.len() > room {
        let cut_at = rendered.floor_char_boundary(room);
        rendered.truncate(cut_at);
        rendered.push_str("\nCUT\n");
    }
    rendered
}

struct RenderCtx<'a> {
    cache: &'a GraphCache,
    local: &'a mut LocalTree,
    missing: &'a mut BTreeSet<LookupKey>,
    enclosing_outline_files: HashSet<String>,
}

impl RenderCtx<'_> {
    fn sym(&mut self, id: &str) -> Option<&Symbol> {
        if let Some(sym) = self.cache.symbols.get(id) {
            Some(sym)
        } else {
            self.missing.insert(LookupKey::Symbol(id.to_owned()));
            None
        }
    }

    fn render_set(&mut self, set: &PrintedSet, room: usize) -> String {
        let count = set.total_count.unwrap_or(set.items.len());
        let miss_prefix = if set.misses.is_empty() {
            String::new()
        } else {
            format!("{}\n", set.misses.join("\n"))
        };
        if count == 0 {
            let label = if set.how.is_empty() {
                String::new()
            } else {
                format!("{}: ", set.how)
            };
            let suffix = if set.exact {
                ""
            } else {
                " (search by meaning)"
            };
            let unresolved = format_unresolved(set.unresolved);
            return format!("{miss_prefix}{label}none{suffix}{unresolved}\n");
        }

        let level = self.choose_level(set, room);
        let head = format_header(set, &miss_prefix);
        let mut buf = head;
        let mut shown = 0usize;

        let line_only = set.items.iter().all(|item| item.kind == "line");
        let explicit_spans = set.exact
            && !set.items.is_empty()
            && set
                .items
                .iter()
                .all(|item| item.kind == "lines" && item.end > item.line);
        if (level == RenderLevel::Line && !explicit_spans)
            || (line_only && !matches!(level, RenderLevel::Around | RenderLevel::Body))
        {
            shown = self.append_line_rows(set, room, &mut buf);
        } else {
            for item in &set.items {
                let remaining = count - shown;
                let share = room
                    .saturating_sub(buf.len())
                    .checked_div(remaining.clamp(1, 4))
                    .unwrap_or(MIN_BODY_SHARE_CHARS)
                    .max(MIN_BODY_SHARE_CHARS);
                let chunk = match level {
                    RenderLevel::Around => self.render_around(item, set.pad),
                    RenderLevel::Sig => self.render_sig(item, count, set.exact),
                    RenderLevel::Body | RenderLevel::Auto | RenderLevel::Line => {
                        self.render_body(item, count, set.level, share, set.exact)
                    }
                };
                if buf.len() + chunk.len() > room && shown > 0 {
                    break;
                }
                buf.push_str(&chunk);
                shown += 1;
            }
        }

        if shown < count {
            buf = buf.replacen(" (complete)", "", 1);
            let _ = writeln!(
                buf,
                "CUT: {shown} of {count} shown. Narrow with .in/.not/.filter, use .lines(), or raise budget."
            );
        }
        buf
    }

    fn choose_level(&mut self, set: &PrintedSet, room: usize) -> RenderLevel {
        if set.level != RenderLevel::Auto {
            return set.level;
        }
        let line_only = set.items.iter().all(|item| item.kind == "line");
        if line_only {
            return RenderLevel::Line;
        }
        let has_sites = set.items.iter().any(|item| !item.sites.is_empty());
        if has_sites && is_relation_label(&set.how) {
            return RenderLevel::Sig;
        }
        if set.items.len() == 1 && set.items[0].kind == "file" {
            return RenderLevel::Sig;
        }
        if set.items.len() > MAX_AUTO_OUTLINE_FILES
            && set.items.iter().all(|item| item.kind == "file")
        {
            return RenderLevel::Line;
        }
        let total_estimate: usize = set
            .items
            .iter()
            .map(|item| {
                if item.sym_id.is_some() || item.kind == "lines" {
                    let text_len = self.snippet_len(&item.path, item.line, item.end);
                    text_len + 80
                } else {
                    200
                }
            })
            .sum();
        if total_estimate <= room || set.items.len() <= 6 {
            RenderLevel::Body
        } else {
            RenderLevel::Sig
        }
    }

    fn append_line_rows(&mut self, set: &PrintedSet, room: usize, buf: &mut String) -> usize {
        let mut last_file = "";
        let mut last_owner = String::new();
        let mut shown = 0usize;
        for item in &set.items {
            let file_header = if item.path == last_file {
                String::new()
            } else {
                format!("{}\n", item.path)
            };
            let mut next_owner = item.owner.clone();
            let row = if let Some(sym_id) = &item.sym_id {
                let qual = self
                    .sym(sym_id)
                    .map_or(item.name.as_str(), |sym| sym.qual.as_str());
                let test_tag = if item.is_test { "  · test" } else { "" };
                let note_tag = item
                    .note
                    .as_deref()
                    .map_or(String::new(), |note| format!("  · {note}"));
                format!(
                    "{file_header}  {}-{}  {} {qual}{test_tag}{note_tag}\n",
                    item.line, item.end, item.kind
                )
            } else if item.kind == "file" {
                format!("{}  {} lines\n", item.path, item.end)
            } else {
                if next_owner.is_empty() && matches!(item.kind.as_str(), "line" | "lines") {
                    next_owner = self.enclosing_qual(&item.path, item.line);
                }
                let show_owner =
                    !next_owner.is_empty() && (!file_header.is_empty() || next_owner != last_owner);
                let owner_tag = if show_owner {
                    format!("   ‹{next_owner}›")
                } else {
                    String::new()
                };
                let preview = truncate_chars(&item.sig, 200);
                format!("{file_header}  {}  {preview}{owner_tag}\n", item.line)
            };
            last_file = &item.path;
            last_owner = next_owner;
            if buf.len() + row.len() > room && shown > 0 {
                break;
            }
            buf.push_str(&row);
            shown += 1;
        }
        shown
    }

    fn render_around(&mut self, item: &PrintedPlace, pad: usize) -> String {
        let sites: Vec<Site> = if item.sites.is_empty() {
            vec![Site {
                path: item.path.clone(),
                line: item.line,
            }]
        } else {
            item.sites
                .iter()
                .take(MAX_SITES_PER_PLACE)
                .cloned()
                .collect()
        };
        let mut out = String::new();
        for site in sites {
            let start = site.line.saturating_sub(pad).max(1);
            let span = if item.sites.is_empty() {
                item.end.saturating_sub(item.line)
            } else {
                0
            };
            let end = site.line + span + pad;
            let owner = self.enclosing_qual(&site.path, site.line);
            let _ = writeln!(out, "{}:{}  ‹{owner}›", site.path, site.line);
            let lines = self.local.lines(&site.path);
            let slice_start = start.saturating_sub(1).min(lines.len());
            let slice_end = end.min(lines.len());
            for (offset, text) in lines[slice_start..slice_end].iter().enumerate() {
                let _ = writeln!(out, "{}\t{text}", start + offset);
            }
        }
        out
    }

    fn render_sig(&mut self, item: &PrintedPlace, set_len: usize, fetch_edges: bool) -> String {
        let title = self.place_title(item);
        if item.kind == "file" && set_len <= MAX_AUTO_OUTLINE_FILES && item.sites.is_empty() {
            let outline = self.file_outline(&item.path);
            let body = if outline.is_empty() {
                "  (no declarations)".to_owned()
            } else {
                outline
            };
            return format!("{title}\n{body}\n");
        }
        if item.kind == "file" {
            return if item.sites.is_empty() {
                format!("{title}\n")
            } else {
                let sites = self.site_lines(&item.path, &item.sites, 2);
                format!("{title}\n{sites}\n")
            };
        }
        if let Some(sym_id) = &item.sym_id {
            let note = item
                .note
                .as_deref()
                .map_or(String::new(), |n| format!("  · {n}"));
            let edge_summary = if item.is_test
                || (set_len > MAX_SIG_EDGE_SUMMARIES && !self.cache.refs_to.contains_key(sym_id))
            {
                String::new()
            } else {
                let summary = self.edges_summary(sym_id, fetch_edges);
                if summary.is_empty() {
                    String::new()
                } else {
                    format!("  · {summary}")
                }
            };
            let detail = if item.sites.is_empty() {
                format!("    {}", collapse_whitespace(&item.sig, 220))
            } else {
                self.site_lines(&item.path, &item.sites, MAX_SITES_PER_PLACE)
            };
            return format!("{title}{note}{edge_summary}\n{detail}\n");
        }
        let snippet = self.place_snippet(item, NON_SYM_SIG_CHARS);
        format!("{title}\n{snippet}")
    }

    fn render_body(
        &mut self,
        item: &PrintedPlace,
        set_len: usize,
        requested_level: RenderLevel,
        max_chars: usize,
        fetch_edges: bool,
    ) -> String {
        let title = self.place_title(item);
        if item.kind == "file" && requested_level == RenderLevel::Auto {
            let outline = self.file_outline(&item.path);
            return format!("{title}\n{outline}\n");
        }
        let body = self.place_snippet(item, max_chars);
        let edge_tag = item.sym_id.as_deref().map_or(String::new(), |id| {
            let summary = self.edges_summary(id, fetch_edges);
            if summary.is_empty() {
                String::new()
            } else {
                format!("  · {summary}")
            }
        });
        let mut out = format!("{title}{edge_tag}\n{body}");
        if let Some(sym_id) = item.sym_id.as_deref()
            && set_len <= 6
        {
            out.push_str(&self.inline_consts(sym_id, &item.path, item.line, item.end));
            if fetch_edges && is_type_kind(&item.kind) {
                out.push_str(&self.attached_methods(sym_id, &item.path));
            }
        }
        out
    }

    fn place_title(&mut self, item: &PrintedPlace) -> String {
        if let Some(sym_id) = &item.sym_id {
            let qual = self
                .sym(sym_id)
                .map_or(item.name.as_str(), |sym| sym.qual.as_str());
            let test_tag = if item.is_test { "  · test" } else { "" };
            format!(
                "{}:{}-{}  {} {qual}{test_tag}",
                item.path, item.line, item.end, item.kind
            )
        } else if item.kind == "file" {
            format!("{} ({} lines)", item.path, item.end)
        } else if item.end > item.line {
            format!("{}:{}-{}", item.path, item.line, item.end)
        } else {
            format!("{}:{}", item.path, item.line)
        }
    }

    fn snippet_len(&mut self, path: &str, start: usize, end: usize) -> usize {
        let lines = self.local.lines(path);
        let from = start.saturating_sub(1).min(lines.len());
        let to = end.min(lines.len());
        lines[from..to].iter().map(|line| line.len() + 1).sum()
    }

    fn place_snippet(&mut self, item: &PrintedPlace, max_chars: usize) -> String {
        let local = self.body_snippet(&item.path, item.line, item.end, max_chars);
        if !local.is_empty() {
            return local;
        }
        let Some(inline) = item.inline_text.as_deref().filter(|t| !t.is_empty()) else {
            return String::new();
        };
        let mut out = String::new();
        for (idx, line) in inline.lines().enumerate() {
            let formatted = format!("{}\t{line}\n", item.line + idx);
            if out.len() + formatted.len() > max_chars && idx > 0 {
                out.push_str("…\n");
                break;
            }
            out.push_str(&formatted);
        }
        out
    }

    fn body_snippet(&mut self, path: &str, start: usize, end: usize, max_chars: usize) -> String {
        let lines = self.local.lines(path);
        let from = start.saturating_sub(1).min(lines.len());
        let to = end.min(lines.len());
        let slice = &lines[from..to];
        let indent = slice
            .iter()
            .filter(|line| !line.trim().is_empty())
            .map(|line| line.len() - line.trim_start().len())
            .min()
            .unwrap_or(0)
            .min(40);

        let mut out = String::new();
        let mut shown = 0usize;
        for (idx, line) in slice.iter().enumerate() {
            let dedented = if line.len() >= indent && line.is_char_boundary(indent) {
                &line[indent..]
            } else {
                line.trim_start()
            };
            let formatted = format!("{}\t{dedented}\n", start + idx);
            if out.len() + formatted.len() > max_chars && shown > 0 {
                break;
            }
            out.push_str(&formatted);
            shown += 1;
        }
        if shown < slice.len() {
            let _ = writeln!(
                out,
                "… {} more lines: find(\"{path}:{}-{end}\")",
                slice.len() - shown,
                start + shown
            );
        }
        out
    }

    fn site_lines(&mut self, owner_path: &str, sites: &[Site], limit: usize) -> String {
        let mut rows = Vec::new();
        for site in sites.iter().take(limit) {
            let line_text = self
                .local
                .lines(&site.path)
                .get(site.line.saturating_sub(1))
                .map_or("", String::as_str);
            let preview = truncate_chars(line_text.trim(), 160);
            let prefix = if site.path == owner_path {
                String::new()
            } else {
                format!("{}:", site.path)
            };
            rows.push(format!("    {prefix}{}  {preview}", site.line));
        }
        if sites.len() > limit {
            rows.push(format!("    … {} more sites", sites.len() - limit));
        }
        rows.join("\n")
    }

    fn file_outline(&mut self, path: &str) -> String {
        let Some(syms) = self.cache.by_file.get(path) else {
            self.missing.insert(LookupKey::ByFile(path.to_owned()));
            return String::new();
        };
        let mut rows = Vec::new();
        for sym in syms {
            if sym.kind == "field" || sym.kind == "term" || (sym.is_test && sym.parent_id.is_some())
            {
                continue;
            }
            let sig_text = if sym.sig.is_empty() {
                format!("{} {}", sym.kind, sym.name)
            } else {
                sym.sig.clone()
            };
            let collapsed = collapse_whitespace(&sig_text, 150);
            let owner = if sym.owner.is_empty() {
                String::new()
            } else {
                format!("   [{}]", sym.owner)
            };
            rows.push(format!(
                "  {:>5}-{:<5} {collapsed}{owner}",
                sym.line, sym.end
            ));
        }
        rows.join("\n")
    }

    fn enclosing_qual(&mut self, path: &str, line: usize) -> String {
        let Some(syms) = self.cache.by_file.get(path) else {
            if self.enclosing_outline_files.len() < MAX_ENCLOSING_OUTLINE_FILES
                || self.enclosing_outline_files.contains(path)
            {
                self.enclosing_outline_files.insert(path.to_owned());
                self.missing.insert(LookupKey::ByFile(path.to_owned()));
            }
            return String::new();
        };
        enclosing_symbol(syms, line).map_or_else(String::new, |sym| sym.qual.clone())
    }

    fn edges_summary(&mut self, sym_id: &str, fetch_missing: bool) -> String {
        let Some(sym) = self.sym(sym_id).cloned() else {
            return String::new();
        };
        if matches!(sym.kind.as_str(), "section" | "doc") {
            return String::new();
        }
        if is_callable_kind(&sym.kind) {
            self.callable_edges_summary(&sym, fetch_missing)
        } else {
            self.type_edges_summary(&sym, fetch_missing)
        }
    }

    fn callable_edges_summary(&mut self, sym: &Symbol, fetch_missing: bool) -> String {
        let mut targets = vec![sym.id.clone()];
        for impl_id in &sym.impl_ids {
            if let Some(trait_sym) = self.sym(impl_id)
                && is_callable_kind(&trait_sym.kind)
            {
                targets.push(trait_sym.id.clone());
            }
        }
        let mut callers = HashSet::new();
        let mut test_callers = HashSet::new();
        let mut non_import_refs = 0usize;
        let mut unresolved = 0usize;
        let mut all_track_unresolved = true;
        let mut saw_cached = false;
        for target_id in targets {
            if let Some(ans) = self.cache.callers.get(&target_id)
                && ans.supported
            {
                saw_cached = true;
                all_track_unresolved = false;
                unresolved += ans.unresolved;
                for hit in &ans.callers {
                    if hit.caller.id != sym.id && hit.caller.kind != "mod" {
                        if hit.caller.is_test {
                            test_callers.insert(hit.caller.id.clone());
                        }
                        callers.insert(hit.caller.id.clone());
                    }
                }
                continue;
            }
            let Some(inc) = self.cache.refs_to.get(&target_id) else {
                if fetch_missing {
                    self.missing.insert(LookupKey::RefsTo(target_id));
                }
                continue;
            };
            saw_cached = true;
            if !inc.tracks_unresolved {
                all_track_unresolved = false;
            }
            unresolved += inc.unresolved;
            for reference in &inc.refs {
                if reference.is_import {
                    continue;
                }
                non_import_refs += 1;
                let Some(from_id) = reference.from_id.as_deref() else {
                    continue;
                };
                if let Some(caller) = self.cached_outer_symbol(from_id) {
                    if caller.id != sym.id && caller.kind != "mod" {
                        if caller.is_test {
                            test_callers.insert(caller.id.clone());
                        }
                        callers.insert(caller.id.clone());
                    }
                } else if from_id != sym.id {
                    if is_test_symbol(&reference.path, from_id) {
                        test_callers.insert(from_id.to_owned());
                    }
                    callers.insert(from_id.to_owned());
                }
            }
        }
        if !saw_cached {
            return String::new();
        }
        let total = callers.len();
        let unresolved_suffix = format_unresolved(unresolved);
        if total == 0 {
            if non_import_refs > 0 {
                return format!("{non_import_refs} refs{unresolved_suffix}");
            }
            if !all_track_unresolved {
                return String::new();
            }
        }
        let in_tests = test_callers.len();
        let noun = if total == 1 { "caller" } else { "callers" };
        let test_suffix = if in_tests == 0 {
            String::new()
        } else if in_tests == total {
            ", all in tests".to_owned()
        } else {
            format!(" ({in_tests} in tests)")
        };
        format!("{total} {noun}{test_suffix}{unresolved_suffix}")
    }

    fn type_edges_summary(&mut self, sym: &Symbol, fetch_missing: bool) -> String {
        let impl_count = if sym.kind == "trait" || sym.kind == "interface" {
            if let Some(imps) = self.cache.implementors.get(&sym.id) {
                imps.len()
            } else {
                if fetch_missing {
                    self.missing.insert(LookupKey::Implementors(sym.id.clone()));
                }
                0
            }
        } else {
            0
        };
        let Some(inc) = self.cache.refs_to.get(&sym.id) else {
            if fetch_missing {
                self.missing.insert(LookupKey::RefsTo(sym.id.clone()));
            }
            return String::new();
        };
        let non_import: Vec<_> = inc.refs.iter().filter(|r| !r.is_import).collect();
        let all_count = non_import.len();
        let mut live_count = 0usize;
        for reference in non_import {
            let from = reference
                .from_id
                .as_deref()
                .and_then(|id| self.cached_outer_symbol(id));
            let in_test = from.map_or_else(
                || {
                    let from_id = reference.from_id.as_deref().unwrap_or("");
                    is_test_symbol(&reference.path, from_id)
                },
                |s| s.is_test,
            );
            let same_sym = from.is_some_and(|s| s.id == sym.id || s.owner == sym.name);
            if !in_test && !same_sym {
                live_count += 1;
            }
        }
        let impl_prefix = if impl_count > 0 {
            format!("{impl_count} impls, ")
        } else {
            String::new()
        };
        let test_only = if !sym.is_test && all_count > 0 && live_count == 0 {
            ", used only in tests"
        } else {
            ""
        };
        format!("{impl_prefix}{all_count} refs{test_only}")
    }

    /// Walk `parent_id` across already-cached symbols without requesting new
    /// server lookups during badge rendering.
    fn cached_outer_symbol(&self, id: &str) -> Option<&Symbol> {
        let mut cur = self.cache.symbols.get(id)?;
        for _ in 0..16 {
            if !matches!(cur.kind.as_str(), "field" | "term") {
                break;
            }
            let Some(parent_id) = cur.parent_id.as_deref() else {
                break;
            };
            let Some(parent) = self.cache.symbols.get(parent_id) else {
                break;
            };
            cur = parent;
        }
        Some(cur)
    }

    fn inline_consts(&mut self, sym_id: &str, path: &str, start: usize, end: usize) -> String {
        let Some(refs) = self.cache.refs_from.get(sym_id).cloned() else {
            return String::new();
        };
        let mut seen = HashSet::new();
        let mut out = String::new();
        for reference in refs {
            if seen.len() >= MAX_INLINE_CONSTS || !seen.insert(reference.sym_id.clone()) {
                continue;
            }
            let Some(target) = self.sym(&reference.sym_id).cloned() else {
                continue;
            };
            let is_const = matches!(target.kind.as_str(), "const" | "static");
            let short = target.end.saturating_sub(target.line) < MAX_INLINE_CONST_LINES;
            let outside = target.path != path || target.line < start || target.line > end;
            if !is_const || !short || !outside {
                continue;
            }
            let lines = self.local.lines(&target.path);
            let from = target.line.saturating_sub(1).min(lines.len());
            let to = target.end.min(lines.len());
            let body: Vec<&str> = lines[from..to]
                .iter()
                .map(String::as_str)
                .filter(|line| !is_doc_or_attr_line(line.trim_start()))
                .collect();
            let collapsed = collapse_whitespace(&body.join(" "), 200);
            if !collapsed.is_empty() && collapsed.len() < 200 {
                let _ = writeln!(out, "  where {collapsed}   {}:{}", target.path, target.line);
            }
        }
        out
    }

    fn attached_methods(&mut self, sym_id: &str, owner_path: &str) -> String {
        let Some(members) = self.cache.type_members.get(sym_id) else {
            self.missing
                .insert(LookupKey::TypeMembers(sym_id.to_owned()));
            return String::new();
        };
        let methods: Vec<&Symbol> = members
            .iter()
            .filter(|sym| is_callable_kind(&sym.kind))
            .collect();
        if methods.is_empty() {
            return String::new();
        }
        let preview: Vec<String> = methods
            .iter()
            .take(MAX_METHODS_PREVIEW)
            .map(|sym| {
                if sym.path == owner_path {
                    format!("{}:{}", sym.name, sym.line)
                } else {
                    format!("{}:{}:{}", sym.name, sym.path, sym.line)
                }
            })
            .collect();
        let tail = if methods.len() > MAX_METHODS_PREVIEW {
            format!(" … {} in all", methods.len())
        } else {
            String::new()
        };
        format!("  methods: {}{tail}\n", preview.join(", "))
    }
}

fn format_header(set: &PrintedSet, miss_prefix: &str) -> String {
    let count = set.total_count.unwrap_or(set.items.len());
    let tests = set
        .test_count
        .unwrap_or_else(|| set.items.iter().filter(|item| item.is_test).count());
    let completeness = if !set.exact {
        " by meaning, best first; not exhaustive"
    } else if set.part || set.unresolved > 0 {
        ""
    } else {
        " (complete)"
    };
    let unresolved = format_unresolved(set.unresolved);
    let test_note = if tests > 0 && tests < count {
        format!(", {tests} in tests")
    } else if tests == count && count > 0 {
        ", all in tests".to_owned()
    } else {
        String::new()
    };
    format!(
        "{miss_prefix}## {} — {count}{completeness}{unresolved}{test_note}\n",
        set.how
    )
}

fn format_unresolved(unresolved: usize) -> String {
    if unresolved == 0 {
        String::new()
    } else if unresolved == 1 {
        ", plus 1 unresolved use of that name".to_owned()
    } else {
        format!(", plus {unresolved} unresolved uses of that name")
    }
}

fn is_relation_label(how: &str) -> bool {
    [
        "callers",
        "calls made",
        "references",
        "chain",
        "implementations",
        "files that",
        "tests that",
    ]
    .iter()
    .any(|needle| how.contains(needle))
}

fn collapse_whitespace(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, max_chars)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    text.chars().take(max_chars).collect()
}
