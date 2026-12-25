//! Embedded JavaScript and TypeScript execution using `rquickjs` from
//! `kyle-elliott/dquickts` (`feat/windows-msvc`).
//!
//! Each pass creates a fresh `Runtime` with hard memory, stack, and wall-clock
//! interrupt limits, installs the private host bridge inside `prelude.js`'s
//! closure (never exposing `__host` on `globalThis`), evaluates user code with
//! native TypeScript type erasure enabled, and frees the runtime
//! deterministically on drop.

mod bridge;
mod plan;

use std::cell::RefCell;
use std::collections::{BTreeSet, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rquickjs::context::{EvalOptions, intrinsic};
use rquickjs::function::Opt;
use rquickjs::{
    Array, Context, Ctx, Error as JsError, Exception, Function, Object, Runtime, Value,
};
use serde::Serialize;

use super::kinds::expand_canonical_kinds;
use super::local::{
    LocalError, LocalTree, RegexHit, ScanFilter, ScanView, filter_scan, is_test_path,
};
use super::model::{
    CODE_MEMORY_LIMIT_BYTES, CodeRequest, GraphCache, LookupKey, PrintedItem, PrintedPlace,
    PrintedSet, PrintedValue, Site,
};

/// Embedded fluent DSL prelude defining `Places`, `find`, `changed`, `print`,
/// and `__print` inside a closure that hides `__host` from user scripts.
const PRELUDE: &str = include_str!("prelude.js");

/// Per-pass C/JS call stack limit enforced by `QuickJS` across parsing,
/// recursion, `JSON.stringify`, and `libregexp` (512 KiB).
const JS_MAX_STACK_BYTES: usize = 512 * 1024;

/// Maximum wall-clock duration for one synchronous JS pass before `QuickJS`'s
/// interrupt handler aborts execution cleanly (including regex backtracking
/// and native `Array.prototype.*` loops).
const JS_PASS_TIMEOUT: Duration = Duration::from_secs(3);

/// Result of one synchronous JS pass against the current [`GraphCache`].
#[derive(Debug)]
pub(crate) struct PassOutput {
    /// Printed items in evaluation order.
    pub(crate) printed: Vec<PrintedItem>,
    /// Auxiliary notes (such as reversed call-chain notices).
    pub(crate) notes: Vec<String>,
    /// Runtime or syntax error text, if evaluation threw an exception.
    pub(crate) failure: Option<String>,
    /// Whether `failure` was a JS/TS `SyntaxError` (eligible for bare-query fallback).
    pub(crate) syntax_error: bool,
    /// Graph and semantic lookups that missed the cache during this pass.
    pub(crate) missing: BTreeSet<LookupKey>,
}

/// Mutable host state shared by bridge closures for the lifetime of one pass.
struct RunState {
    budget_chars: usize,
    printed_chars: usize,
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
    cache: GraphCache,
    local: LocalTree,
    regex_scans: Vec<ScanView>,
    tracked_bases: HashSet<usize>,
    scan_bytes: usize,
    missing: BTreeSet<LookupKey>,
    printed: Vec<PrintedItem>,
    notes: Vec<String>,
}

impl RunState {
    fn register_scan(&mut self, view: ScanView) -> Result<(usize, usize), String> {
        let mut added = view.index_bytes();
        let base_ptr = view.base_ptr();
        if self.tracked_bases.insert(base_ptr) {
            added = added.saturating_add(view.base_bytes());
        }
        let next_bytes = self.scan_bytes.saturating_add(added);
        let total_rust_bytes = next_bytes.saturating_add(self.local.cache_bytes());
        if total_rust_bytes > CODE_MEMORY_LIMIT_BYTES {
            return Err("out of memory".to_owned());
        }
        self.scan_bytes = next_bytes;
        let len = view.len();
        let id = self.regex_scans.len();
        self.regex_scans.push(view);
        Ok((id, len))
    }
}

/// Run one synchronous JS/TS pass of `rewritten_js`, returning both the pass
/// output and ownership of `cache` and `local` for subsequent replay rounds.
pub(crate) fn run_pass(
    rewritten_js: &str,
    budget_tokens: u32,
    call_now_ms: u64,
    remaining_exec: Duration,
    cancelled: &Arc<AtomicBool>,
    cache: GraphCache,
    local: LocalTree,
) -> (PassOutput, GraphCache, LocalTree) {
    let pass_timeout = JS_PASS_TIMEOUT.min(remaining_exec);
    let deadline = Instant::now() + pass_timeout;
    let budget_chars = CodeRequest::budget_chars(budget_tokens);
    let state = Rc::new(RefCell::new(RunState {
        budget_chars,
        printed_chars: 0,
        deadline,
        cancelled: Arc::clone(cancelled),
        cache,
        local,
        regex_scans: Vec::new(),
        tracked_bases: HashSet::new(),
        scan_bytes: 0,
        missing: BTreeSet::new(),
        printed: Vec::new(),
        notes: Vec::new(),
    }));

    let (failure, syntax_error) =
        match eval_in_quickjs(rewritten_js, call_now_ms, deadline, cancelled, &state) {
            Ok(()) => (None, false),
            Err((message, is_syntax)) => (Some(message), is_syntax),
        };

    let owned = Rc::try_unwrap(state)
        .unwrap_or_else(|_| panic!("QuickJS Runtime dropped before extracting RunState"))
        .into_inner();
    let output = PassOutput {
        printed: owned.printed,
        notes: owned.notes,
        failure,
        syntax_error,
        missing: owned.missing,
    };
    (output, owned.cache, owned.local)
}

fn eval_in_quickjs(
    rewritten_js: &str,
    call_now_ms: u64,
    deadline: Instant,
    cancelled: &Arc<AtomicBool>,
    state: &Rc<RefCell<RunState>>,
) -> Result<(), (String, bool)> {
    let runtime = Runtime::new().map_err(|error| (format!("RuntimeError: {error}"), false))?;
    runtime.set_memory_limit(CODE_MEMORY_LIMIT_BYTES);
    runtime.set_max_stack_size(JS_MAX_STACK_BYTES);
    let cancel_flag = Arc::clone(cancelled);
    runtime.set_interrupt_handler(Some(Box::new(move || {
        Instant::now() >= deadline || cancel_flag.load(Ordering::Relaxed)
    })));

    // Curated pure-ECMAScript context: omits `Promise` (no job queue is
    // drained), `WeakRef`, `DOMException`, `AToB`, `Performance`, and
    // `TypedArrays`. `Eval` enables host `ctx.eval_with_options`; `prelude.js`
    // deletes `globalThis.eval` before user code runs.
    let context = Context::builder()
        .with::<intrinsic::Date>()
        .with::<intrinsic::Eval>()
        .with::<intrinsic::Json>()
        .with::<intrinsic::MapSet>()
        .with::<intrinsic::Proxy>()
        .with::<intrinsic::RegExp>()
        .with::<intrinsic::RegExpCompiler>()
        .with::<intrinsic::StringNormalize>()
        .build(&runtime)
        .map_err(|error| (format!("RuntimeError: {error}"), false))?;

    let result = context.with(|ctx| {
        let host = build_host(&ctx, state).map_err(|err| format_js_error(&ctx, err))?;
        let init: Function<'_> = ctx
            .eval(PRELUDE)
            .map_err(|err| format_js_error(&ctx, err))?;
        #[expect(
            clippy::cast_precision_loss,
            reason = "Unix epoch milliseconds fit accurately in f64 (53-bit significand)"
        )]
        let now_f64 = call_now_ms as f64;
        init.call::<_, ()>((host, now_f64))
            .map_err(|err| format_js_error(&ctx, err))?;

        let mut opts = EvalOptions::default();
        opts.global = true;
        opts.strict = false;
        opts.typescript = true;
        opts.filename = Some("code.ts".to_owned());
        ctx.eval_with_options::<(), _>(rewritten_js, opts)
            .map_err(|err| format_js_error(&ctx, err))
    });

    // Drop context and runtime explicitly so every host closure releases its
    // `Rc<RefCell<RunState>>` before returning.
    drop(context);
    drop(runtime);
    result
}

fn format_js_error(ctx: &Ctx<'_>, error: JsError) -> (String, bool) {
    match error {
        JsError::Exception => {
            let caught = ctx.catch();
            if let Some(obj) = caught.as_object() {
                let name = obj
                    .get::<_, String>("name")
                    .ok()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "Error".to_owned());
                let message = obj.get::<_, String>("message").ok().unwrap_or_default();
                let is_syntax = name == "SyntaxError";
                let formatted = if message.is_empty() {
                    name
                } else {
                    format!("{name}: {message}")
                };
                return (formatted, is_syntax);
            }
            let text = caught
                .as_string()
                .and_then(|s| s.to_string().ok())
                .unwrap_or_else(|| "Error: unknown exception".to_owned());
            (text, false)
        }
        JsError::Allocation => ("InternalError: out of memory".to_owned(), false),
        other => (other.to_string(), false),
    }
}

fn to_js<'js, T: Serialize>(ctx: &Ctx<'js>, value: &T) -> rquickjs::Result<Value<'js>> {
    let bytes = serde_json::to_vec(value)
        .map_err(|error| Exception::throw_message(ctx, &error.to_string()))?;
    ctx.json_parse(bytes)
}

fn scan_handle_js<'js>(ctx: &Ctx<'js>, id: usize, len: usize) -> rquickjs::Result<Value<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set("id", u32::try_from(id).unwrap_or(u32::MAX))?;
    obj.set("len", u32::try_from(len).unwrap_or(u32::MAX))?;
    Ok(obj.into_value())
}

fn regex_hit_js<'js>(ctx: &Ctx<'js>, hit: &RegexHit) -> rquickjs::Result<Value<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set("path", hit.path.as_str())?;
    obj.set("line", u32::try_from(hit.line).unwrap_or(u32::MAX))?;
    obj.set("text", hit.text.as_str())?;
    Ok(obj.into_value())
}

fn build_host<'js>(ctx: &Ctx<'js>, state: &Rc<RefCell<RunState>>) -> rquickjs::Result<Object<'js>> {
    let host = Object::new(ctx.clone())?;
    install_fs_bridge(ctx, &host, state)?;
    install_scan_bridge(ctx, &host, state)?;
    install_graph_bridge(ctx, &host, state)?;
    bridge::install_extended_bridge(ctx, &host, state)?;
    plan::install_plan_bridge(ctx, &host, state)?;
    install_output_bridge(ctx, &host, state)?;
    Ok(host)
}

fn install_fs_bridge<'js>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: &Rc<RefCell<RunState>>,
) -> rquickjs::Result<()> {
    let st = Rc::clone(state);
    host.set(
        "files",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
                let files = st.borrow().local.files().to_vec();
                to_js(&ctx, &files)
            },
        )?,
    )?;

    let st = Rc::clone(state);
    host.set(
        "text",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, path: String| -> rquickjs::Result<Value<'js>> {
                let lines = st.borrow_mut().local.lines(&path).to_vec();
                to_js(&ctx, &lines)
            },
        )?,
    )?;

    host.set(
        "glob",
        Function::new(ctx.clone(), |pattern: String, path: String| {
            LocalTree::glob_match(&pattern, &path)
        })?,
    )?;

    host.set(
        "isTestPath",
        Function::new(ctx.clone(), |path: String| is_test_path(&path))?,
    )?;

    host.set(
        "expandKinds",
        Function::new(ctx.clone(), |ctx: Ctx<'js>, raw: String| {
            to_js(&ctx, &expand_canonical_kinds(&raw))
        })?,
    )?;

    let st = Rc::clone(state);
    host.set(
        "gitChanged",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, rev: String| -> rquickjs::Result<Value<'js>> {
                let hunks = match st.borrow_mut().local.git_changed(&rev) {
                    Ok(hunks) => hunks,
                    Err(message) => return Err(Exception::throw_message(&ctx, &message)),
                };
                to_js(&ctx, &hunks)
            },
        )?,
    )?;

    Ok(())
}

fn register_scan_js<'js>(
    ctx: &Ctx<'js>,
    state: &mut RunState,
    view: ScanView,
) -> rquickjs::Result<Value<'js>> {
    match state.register_scan(view) {
        Ok((id, len)) => scan_handle_js(ctx, id, len),
        Err(message) => Err(Exception::throw_internal(ctx, &message)),
    }
}

fn install_scan_bridge<'js>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: &Rc<RefCell<RunState>>,
) -> rquickjs::Result<()> {
    let st = Rc::clone(state);
    host.set(
        "regexSearch",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  pattern: String,
                  flags: Opt<String>|
                  -> rquickjs::Result<Value<'js>> {
                let flags = flags.0.unwrap_or_default();
                let mut guard = st.borrow_mut();
                let deadline = guard.deadline;
                let cancelled = Arc::clone(&guard.cancelled);
                let hits = guard
                    .local
                    .regex_search(&pattern, &flags, deadline, &cancelled)
                    .map_err(|error| match error {
                        LocalError::Syntax(message) => Exception::throw_syntax(&ctx, &message),
                        LocalError::OutOfMemory => Exception::throw_internal(&ctx, "out of memory"),
                        LocalError::TimedOut => Exception::throw_internal(&ctx, "interrupted"),
                    })?;
                register_scan_js(&ctx, &mut guard, ScanView::from_base(hits))
            },
        )?,
    )?;

    let st = Rc::clone(state);
    host.set(
        "scanFilter",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  scan_id: usize,
                  specs_raw: String,
                  keep: bool|
                  -> rquickjs::Result<Value<'js>> {
                let specs: Vec<ScanFilter> = serde_json::from_str(&specs_raw)
                    .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))?;
                let mut guard = st.borrow_mut();
                let Some(existing) = guard.regex_scans.get(scan_id) else {
                    return Err(Exception::throw_message(&ctx, "unknown regex scan handle"));
                };
                let filtered = filter_scan(existing, &specs, keep)
                    .map_err(|message| Exception::throw_syntax(&ctx, &message))?;
                register_scan_js(&ctx, &mut guard, filtered)
            },
        )?,
    )?;

    let st = Rc::clone(state);
    host.set(
        "scanSlice",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, scan_id: usize, limit: usize| -> rquickjs::Result<Value<'js>> {
                let mut guard = st.borrow_mut();
                let Some(existing) = guard.regex_scans.get(scan_id) else {
                    return Err(Exception::throw_message(&ctx, "unknown regex scan handle"));
                };
                let sliced = existing.slice(limit);
                register_scan_js(&ctx, &mut guard, sliced)
            },
        )?,
    )?;

    let st = Rc::clone(state);
    host.set(
        "scanGet",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, scan_id: usize, index: usize| -> rquickjs::Result<Value<'js>> {
                let guard = st.borrow();
                let Some(hit) = guard
                    .regex_scans
                    .get(scan_id)
                    .and_then(|view| view.get(index))
                else {
                    return Ok(Value::new_null(ctx));
                };
                regex_hit_js(&ctx, hit)
            },
        )?,
    )?;

    let st = Rc::clone(state);
    host.set(
        "scanItems",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, scan_id: usize| -> rquickjs::Result<Value<'js>> {
                let guard = st.borrow();
                let arr = Array::new(ctx.clone())?;
                if let Some(view) = guard.regex_scans.get(scan_id) {
                    for (idx, hit) in view.iter().enumerate() {
                        arr.set(idx, regex_hit_js(&ctx, hit)?)?;
                    }
                }
                Ok(arr.into_value())
            },
        )?,
    )?;

    Ok(())
}

fn install_lookup<'js, T, F>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: &Rc<RefCell<RunState>>,
    name: &str,
    read_or_miss: F,
) -> rquickjs::Result<()>
where
    T: Serialize,
    F: Fn(&mut RunState, String) -> T + 'static,
{
    let st = Rc::clone(state);
    host.set(
        name,
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, key: String| -> rquickjs::Result<Value<'js>> {
                let value = read_or_miss(&mut st.borrow_mut(), key);
                to_js(&ctx, &value)
            },
        )?,
    )
}

fn install_cached_0<'js, T, F>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: &Rc<RefCell<RunState>>,
    name: &str,
    read_or_miss: F,
) -> rquickjs::Result<()>
where
    T: Serialize,
    F: Fn(&mut RunState) -> T + 'static,
{
    let st = Rc::clone(state);
    host.set(
        name,
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
                let value = read_or_miss(&mut st.borrow_mut());
                to_js(&ctx, &value)
            },
        )?,
    )
}

fn install_cached_opt_str<'js, T, F>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: &Rc<RefCell<RunState>>,
    name: &str,
    read_or_miss: F,
) -> rquickjs::Result<()>
where
    T: Serialize,
    F: Fn(&mut RunState, Option<String>) -> T + 'static,
{
    let st = Rc::clone(state);
    host.set(
        name,
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, arg: Opt<String>| -> rquickjs::Result<Value<'js>> {
                let clean = arg.0.filter(|s| !s.is_empty());
                let value = read_or_miss(&mut st.borrow_mut(), clean);
                to_js(&ctx, &value)
            },
        )?,
    )
}

fn install_cached_json<'js, S, T, F>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: &Rc<RefCell<RunState>>,
    name: &str,
    read_or_miss: F,
) -> rquickjs::Result<()>
where
    S: serde::de::DeserializeOwned + 'static,
    T: Serialize,
    F: Fn(&mut RunState, S) -> T + 'static,
{
    let st = Rc::clone(state);
    host.set(
        name,
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, spec_raw: String| -> rquickjs::Result<Value<'js>> {
                let spec: S = serde_json::from_str(&spec_raw)
                    .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))?;
                let value = read_or_miss(&mut st.borrow_mut(), spec);
                to_js(&ctx, &value)
            },
        )?,
    )
}

fn install_graph_bridge<'js>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: &Rc<RefCell<RunState>>,
) -> rquickjs::Result<()> {
    install_lookup(ctx, host, state, "byName", |st, name| {
        if let Some(found) = st.cache.by_name.get(&name) {
            found.clone()
        } else {
            st.missing.insert(LookupKey::ByName(name));
            super::model::NameLookup::default()
        }
    })?;
    install_lookup(ctx, host, state, "byFile", |st, path| {
        if let Some(found) = st.cache.by_file.get(&path) {
            found.clone()
        } else {
            st.missing.insert(LookupKey::ByFile(path));
            Vec::new()
        }
    })?;
    install_lookup(ctx, host, state, "symById", |st, id| {
        if let Some(found) = st.cache.symbols.get(&id) {
            Some(found.clone())
        } else {
            st.missing.insert(LookupKey::Symbol(id));
            None
        }
    })?;
    install_lookup(ctx, host, state, "refsTo", |st, id| {
        if let Some(found) = st.cache.refs_to.get(&id) {
            found.clone()
        } else {
            st.missing.insert(LookupKey::RefsTo(id));
            super::model::IncomingRefs::default()
        }
    })?;
    install_lookup(ctx, host, state, "refsFrom", |st, id| {
        if let Some(found) = st.cache.refs_from.get(&id) {
            found.clone()
        } else {
            st.missing.insert(LookupKey::RefsFrom(id));
            Vec::new()
        }
    })?;
    install_lookup(ctx, host, state, "implementors", |st, id| {
        if let Some(found) = st.cache.implementors.get(&id) {
            found.clone()
        } else {
            st.missing.insert(LookupKey::Implementors(id));
            Vec::new()
        }
    })?;
    install_lookup(ctx, host, state, "typeMembers", |st, id| {
        if let Some(found) = st.cache.type_members.get(&id) {
            found.clone()
        } else {
            st.missing.insert(LookupKey::TypeMembers(id));
            Vec::new()
        }
    })?;
    install_lookup(ctx, host, state, "byMeaning", |st, phrase| {
        if let Some(found) = st.cache.by_meaning.get(&phrase) {
            found.clone()
        } else {
            st.missing.insert(LookupKey::ByMeaning(phrase));
            Vec::new()
        }
    })?;
    Ok(())
}

fn install_output_bridge<'js>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: &Rc<RefCell<RunState>>,
) -> rquickjs::Result<()> {
    let st = Rc::clone(state);
    host.set(
        "print",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, label: String, raw: String| -> rquickjs::Result<()> {
                record_print(&ctx, &mut st.borrow_mut(), label, &raw)
            },
        )?,
    )?;

    let st = Rc::clone(state);
    host.set(
        "printScan",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  label: String,
                  scan_id: usize,
                  meta_raw: String|
                  -> rquickjs::Result<()> {
                record_print_scan(&ctx, &mut st.borrow_mut(), label, scan_id, &meta_raw)
            },
        )?,
    )?;

    let st = Rc::clone(state);
    host.set(
        "note",
        Function::new(ctx.clone(), move |note: String| {
            if !note.is_empty() {
                let mut guard = st.borrow_mut();
                if !guard.notes.contains(&note) {
                    guard.notes.push(note);
                }
            }
        })?,
    )?;

    Ok(())
}

fn record_print(
    ctx: &Ctx<'_>,
    state: &mut RunState,
    label: String,
    raw: &str,
) -> rquickjs::Result<()> {
    let cap = state.budget_chars.saturating_mul(2);
    if state.printed_chars > cap {
        return Ok(());
    }
    let mut value: PrintedValue = serde_json::from_str(raw)
        .map_err(|error| Exception::throw_message(ctx, &format!("bad print payload: {error}")))?;
    match &mut value {
        PrintedValue::Plain { text } => {
            let room = cap.saturating_sub(state.printed_chars);
            if text.len() > room {
                text.truncate(text.floor_char_boundary(room));
            }
            state.printed_chars = state.printed_chars.saturating_add(text.len() + 16);
        }
        PrintedValue::Places(set) => {
            state.printed_chars = state
                .printed_chars
                .saturating_add(set.items.len() * 32 + 64);
        }
    }
    state.printed.push(PrintedItem { label, value });
    Ok(())
}

fn record_print_scan(
    ctx: &Ctx<'_>,
    state: &mut RunState,
    label: String,
    scan_id: usize,
    meta_raw: &str,
) -> rquickjs::Result<()> {
    let mut set: PrintedSet = serde_json::from_str(meta_raw).map_err(|error| {
        Exception::throw_message(ctx, &format!("bad scan print payload: {error}"))
    })?;
    let Some(view) = state.regex_scans.get(scan_id) else {
        return Ok(());
    };
    let total_count = view.len();
    let test_count = view.iter().filter(|hit| is_test_path(&hit.path)).count();
    let budget_chars = state.budget_chars.saturating_mul(2);
    let mut est_chars = 0usize;
    let mut items = Vec::new();
    for hit in view.iter() {
        let is_test = is_test_path(&hit.path);
        let row_min = hit.text.len().min(200) + 6;
        items.push(PrintedPlace {
            name: format!("{}:{}", hit.path, hit.line),
            owner: String::new(),
            kind: "line".to_owned(),
            path: hit.path.clone(),
            line: hit.line,
            end: hit.line,
            sig: hit.text.clone(),
            is_test,
            sym_id: None,
            sites: vec![Site {
                path: hit.path.clone(),
                line: hit.line,
            }],
            note: None,
            inline_text: None,
        });
        est_chars = est_chars.saturating_add(row_min);
        if est_chars > budget_chars {
            break;
        }
    }
    state.printed_chars = state.printed_chars.saturating_add(est_chars);
    set.items = items;
    set.total_count = Some(total_count);
    set.test_count = Some(test_count);
    state.printed.push(PrintedItem {
        label,
        value: PrintedValue::Places(set),
    });
    Ok(())
}
