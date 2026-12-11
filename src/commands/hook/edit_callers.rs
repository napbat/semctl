//! `PostToolUse` after a file edit: name the callers of the edited
//! declarations in other files.
//!
//! The exact call graph is semctx's edge at edit time. When an edit touches a
//! declaration that other files call, the hook says how many calls and files
//! there are, so the agent can check them before it changes a signature or a
//! behavior. Only declarations with callers in other files are named, each at
//! most once per context segment.
//!
//! The work is bounded: at most two files and [`edited::MAX_EDITED_SYMBOLS`]
//! declarations per event, one outline request per file, and one `who-calls`
//! request per declaration whose count the session cache does not hold. The
//! runner's event budget bounds all of it.

use std::collections::BTreeSet;
use std::fmt::Write;
use std::path::Path;

use tokio::task::JoinSet;

use super::checkout::{LocalCheckout, local_checkout, working_dir};
use super::message::Steer;
use super::state::{self, CallerCount};
use super::trace::{Outcome, Paths, path_hash};
use super::{Handled, HookInput};
use crate::cli::Cli;
use crate::client::{self, Client, api};

mod edited;

use edited::{Change, edited_files, edited_symbols, snippet_ranges};

/// The most edited files of one event whose declarations are looked up.
const MAX_FILES: usize = 2;
/// A file larger than this is not read to locate the edit.
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// The most call locations that the notice shows for one declaration.
const MAX_SAMPLE: usize = 2;

/// One edited declaration, with the name that `who-calls` looks up.
#[derive(Debug, Clone)]
struct Declaration {
    /// The checkout-relative path of its file.
    path: String,
    label: String,
    lookup: String,
}

/// Answer one `PostToolUse` event.
pub(super) async fn edit_callers(cli: &Cli, input: &HookInput, steer: &Steer) -> Handled {
    let files = edited_files(&input.tool_name, &input.tool_input);
    if files.is_empty() {
        return Handled::outcome(Outcome::NotEdit);
    }
    if !input.has_semctx_tools() {
        return Handled::outcome(Outcome::Unavailable);
    }
    let (Some(checkout), Some(cwd)) = (local_checkout(&input.cwd), working_dir(&input.cwd)) else {
        return Handled::outcome(Outcome::NotIndexed);
    };
    let edits: Vec<(String, Change)> = files
        .into_iter()
        .filter_map(|file| {
            let relative = checkout.relative(&cwd, Path::new(&file.path))?;
            Some((relative, file.change))
        })
        .take(MAX_FILES)
        .collect();
    let Some((first, _)) = edits.first() else {
        return Handled::outcome(Outcome::OutsideRepo);
    };
    let paths = Paths {
        target: Some(path_hash(first)),
        suggested: None,
    };
    if input.session_id.is_empty() {
        return Handled::outcome(Outcome::MissingIdentity).with_paths(paths);
    }
    let Ok(client) = client::from_cli(cli) else {
        return Handled::outcome(Outcome::Unavailable).with_paths(paths);
    };
    let client = client
        .with_codebase(checkout.codebase.clone())
        .with_local_root(Some(checkout.root.clone()));

    let store = state::Store::default_store();
    let session = Session {
        store: &store,
        id: &input.session_id,
    };
    answer(&client, &checkout, &edits, session, steer)
        .await
        .with_paths(paths)
}

/// The per-session state that one answer reads and writes.
#[derive(Clone, Copy)]
struct Session<'a> {
    store: &'a state::Store,
    id: &'a str,
}

/// Find the edited declarations, count their callers in other files, and
/// write the notice for those that the session has not heard about.
async fn answer(
    client: &Client,
    checkout: &LocalCheckout,
    edits: &[(String, Change)],
    session: Session<'_>,
    steer: &Steer,
) -> Handled {
    let declarations = edited_declarations(client, checkout, edits).await;
    if declarations.is_empty() {
        return Handled::outcome(Outcome::NoEditedSymbols);
    }

    // The lock is held across the caller lookups, like the availability
    // probe: the runner budget ends them well inside the stale-lock window.
    let Some(_lock) = session.store.try_lock(session.id) else {
        return Handled::outcome(Outcome::LockContended);
    };
    let mut state = session.store.load(session.id);
    let now = state::now_secs();
    let fresh: Vec<&Declaration> = declarations
        .iter()
        .filter(|declaration| !state.edit_callers.noted.contains(&noted_key(declaration)))
        .collect();
    let counts = caller_counts(client, &checkout.codebase, &fresh, &state, now).await;
    let mut lines = Vec::new();
    for (declaration, count) in fresh.iter().zip(&counts) {
        let Some(count) = count else { continue };
        state.edit_callers.store(count.clone());
        if count.callers > 0 && state.edit_callers.note(&noted_key(declaration)) {
            lines.push(caller_line(&declaration.label, count));
        }
    }
    session.store.save(session.id, &state);
    match notice(&lines, steer) {
        Some(text) => Handled::emit(text, Outcome::CallersNoted),
        None => Handled::outcome(Outcome::NoOutsideCallers),
    }
}

fn noted_key(declaration: &Declaration) -> String {
    format!("{}#{}", declaration.path, declaration.lookup)
}

/// The declarations that the edits touched, from the outline of each file.
async fn edited_declarations(
    client: &Client,
    checkout: &LocalCheckout,
    edits: &[(String, Change)],
) -> Vec<Declaration> {
    let mut declarations = Vec::new();
    for (path, change) in edits {
        let ranges = match change {
            Change::Whole => None,
            Change::Snippets(snippets) => {
                let Some(content) = read_bounded(&checkout.root.join(path)) else {
                    continue;
                };
                Some(snippet_ranges(&content, snippets))
            }
        };
        if ranges.as_ref().is_some_and(Vec::is_empty) {
            continue;
        }
        let Some(outline) = fetch_outline(client, &checkout.codebase, path).await else {
            continue;
        };
        for entry in edited_symbols(&outline.entries, ranges.as_deref()) {
            let Some(label) = entry.symbol.clone() else {
                continue;
            };
            let lookup = entry
                .qualified_symbol
                .clone()
                .unwrap_or_else(|| label.clone());
            declarations.push(Declaration {
                path: path.clone(),
                label,
                lookup,
            });
        }
        if declarations.len() >= edited::MAX_EDITED_SYMBOLS {
            declarations.truncate(edited::MAX_EDITED_SYMBOLS);
            break;
        }
    }
    declarations
}

fn read_bounded(path: &Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    if metadata.len() > MAX_FILE_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

async fn fetch_outline(client: &Client, codebase: &str, path: &str) -> Option<api::FileOutline> {
    let url = format!(
        "/v1/codebases/{codebase}/graph/outline?path={}&includeBody=false",
        crate::query::urlencode(path)
    );
    client
        .get_opt::<api::FileOutline>(&url)
        .await
        .ok()
        .flatten()
}

/// The count of each declaration, in order: from the session cache when it
/// is fresh, else from one concurrent `who-calls` request each. A failed
/// request gives no count.
async fn caller_counts(
    client: &Client,
    codebase: &str,
    declarations: &[&Declaration],
    session: &state::NudgeState,
    now: u64,
) -> Vec<Option<CallerCount>> {
    let mut counts: Vec<Option<CallerCount>> = declarations
        .iter()
        .map(|declaration| {
            session
                .edit_callers
                .count(&count_key(codebase, &declaration.lookup), now)
                .cloned()
        })
        .collect();
    let mut lookups = JoinSet::new();
    for (index, declaration) in declarations.iter().enumerate() {
        if counts[index].is_some() {
            continue;
        }
        let client = client.clone();
        let url = format!(
            "/v1/codebases/{codebase}/graph/who-calls?symbol={}",
            crate::query::urlencode(&declaration.lookup)
        );
        let key = count_key(codebase, &declaration.lookup);
        let own_path = declaration.path.clone();
        lookups.spawn(async move {
            let hits = client.get::<Vec<api::SearchHit>>(&url).await.ok()?;
            Some((index, count_outside(key, &own_path, &hits, now)))
        });
    }
    while let Some(joined) = lookups.join_next().await {
        if let Ok(Some((index, count))) = joined {
            counts[index] = Some(count);
        }
    }
    counts
}

fn count_key(codebase: &str, lookup: &str) -> String {
    format!("{codebase}\0{lookup}")
}

/// Count the calls of `hits` from files other than `own_path`.
fn count_outside(key: String, own_path: &str, hits: &[api::SearchHit], now: u64) -> CallerCount {
    let outside: Vec<&api::SearchHit> = hits
        .iter()
        .filter(|hit| hit.path.as_deref().is_some_and(|path| path != own_path))
        .collect();
    let files: BTreeSet<&str> = outside
        .iter()
        .filter_map(|hit| hit.path.as_deref())
        .collect();
    let sample = outside
        .iter()
        .take(MAX_SAMPLE)
        .map(|hit| crate::query::hit_location(hit, None))
        .collect();
    CallerCount {
        key,
        callers: u32::try_from(outside.len()).unwrap_or(u32::MAX),
        files: u32::try_from(files.len()).unwrap_or(u32::MAX),
        sample,
        checked_at: now,
    }
}

fn caller_line(label: &str, count: &CallerCount) -> String {
    let plural = |n: u32, word: &str| {
        if n == 1 {
            format!("{n} {word}")
        } else {
            format!("{n} {word}s")
        }
    };
    let mut line = format!(
        "- `{label}`: {} in {} other {}",
        plural(count.callers, "caller"),
        count.files,
        if count.files == 1 { "file" } else { "files" }
    );
    if !count.sample.is_empty() {
        write!(line, " ({}", count.sample.join(", ")).expect("writing to a String cannot fail");
        if count.callers as usize > count.sample.len() {
            line.push_str(", …");
        }
        line.push(')');
    }
    line
}

fn notice(lines: &[String], steer: &Steer) -> Option<String> {
    if lines.is_empty() {
        return None;
    }
    let mut text =
        String::from("semctl — the declarations this edit touched have callers in other files:\n");
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    if let Some(tools) = steer.qualified(&["who_calls", "find_references"]) {
        write!(
            text,
            "Check those call sites with {tools} when the edit changes a signature or a behavior."
        )
        .expect("writing to a String cannot fail");
    }
    Some(text.trim_end().to_string())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::client::stub::{Reply, Stub};
    use crate::commands::hook::message::ToolNameStyle;

    const OUTLINE: &str = "GET /v1/codebases/c/graph/outline?path=src%2Flib.rs&";
    const WHO_CALLS_RUN: &str = "GET /v1/codebases/c/graph/who-calls?symbol=crate%3A%3Arun";

    /// A checkout with `src/lib.rs`, an outline of it, and a stub server.
    async fn fixture() -> (tempfile::TempDir, LocalCheckout, Stub) {
        let dir = tempfile::tempdir().expect("a temp checkout");
        std::fs::create_dir(dir.path().join("src")).expect("src");
        std::fs::write(
            dir.path().join("src").join("lib.rs"),
            "pub fn run() {\n    step();\n}\n\nfn helper() {}\n",
        )
        .expect("lib.rs");
        let checkout = LocalCheckout {
            codebase: "c".into(),
            root: dir.path().to_path_buf(),
        };
        let at = |line: u32, column: u32| json!({"line": line, "column": column, "columnUtf16": column, "byte": 0});
        let outline = json!({"path": "src/lib.rs", "entries": [
            {"chunkId": "1", "kind": "function",
             "nameRange": {"start": at(1, 8), "end": at(1, 11)},
             "range": {"start": at(1, 1), "end": at(4, 1)},
             "symbol": "run", "qualifiedSymbol": "crate::run", "depth": 0},
            {"chunkId": "2", "kind": "function",
             "nameRange": {"start": at(5, 4), "end": at(5, 10)},
             "range": {"start": at(5, 1), "end": at(6, 1)},
             "symbol": "helper", "depth": 0},
        ]});
        let calls = Value::Array(vec![hit_json("src/main.rs", 4), hit_json("src/lib.rs", 5)]);
        let stub = Stub::routes(vec![
            (OUTLINE, Reply::ok(&outline.to_string())),
            (WHO_CALLS_RUN, Reply::ok(&calls.to_string())),
        ])
        .await;
        (dir, checkout, stub)
    }

    /// A call site at column 5 of `line`.
    fn hit_json(path: &str, line: u32) -> Value {
        let at =
            |column: u32| json!({"line": line, "column": column, "columnUtf16": column, "byte": 0});
        json!({
            "domainId": "code", "id": format!("{path}:{line}"), "score": 1.0,
            "path": path, "range": {"start": at(5), "end": at(8)}, "snippet": "",
        })
    }

    #[tokio::test]
    async fn an_edit_names_outside_callers_once_and_reuses_the_cached_count() {
        let (dir, checkout, stub) = fixture().await;
        let store = state::Store::with_dir(dir.path().join("state"));
        let session = Session {
            store: &store,
            id: "s",
        };
        let client = Client::for_test_server(&stub.url).with_codebase("c".into());
        let edits = [(
            "src/lib.rs".to_string(),
            Change::Snippets(vec!["    step();".into()]),
        )];
        let steer = Steer::full(ToolNameStyle::ClaudePlugin);

        let first = answer(&client, &checkout, &edits, session, &steer).await;
        let second = answer(&client, &checkout, &edits, session, &steer).await;

        let text = first
            .context
            .expect("the first edit hears about the callers");
        assert!(
            text.contains("- `run`: 1 caller in 1 other file (src/main.rs:4:5)"),
            "{text}"
        );
        assert_eq!(first.outcome, Some(Outcome::CallersNoted));
        assert_eq!(second.context, None, "the session already heard about run");
        assert_eq!(second.outcome, Some(Outcome::NoOutsideCallers));
        let calls = stub
            .request_lines()
            .iter()
            .filter(|line| line.contains("who-calls"))
            .count();
        assert_eq!(calls, 1, "only the first edit asks the server");
        let saved = store.load("s");
        assert_eq!(saved.edit_callers.counts[0].key, "c\0crate::run");
    }

    #[tokio::test]
    async fn an_edit_outside_every_declaration_asks_for_no_callers() {
        let (dir, checkout, stub) = fixture().await;
        let store = state::Store::with_dir(dir.path().join("state"));
        let client = Client::for_test_server(&stub.url).with_codebase("c".into());
        let edits = [(
            "src/lib.rs".to_string(),
            Change::Snippets(vec!["not in the file".into()]),
        )];

        let handled = answer(
            &client,
            &checkout,
            &edits,
            Session {
                store: &store,
                id: "s",
            },
            &Steer::full(ToolNameStyle::ClaudePlugin),
        )
        .await;

        assert_eq!(handled.outcome, Some(Outcome::NoEditedSymbols));
        assert!(
            stub.request_lines().is_empty(),
            "{:?}",
            stub.request_lines()
        );
    }

    fn hit(path: &str, line: u32) -> api::SearchHit {
        serde_json::from_value(hit_json(path, line)).expect("a search hit")
    }

    #[test]
    fn calls_from_the_edited_file_do_not_count() {
        let hits = [
            hit("src/lib.rs", 40),
            hit("src/main.rs", 4),
            hit("src/cli.rs", 9),
            hit("src/cli.rs", 30),
        ];

        let count = count_outside("k".into(), "src/lib.rs", &hits, 7);

        assert_eq!(count.callers, 3);
        assert_eq!(count.files, 2);
        assert_eq!(count.sample, ["src/main.rs:4:5", "src/cli.rs:9:5"]);
        assert_eq!(count.checked_at, 7);
    }

    #[test]
    fn the_notice_counts_calls_and_names_the_check_tools_of_the_session() {
        let count = CallerCount {
            key: "k".into(),
            callers: 3,
            files: 2,
            sample: vec!["src/main.rs:4".into(), "src/cli.rs:9".into()],
            checked_at: 0,
        };
        let one = CallerCount {
            callers: 1,
            files: 1,
            sample: vec!["src/a.rs:1".into()],
            ..count.clone()
        };
        let lines = [caller_line("run", &count), caller_line("stop", &one)];

        let text = notice(&lines, &Steer::full(ToolNameStyle::ClaudePlugin)).expect("callers");

        assert!(
            text.contains("- `run`: 3 callers in 2 other files (src/main.rs:4, src/cli.rs:9, …)"),
            "{text}"
        );
        assert!(
            text.contains("- `stop`: 1 caller in 1 other file (src/a.rs:1)"),
            "{text}"
        );
        assert!(
            text.contains("`mcp__plugin_semctx_semctx__who_calls`"),
            "{text}"
        );
        assert_eq!(notice(&[], &Steer::full(ToolNameStyle::ClaudePlugin)), None);
    }
}
