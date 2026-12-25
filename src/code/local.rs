//! Working-tree access for the `code` engine: file listing, confined line
//! reading, streaming regex search with zero-copy scan views, glob matching,
//! and memoized `git diff` queries.
//!
//! Every Git call passes `--no-optional-locks` so a read-only query never
//! writes to `.git/` and never retriggers the filesystem watcher.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use cap_std::fs::Dir;
use ignore::WalkBuilder;
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};

use super::model::CODE_MEMORY_LIMIT_BYTES;

/// How many lines to scan between deadline checks inside `scan_file_regex`.
const DEADLINE_CHECK_LINE_STRIDE: usize = 1_024;

/// Failure returned by a bounded local working-tree operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LocalError {
    /// Invalid regular expression syntax.
    Syntax(String),
    /// The cumulative local cache reached [`CODE_MEMORY_LIMIT_BYTES`].
    OutOfMemory,
    /// The pass wall-clock deadline expired while scanning the working tree.
    TimedOut,
}

/// One line hit produced by a local regex search.
#[derive(Debug, Clone)]
pub(crate) struct RegexHit {
    /// Checkout-relative path with `/` separators.
    pub(crate) path: String,
    /// 1-based line number.
    pub(crate) line: usize,
    /// Trimmed line text.
    pub(crate) text: String,
}

/// Zero-copy view over a cached base regex scan.
///
/// Filtering (`.in(...)`, `.not(...)`) and slicing (`.first(n)`) store index
/// lists into the shared base `Arc<Vec<RegexHit>>` instead of cloning path and
/// line strings on every chained call.
#[derive(Debug, Clone)]
pub(crate) struct ScanView {
    base: Arc<Vec<RegexHit>>,
    indices: Option<Vec<u32>>,
}

impl ScanView {
    /// Build a view covering all hits in `base`.
    pub(crate) fn from_base(base: Arc<Vec<RegexHit>>) -> Self {
        Self {
            base,
            indices: None,
        }
    }

    /// Number of visible hits in this view.
    pub(crate) fn len(&self) -> usize {
        self.indices.as_ref().map_or(self.base.len(), Vec::len)
    }

    /// Access the `pos`-th visible hit in O(1).
    pub(crate) fn get(&self, pos: usize) -> Option<&RegexHit> {
        match &self.indices {
            Some(ids) => ids.get(pos).and_then(|&idx| self.base.get(idx as usize)),
            None => self.base.get(pos),
        }
    }

    /// Iterate visible hits in order without cloning.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &RegexHit> {
        let len = self.len();
        (0..len).filter_map(|pos| self.get(pos))
    }

    /// Approximate heap bytes owned by this view's index buffer (excluding the
    /// shared base `Arc`).
    pub(crate) fn index_bytes(&self) -> usize {
        self.indices
            .as_ref()
            .map_or(0, |ids| ids.len() * std::mem::size_of::<u32>())
    }

    /// Return the pointer identity of the underlying base scan, so callers can
    /// account for each distinct base scan once.
    pub(crate) fn base_ptr(&self) -> usize {
        Arc::as_ptr(&self.base) as usize
    }

    /// Approximate heap bytes of the underlying base scan.
    pub(crate) fn base_bytes(&self) -> usize {
        self.base
            .iter()
            .map(|h| std::mem::size_of::<RegexHit>() + h.path.len() + h.text.len())
            .sum()
    }

    /// Return a new view containing at most the first `limit` hits.
    pub(crate) fn slice(&self, limit: usize) -> Self {
        let take = limit.min(self.len());
        let indices = match &self.indices {
            Some(ids) => ids[..take].to_vec(),
            None => (0..take)
                .map(|i| u32::try_from(i).unwrap_or(u32::MAX))
                .collect(),
        };
        Self {
            base: Arc::clone(&self.base),
            indices: Some(indices),
        }
    }
}

/// One path filter pushed down from JS `.in(...)` / `.not(...)` to Rust.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ScanFilter {
    /// String path, glob pattern, or `"tests"` selector.
    String { value: String },
    /// Regular expression tested against the hit's checkout-relative path.
    Regex { pattern: String, flags: String },
}

/// One changed line range parsed from `git diff -U0`.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct DiffHunk {
    /// Checkout-relative path with `/` separators.
    pub(crate) path: String,
    /// First 1-based changed line in the new file.
    pub(crate) start: usize,
    /// Last 1-based changed line in the new file (inclusive).
    pub(crate) end: usize,
}

/// Per-call view of the local checkout working tree.
#[derive(Debug)]
pub(crate) struct LocalTree {
    root: PathBuf,
    /// Capability directory enforcing OS-level confinement inside `root`, so
    /// tracked symlinks cannot escape the checkout.
    dir: Option<Dir>,
    files: Vec<String>,
    file_set: HashSet<String>,
    lines: HashMap<String, Vec<String>>,
    regex_cache: HashMap<(String, String), Arc<Vec<RegexHit>>>,
    git_cache: HashMap<String, Result<Vec<DiffHunk>, String>>,
    cache_bytes: usize,
}

impl LocalTree {
    /// Open the working tree at `root` and discover its searchable files.
    pub(crate) fn open(root: PathBuf) -> Self {
        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).ok();
        let files = if dir.is_some() {
            list_tree_files(&root)
        } else {
            Vec::new()
        };
        let file_set = files.iter().cloned().collect();
        Self {
            root,
            dir,
            files,
            file_set,
            lines: HashMap::new(),
            regex_cache: HashMap::new(),
            git_cache: HashMap::new(),
            cache_bytes: 0,
        }
    }

    /// Checkout-relative file paths with `/` separators.
    pub(crate) fn files(&self) -> &[String] {
        &self.files
    }

    /// Approximate heap bytes currently retained by cached lines and regex
    /// scans in this working-tree view.
    pub(crate) const fn cache_bytes(&self) -> usize {
        self.cache_bytes
    }

    /// Return the lines of `rel_path`, reading and caching on first access.
    ///
    /// Reads are strictly confined to paths in the checkout's file list and
    /// opened through `cap_std::fs::Dir`, blocking absolute paths, `..`, and
    /// symlinks that escape the checkout root.
    pub(crate) fn lines(&mut self, rel_path: &str) -> &[String] {
        if !self.file_set.contains(rel_path) {
            return &[];
        }
        if !self.lines.contains_key(rel_path) {
            let remaining = CODE_MEMORY_LIMIT_BYTES.saturating_sub(self.cache_bytes);
            let loaded = self
                .dir
                .as_ref()
                .map_or_else(Vec::new, |dir| read_file_lines(dir, rel_path, remaining));
            let added = lines_heap_bytes(&loaded);
            self.cache_bytes = self.cache_bytes.saturating_add(added);
            self.lines.insert(rel_path.to_owned(), loaded);
        }
        self.lines.get(rel_path).map_or(&[], Vec::as_slice)
    }

    /// Return whether `path` matches `pattern` using `glob::Pattern`.
    pub(crate) fn glob_match(pattern: &str, path: &str) -> bool {
        let clean = normalize_filter_path(pattern);
        glob::Pattern::new(&clean).is_ok_and(|pat| pat.matches(path))
    }

    /// Stream every working-tree text file for lines matching a JS-style regex.
    ///
    /// Binary files (detected via NUL bytes) and symlinks outside the checkout
    /// are skipped without loading the file into memory. Respects `deadline`
    /// and [`CODE_MEMORY_LIMIT_BYTES`], and shares cached hits via `Arc` across
    /// replay rounds.
    pub(crate) fn regex_search(
        &mut self,
        pattern: &str,
        flags: &str,
        deadline: Instant,
        cancelled: &AtomicBool,
    ) -> Result<Arc<Vec<RegexHit>>, LocalError> {
        let key = (pattern.to_owned(), flags.to_owned());
        if let Some(cached) = self.regex_cache.get(&key) {
            return Ok(Arc::clone(cached));
        }

        let re = build_js_regex(pattern, flags).map_err(LocalError::Syntax)?;
        let Some(dir) = self.dir.as_ref() else {
            let shared = Arc::new(Vec::new());
            self.regex_cache.insert(key, Arc::clone(&shared));
            return Ok(shared);
        };

        let mut hits = Vec::new();
        let mut hit_bytes = 0usize;
        let max_hit_bytes = CODE_MEMORY_LIMIT_BYTES.saturating_sub(self.cache_bytes);
        let mut line_buf = Vec::new();

        for file in &self.files {
            if Instant::now() >= deadline || cancelled.load(Ordering::Relaxed) {
                return Err(LocalError::TimedOut);
            }
            if let Some(cached_lines) = self.lines.get(file) {
                for (index, line) in cached_lines.iter().enumerate() {
                    if index.is_multiple_of(DEADLINE_CHECK_LINE_STRIDE)
                        && (Instant::now() >= deadline || cancelled.load(Ordering::Relaxed))
                    {
                        return Err(LocalError::TimedOut);
                    }
                    if re.is_match(line) {
                        let text = line.trim().to_owned();
                        hit_bytes = hit_bytes.saturating_add(
                            std::mem::size_of::<RegexHit>() + file.len() + text.len(),
                        );
                        if hit_bytes > max_hit_bytes {
                            return Err(LocalError::OutOfMemory);
                        }
                        hits.push(RegexHit {
                            path: file.clone(),
                            line: index + 1,
                            text,
                        });
                    }
                }
                continue;
            }
            scan_file_regex(
                dir,
                file,
                &re,
                deadline,
                cancelled,
                max_hit_bytes,
                &mut hit_bytes,
                &mut line_buf,
                &mut hits,
            )?;
        }

        self.cache_bytes = self.cache_bytes.saturating_add(hit_bytes);
        let shared = Arc::new(hits);
        self.regex_cache.insert(key, Arc::clone(&shared));
        Ok(shared)
    }

    /// Return hunks changed since Git revision `rev`, memoized per revision
    /// for deterministic replay and zero duplicate `git` spawns.
    pub(crate) fn git_changed(&mut self, rev: &str) -> Result<Vec<DiffHunk>, String> {
        let clean = rev.trim();
        if clean.is_empty()
            || clean.starts_with('-')
            || clean.contains('\0')
            || clean.chars().any(char::is_whitespace)
        {
            return Err(format!("invalid git revision `{rev}`"));
        }
        if let Some(cached) = self.git_cache.get(clean) {
            return cached.clone();
        }
        let result = run_git_diff(&self.root, clean);
        self.git_cache.insert(clean.to_owned(), result.clone());
        result
    }
}

fn lines_heap_bytes(lines: &[String]) -> usize {
    lines
        .iter()
        .map(|line| std::mem::size_of::<String>() + line.len())
        .sum()
}

fn run_git_diff(root: &Path, rev: &str) -> Result<Vec<DiffHunk>, String> {
    let output = crate::codebase::git_std_command(root)
        .args(["diff", "-U0", rev, "--"])
        .output()
        .map_err(|error| format!("failed to run git diff: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git diff {rev} failed: {}", stderr.trim()));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(parse_unified_diff(&text))
}

/// Normalize a user-supplied path or prefix filter: trim whitespace, replace
/// backslashes with `/`, drop repeated leading `./`, leading/trailing `/`, and
/// treat bare `.` as empty.
pub(crate) fn normalize_filter_path(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_owned();
    }
    let trimmed = s.trim_matches('/');
    if trimmed == "." {
        String::new()
    } else {
        trimmed.to_owned()
    }
}

/// Match test, benchmark, and example paths across Rust, C#, TypeScript,
/// JavaScript, Go, Java, and Python. Exposed to `prelude.js` via `__host.isTestPath`.
pub(crate) fn is_test_path(path: &str) -> bool {
    let mut segments = path.split('/').peekable();
    while let Some(segment) = segments.next() {
        let is_file = segments.peek().is_none();
        if matches!(
            segment,
            "test" | "tests" | "benches" | "examples" | "__tests__"
        ) || segment.starts_with("test_")
        {
            return true;
        }
        if !is_file {
            if Path::new(segment).extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("tests") || ext.eq_ignore_ascii_case("test")
            }) {
                return true;
            }
            continue;
        }
        if let Some((stem, ext)) = segment.rsplit_once('.')
            && !ext.is_empty()
        {
            if matches!(stem, "test" | "tests" | "benches" | "examples")
                || stem.ends_with("_test")
                || Path::new(stem).extension().is_some_and(|sub| {
                    sub.eq_ignore_ascii_case("test") || sub.eq_ignore_ascii_case("spec")
                })
            {
                return true;
            }
            if stem.len() > 4 && (stem.ends_with("Tests") || stem.ends_with("Test")) {
                return true;
            }
        }
    }
    false
}

/// Return `true` when `path` is a test file or when `qualified` contains an
/// inline `test` or `tests` module segment before the leaf symbol name (such as
/// a Rust `#[cfg(test)] mod tests` block inside a production source file).
pub(crate) fn is_test_symbol(path: &str, qualified: &str) -> bool {
    if is_test_path(path) {
        return true;
    }
    let Some((head, _leaf)) = qualified.rsplit_once([':', '.', '/']) else {
        return false;
    };
    head.split([':', '.', '/'])
        .any(|segment| matches!(segment, "tests" | "test"))
}

/// Filter `view` in Rust using JS `.in(...)` / `.not(...)` path matchers,
/// returning a zero-copy index view over the same base `Arc`.
pub(crate) fn filter_scan(
    view: &ScanView,
    specs: &[ScanFilter],
    keep_matching: bool,
) -> Result<ScanView, String> {
    enum Compiled {
        Tests,
        Glob(String),
        Segment { clean: String, wrapped: String },
        Regex(regex::Regex),
    }

    let mut matchers = Vec::with_capacity(specs.len());
    for spec in specs {
        match spec {
            ScanFilter::String { value } => {
                let clean = normalize_filter_path(value);
                if matches!(clean.as_str(), "test" | "tests") {
                    matchers.push(Compiled::Tests);
                } else if clean.contains(['*', '?', '{']) {
                    matchers.push(Compiled::Glob(clean));
                } else if !clean.is_empty() {
                    let wrapped = format!("/{clean}/");
                    matchers.push(Compiled::Segment { clean, wrapped });
                }
            }
            ScanFilter::Regex { pattern, flags } => {
                matchers.push(Compiled::Regex(build_js_regex(pattern, flags)?));
            }
        }
    }

    let mut indices = Vec::new();
    let len = view.len();
    for pos in 0..len {
        let base_idx = match &view.indices {
            Some(ids) => ids[pos],
            None => u32::try_from(pos).unwrap_or(u32::MAX),
        };
        let Some(hit) = view.base.get(base_idx as usize) else {
            continue;
        };
        let matched = matchers.iter().any(|m| match m {
            Compiled::Tests => is_test_path(&hit.path),
            Compiled::Glob(pat) => LocalTree::glob_match(pat, &hit.path),
            Compiled::Segment { clean, wrapped } => {
                hit.path == *clean
                    || hit
                        .path
                        .strip_prefix(clean.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
                    || hit
                        .path
                        .strip_suffix(clean.as_str())
                        .is_some_and(|rest| rest.ends_with('/'))
                    || hit.path.contains(wrapped.as_str())
            }
            Compiled::Regex(re) => re.is_match(&hit.path),
        });
        if matched == keep_matching {
            indices.push(base_idx);
        }
    }
    Ok(ScanView {
        base: Arc::clone(&view.base),
        indices: Some(indices),
    })
}

fn build_js_regex(pattern: &str, flags: &str) -> Result<regex::Regex, String> {
    let mut builder = RegexBuilder::new(pattern);
    builder.case_insensitive(flags.contains('i'));
    builder.multi_line(flags.contains('m'));
    builder.dot_matches_new_line(flags.contains('s'));
    builder
        .build()
        .map_err(|error| format!("invalid regex `{pattern}`: {error}"))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Streaming regex scan passes reusable buffers and bounds without heap-allocating a wrapper per file"
)]
fn scan_file_regex(
    dir: &Dir,
    rel_path: &str,
    re: &regex::Regex,
    deadline: Instant,
    cancelled: &AtomicBool,
    max_hit_bytes: usize,
    hit_bytes: &mut usize,
    line_buf: &mut Vec<u8>,
    hits: &mut Vec<RegexHit>,
) -> Result<(), LocalError> {
    let Ok(file) = dir.open(rel_path) else {
        return Ok(());
    };
    if !file.metadata().is_ok_and(|meta| meta.is_file()) {
        return Ok(());
    }
    let mut reader = BufReader::new(file);
    let Ok(head) = reader.fill_buf() else {
        return Ok(());
    };
    if head.is_empty() || head.contains(&0) {
        return Ok(());
    }

    let start_len = hits.len();
    let start_bytes = *hit_bytes;
    let mut line_no = 0usize;
    loop {
        if line_no.is_multiple_of(DEADLINE_CHECK_LINE_STRIDE)
            && (Instant::now() >= deadline || cancelled.load(Ordering::Relaxed))
        {
            hits.truncate(start_len);
            *hit_bytes = start_bytes;
            return Err(LocalError::TimedOut);
        }
        line_buf.clear();
        let Ok(read) = reader.read_until(b'\n', line_buf) else {
            hits.truncate(start_len);
            *hit_bytes = start_bytes;
            return Ok(());
        };
        if read == 0 {
            break;
        }
        if line_buf.contains(&0) {
            hits.truncate(start_len);
            *hit_bytes = start_bytes;
            return Ok(());
        }
        line_no += 1;
        if line_buf.ends_with(b"\n") {
            line_buf.pop();
            if line_buf.ends_with(b"\r") {
                line_buf.pop();
            }
        }
        let text = String::from_utf8_lossy(line_buf);
        if re.is_match(&text) {
            let trimmed = text.trim().to_owned();
            *hit_bytes = hit_bytes
                .saturating_add(std::mem::size_of::<RegexHit>() + rel_path.len() + trimmed.len());
            if *hit_bytes > max_hit_bytes {
                hits.truncate(start_len);
                *hit_bytes = start_bytes;
                return Err(LocalError::OutOfMemory);
            }
            hits.push(RegexHit {
                path: rel_path.to_owned(),
                line: line_no,
                text: trimmed,
            });
        }
    }
    Ok(())
}

/// Read lines from `rel_path` inside `dir`, returning an empty vector for
/// unreadable, oversized, symlink-escaping, or binary files.
fn read_file_lines(dir: &Dir, rel_path: &str, max_bytes: usize) -> Vec<String> {
    if max_bytes == 0 {
        return Vec::new();
    }
    let Ok(file) = dir.open(rel_path) else {
        return Vec::new();
    };
    let Ok(meta) = file.metadata() else {
        return Vec::new();
    };
    if !meta.is_file() || meta.len() > max_bytes as u64 {
        return Vec::new();
    }
    let mut reader = BufReader::new(file);
    let Ok(head) = reader.fill_buf() else {
        return Vec::new();
    };
    if head.is_empty() || head.contains(&0) {
        return Vec::new();
    }
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    if reader
        .take(max_bytes as u64)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return Vec::new();
    }
    if bytes.contains(&0) {
        return Vec::new();
    }
    String::from_utf8_lossy(&bytes)
        .lines()
        .map(ToOwned::to_owned)
        .collect()
}

/// List files of `root` using Git when available, or ignore-aware directory
/// walking for non-Git folders.
fn list_tree_files(root: &Path) -> Vec<String> {
    if let Some(git_files) = git_ls_files(root) {
        return git_files;
    }
    let mut out = Vec::new();
    let mut builder = WalkBuilder::new(root);
    builder.hidden(false).require_git(false);
    builder.add_custom_ignore_filename(crate::sync::walker::IGNORE_FILE);
    for entry in builder.build().flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if let Ok(rel) = path.strip_prefix(root) {
            let norm = normalize_rel(rel);
            if !norm.starts_with(".git/") {
                out.push(norm);
            }
        }
    }
    out.sort();
    out
}

/// Ask Git for tracked + non-ignored untracked files without locking `.git/`.
fn git_ls_files(root: &Path) -> Option<Vec<String>> {
    let output = crate::codebase::git_std_command(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let mut files = Vec::new();
    for raw in output.stdout.split(|&byte| byte == 0) {
        if raw.is_empty() {
            continue;
        }
        if let Ok(rel) = std::str::from_utf8(raw) {
            let norm = rel.replace('\\', "/");
            if !norm.ends_with('/') && root.join(&norm).is_file() {
                files.push(norm);
            }
        }
    }
    files.sort();
    files.dedup();
    Some(files)
}

fn normalize_rel(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Parse `git diff -U0` hunks into `(path, start, end)` records.
fn parse_unified_diff(diff: &str) -> Vec<DiffHunk> {
    let mut out = Vec::new();
    let mut current_file = String::new();
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("+++ b/") {
            rest.clone_into(&mut current_file);
            continue;
        }
        if line.starts_with("+++ /dev/null") {
            current_file.clear();
            continue;
        }
        if current_file.is_empty() || !line.starts_with("@@ ") {
            continue;
        }
        if let Some((start, count)) = parse_hunk_new_range(line) {
            let start_line = start.max(1);
            let end_line = start_line + count.saturating_sub(1);
            out.push(DiffHunk {
                path: current_file.clone(),
                start: start_line,
                end: end_line,
            });
        }
    }
    out
}

fn parse_hunk_new_range(header: &str) -> Option<(usize, usize)> {
    let plus = header
        .split_whitespace()
        .find(|part| part.starts_with('+'))?;
    let body = plus.strip_prefix('+')?;
    match body.split_once(',') {
        Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
        None => Some((body.parse().ok()?, 1)),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    use super::{LocalError, LocalTree, is_test_path, parse_unified_diff};

    #[test]
    fn unified_diff_parser_extracts_file_and_line_spans() {
        let diff = "\
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -10,0 +11,3 @@
+one
+two
+three
@@ -40 +43 @@
-old
+new
";
        let hunks = parse_unified_diff(diff);
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0].path, "src/a.rs");
        assert_eq!((hunks[0].start, hunks[0].end), (11, 13));
        assert_eq!((hunks[1].start, hunks[1].end), (43, 43));
    }

    #[test]
    fn test_path_matches_prelude_conventions() {
        for (path, expected) in [
            ("tests/integration.rs", true),
            ("src/mcp/tests.rs", true),
            ("src/benches/perf.rs", true),
            ("examples/demo.rs", true),
            ("src/test_helper.rs", true),
            ("src/foo_test.rs", true),
            ("pkg/client_test.go", true),
            ("py/auth_test.py", true),
            ("src/Semctx.Tests/Budget.cs", true),
            ("src/GrepCapsTests.cs", true),
            ("src/Semctx.Portal/e2e/showcase.spec.ts", true),
            ("src/app/__tests__/App.tsx", true),
            ("src/app/Button.test.tsx", true),
            ("src/testing.rs", false),
            ("src/attest.rs", false),
            ("src/lib.rs", false),
        ] {
            assert_eq!(is_test_path(path), expected, "{path}");
        }
    }

    #[test]
    fn is_test_symbol_detects_inline_test_modules_and_test_paths() {
        for (path, qualified, expected) in [
            (
                "src/commands/install.rs",
                "semctl::commands::install::tests::FakeHost",
                true,
            ),
            ("src/lib.rs", "crate::test::helper", true),
            ("src/lib.rs", "crate::tests::nested::fixture", true),
            ("src/lib.rs", "crate::my_tests::real_fn", false),
            ("src/lib.rs", "crate::test", false),
            ("src/lib.rs", "crate::real_fn", false),
            ("tests/integration.rs", "integration::run", true),
        ] {
            assert_eq!(
                super::is_test_symbol(path, qualified),
                expected,
                "{path} / {qualified}"
            );
        }
    }

    #[test]
    fn lines_confines_reads_to_working_tree_and_git_rejects_flags() {
        let temp = tempfile::tempdir().expect("tempdir");
        std::fs::write(temp.path().join("ok.txt"), "hello\n").expect("write ok.txt");
        let mut tree = LocalTree::open(temp.path().to_path_buf());
        assert_eq!(tree.lines("ok.txt"), &["hello".to_owned()]);
        assert_eq!(tree.lines("/etc/hosts"), &[] as &[String]);
        assert_eq!(tree.lines("../Cargo.toml"), &[] as &[String]);
        assert!(tree.git_changed("--output=/tmp/x").is_err());
        assert!(tree.git_changed("HEAD --stat").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_escaping_checkout_cannot_be_read_or_scanned() {
        let outer = tempfile::tempdir().expect("outer tempdir");
        let secret = outer.path().join("secret.txt");
        std::fs::write(&secret, "TOP_SECRET_VALUE\n").expect("write secret");

        let checkout = outer.path().join("repo");
        std::fs::create_dir(&checkout).expect("mkdir repo");
        std::os::unix::fs::symlink(&secret, checkout.join("leak.txt")).expect("symlink");

        let mut tree = LocalTree::open(checkout);
        // Even if the path is forced into the file set (as `git ls-files` does
        // for tracked symlinks), `cap_std::fs::Dir` must refuse to follow it.
        tree.files.push("leak.txt".to_owned());
        tree.file_set.insert("leak.txt".to_owned());

        assert_eq!(tree.lines("leak.txt"), &[] as &[String]);
        let cancelled = AtomicBool::new(false);
        let hits = tree
            .regex_search(
                "TOP_SECRET",
                "",
                Instant::now() + Duration::from_secs(2),
                &cancelled,
            )
            .expect("regex search completes");
        assert!(hits.is_empty(), "escaped symlink must yield no regex hits");
    }

    #[test]
    fn expired_deadline_aborts_regex_search() {
        let temp = tempfile::tempdir().expect("tempdir");
        std::fs::write(temp.path().join("a.txt"), "needle\n").expect("write a.txt");
        let mut tree = LocalTree::open(temp.path().to_path_buf());
        let past = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        let not_cancelled = AtomicBool::new(false);
        assert_eq!(
            tree.regex_search("needle", "", past, &not_cancelled)
                .unwrap_err(),
            LocalError::TimedOut
        );
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            tree.regex_search(
                "needle",
                "",
                Instant::now() + Duration::from_secs(10),
                &cancelled
            )
            .unwrap_err(),
            LocalError::TimedOut
        );
    }
}
