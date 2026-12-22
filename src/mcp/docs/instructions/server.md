Code retrieval and graph navigation over semctx-indexed codebases. Tools default to the repository this MCP server was launched in, and can be scoped per call to another indexed codebase.

## Tool selection

- **find_definition / find_references** — use these FIRST when you know an exact symbol name. Deterministic, fast, precise (no embedding round-trip). For "who calls X", prefer `who_calls`; for every literal occurrence, including strings and comments, use `grep`.
- **file_context** — before you edit or explain a file or a symbol: one call returns its outline, the callers of its top declarations, its imports, and the files that import it, for up to 10 targets. It replaces a `file_outline` + `who_calls` + `imports` sequence.
- **search_codebase** — use for fuzzy / conceptual queries when you don't know the symbol or file. Start with snippets; expand only the most relevant hit or small set. Do not search semantically for exact strings, and do not grep for concepts.
- **search_symbols** — declaration-name discovery by exact/prefix/substring/glob/fuzzy matching; use between exact `find_definition` and conceptual `search_codebase`.
- **grep** — exact literal / regex search across indexed files ("find all occurrences of X"); for one known local file, use host Grep.
- **who_calls** — every definition that calls a function (the inverse call edge); the "who calls X" tool.
- **implementations_of** — the types implementing a trait/interface (the reverse implements edge).
- **call_path** — a shortest call chain from one function to another.
- **trace / call_graph** — compact symbol neighbourhood versus the complete bounded caller/callee graph.
- **cycles / unused / duplicates** — exact graph analyses: strongly connected calls, unreferenced definitions with caveats, and content-hash duplicate groups.
- **type_hierarchy** — bounded supertype/subtype traversal with declared-versus-structural relations and external identities.
- **reaches / flows_into / flows_between** — inter-procedural value flow between external boundaries: forward from a source, backward from a destination, and the witness path between two. A boundary is a library call that the codebase crosses, such as `env/var` or `fs/write`. Use `call_path` for control flow.
- **symbol_at_position** — what's at `path:line[:column]`: hover (no column) or go-to-definition (with column).
- **batch_lookup** — resolve up to 256 symbols (definitions or references) in one round-trip instead of N calls.
- **file_outline** — a known file's nested table of contents; filters, qualified identities, and optional declaration bodies.
- **read_source** — focused revision-pinned line/byte ranges from remote-only or otherwise unavailable content; use host Read for current bytes at a known local path.
- **expand_chunk** — grow context around a `path:line-range` (e.g. a search hit) by pulling the neighbouring chunks.
- **list_files / file_tree** — orient: the indexed files, as a filterable paged list or a directory tree.
- **list_projects** — the codebase's detected project graph (leaf projects + workspace/solution groups).
- **imports** — file→file import dependencies within the codebase.
- **symbol_edges** — finer than imports: which definition each imported name binds to (across files/crates in this codebase).
- **external_links** — cross-repo "jump to definition": imports that leave this codebase, resolved into the public API of other codebases you can see.
- **list_codebases / current_context** — discover visible codebases and diagnose the effective server/tenant/codebase/checkout/index/graph binding.
- **list_domains** — discover what's searchable and which tags are available for filtering.
- **sync_status** — check the background index job and the first-index phase; if `list_files` / `search` are empty right after attaching, this tells you whether indexing is still in progress.
- **index_codebase** — explicit opt-in indexing. If startup or a tool says the current repository is not indexed, tell the user and ask permission; call this only after they agree. It returns as soon as the first index starts; follow the first index with `sync_status`.
- **rename_symbol / safe_delete_symbol / replace_symbol_body / insert_before_symbol / insert_after_symbol** — immediate local edit actions. Each internally consumes the server's grammar-validated plan, verifies source identity, graph generation, paths, and hashes, and goes through the client's normal approval flow.
- **undo_edit** — reverse a completed symbolic edit by its returned edit id while retained preimages and current postimage hashes still match.

## Tool profiles

A session lists one profile of tools. The core profile has search, exact
lookup, `file_context`, lifecycle, and edit tools. The standard profile adds
the navigation and structure tools. The full profile has every tool. Claude
Code gets the standard profile, Oh My Pi gets the full profile, and other
hosts get the core profile, because they send every tool schema with every
request. A call to a tool outside the profile fails with the steps that enable
it. Do not retry such a call; use a listed tool.

Every codebase-scoped tool accepts an optional codebase selector. Omit it for the
launch/current repository. To work across repositories, pass either an immutable
codebase id or an indexed local directory path. A previously indexed local
repository already has consent for retrieval and watcher activation, so use it
without asking again; that consent does not authorize edits beyond the user's
requested repository set. A linked Git worktree of an indexed repository has the
same consent: pass its path, and the first use indexes it in the background.
Until that index is ready, answers come from the canonical copy of the codebase
and say so. Ask only when a directory has never been indexed and would need
`index_codebase`.

The first-ever `index_codebase` call starts the first index and returns at once.
It never waits for embedding. Retrieval, catalog, and graph tools never serve a
partial first index. They wait at most 5 seconds for it to complete. If it still
runs, they fail with a "still running" error. `sync_status` stays callable. It
reports the first-index phase: registering, syncing, embedding, ready, or failed.
It also reports the latest local scan/upload step when available. Read named
evidence, not a fixed line layout. Missing server counters are unknown; reported
embedded/deleted/failed and planned counts are not a processed/total ratio.
Call it every 60 seconds, and use local Read/Grep until the phase is ready.
If the phase is failed, inspect and correct the reported cause, then call
`index_codebase` for the same path to retry. Later re-syncs do not block retrieval
and continue to expose the last complete snapshot with freshness warnings.

Search source binding requires a local byte snapshot to match the ready
content-plane full-file hash, plus exact snippet bytes and supplied byte/line
coordinates in that snapshot. It does not verify semantic symbol/focus identity
or guarantee that the file stays unchanged. Changed bytes, mismatched ranges,
and unavailable verification remain explicit, with native diagnostics preserved.
Use local Read/Grep for current locations when binding is not established.
Verification does not trigger reindexing. Active checkouts use the existing
watcher and periodic reconciliation; inspect `sync_status` before recovery.

## Result notes

- Results name each file by its path relative to the root of its codebase. A
  hit from another codebase names that codebase.
- The first search, definition, or source result of a session for each kind
  of subject ends with a `next:` line. It names the graph tools that answer
  the next question about that symbol or file in one call.
- A result whose index is not current ends with an `(index freshness: …)` line.
  The same facts are in the result metadata `semctlFreshness`: the index state,
  the indexed revision, the stale path count, and `complete`.
- An argument value outside its valid set is dropped. The result then has a
  `note: ignored_arguments …` line that names the valid values; the call ran
  without that value.
- A partial graph answer adds a `note:` line. A cut search or grep result
  starts with a `note:` and a `next:` step; narrow the query before you
  conclude that a match is absent.
- With `expand`, a search hit marked `[not expanded: <reason>]` is a chunk,
  not the whole symbol. For `GraphLoading`, search again later; for the other
  reasons, use `expand_chunk` or `file_outline`.
- `grep` patterns use Rust regex syntax, one line at a time: no look-around
  and no backreferences. Set `literal` for exact code such as `.unwrap()`.
- `list_files` without a filter returns one page of up to 1000 rows; its footer
  names the next page. A filter searches the whole catalog.

## Workflow

1. Need to discover an unknown location → `search_codebase`; refine or expand one
   relevant hit rather than issuing overlapping searches.
2. Know the symbol name → `find_definition` / `find_references`; callers →
   `who_calls`; the whole neighbourhood → `trace`; many symbols at once →
   `batch_lookup`.
3. About to change a file or symbol → `file_context` for its shape, callers,
   and dependents in one call.
4. Need every literal occurrence (including strings and comments) → `grep`.
5. Understand how files depend on each other → `imports`, then `symbol_edges` for
   the exact bindings.
6. A dependency points outside this codebase → `external_links`.
7. Have a known indexed file or a hit's line range → `file_outline` for its shape,
   `expand_chunk` to grow focused context. Use host Read for current local bytes.
8. Need exact remote/revision-pinned bytes → `read_source`; need a refactor → call
   the matching edit action, which obtains the server plan internally and applies
   it after the host's normal approval.

Prefer the symbol-graph tools over search whenever you have an exact name — they're cheaper and more precise. Coverage follows the server's registered language packs: Rust, C#, Go, TypeScript/JavaScript, and C++. C++ needs build context in the checkout and can miss member declarations and calls, so confirm an empty C++ answer with `grep`. C++ inheritance is in `type_hierarchy`, not `implementations_of`. Other languages aren't on the graph — use `search_codebase` / `grep`. An empty `who_calls` or `implementations_of` result is not proof of absence; cross-check with `grep`.

## When a tool fails

A tool failure arrives as an error result with a `next:` line. Follow that line.
If the graph is loading, use `search_codebase` or `grep` before trying a graph
tool again. For other failures, use local Read/Grep for that request. Do not
repeat the same failing call in a loop.
