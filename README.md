# semctl

`semctl` is the command-line client for the **semctx** code-intelligence server —
semantic + exact code search and a precise symbol/call/value-flow graph over your
repositories, exposed both as a CLI and as an [MCP](https://modelcontextprotocol.io)
stdio server for AI coding tools (Claude Code, Codex, Oh My Pi).

It's a thin HTTP+JSON client: all indexing and retrieval happen server-side, so
`semctl` links no engine code and has an entirely public dependency graph.

## Install

The one-liner downloads the prebuilt binary from the latest GitHub release,
verifies its checksum, and hands off to `semctl install` — which puts the binary
on your PATH and wires it into the AI tools it finds. No Rust toolchain needed.

**Linux / macOS** (shell):

```sh
curl -fsSL https://raw.githubusercontent.com/napbat/semctl/main/install-cli.sh | sh
```

**Windows** (PowerShell):

```powershell
irm https://raw.githubusercontent.com/napbat/semctl/main/install-cli.ps1 | iex
```

### From source

For a platform without a prebuilt binary — or if you'd rather build it — install
with cargo (needs a [Rust toolchain](https://rustup.rs)):

```sh
cargo install --git https://github.com/napbat/semctl --locked semctl
```

Then sign in and index a repo:

```sh
semctl install      # interactive: integrates Claude Code, Codex CLI, and Oh My Pi
semctl auth login   # OIDC device-code sign-in
semctl index        # register + sync the current repo for indexing
```

## Commands

| Command                                               | What it does                                                                                                          |
| ----------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| `semctl search <query>`                               | Cross-domain semantic search.                                                                                         |
| `semctl index`                                        | Register the current Git worktree (or selected non-Git folder) and sync its files.                                    |
| `semctl graph …`                                      | Exact code intelligence plus symbol search, type hierarchy, call graphs, cycles, unused, duplicates, rich outlines, and search-based file affinity (`semctl graph --json affinity -- <paths>`). |
| `semctl edit …`                                       | Grammar-native rename/delete/body/insertion planning and verified local apply/undo.                                   |
| `semctl files …`                                      | File catalog (`tree` / filtered `list`) and revision-pinned line/byte source reads.                                    |
| `semctl inspect …`                                    | Projects/domains plus visible codebases and the effective server/tenant/index/graph context.                          |
| `semctl mcp`                                          | Run as an MCP stdio server (launched by the host, not by hand).                                                       |
| `semctl daemon status` / `stop`                       | Report or end the shared local daemon that serves the MCP sessions.                                                   |
| `semctl install [<host>…] [--only]`                   | Add the editor/agent integrations (`--only` also removes the hosts not named; no host: interactive checklist).        |
| `semctl uninstall`                                    | Reverse `install`: unwire the tools, remove from PATH, delete the binary (`--purge` also drops config + credentials). |
| `semctl upgrade` / `update`                           | Update the binary and refresh each installed editor/agent integration.                                                |
| `semctl auth login` / `logout` / `whoami` / `tenants` | Account & session.                                                                                                    |

`semctl index` uploads the requested files in batches. A failed batch does not
stop the other batches. A batch that failed because of a connection, gateway, or
server error is sent once more, alone, after the other batches. Then the command
completes the sync for the files that the server received. It exits with an
error that names the files that the server did not receive. Run `semctl index`
again to upload them. The MCP auto-index logs the same files, and
`semctl daemon status` shows them for each checkout.

The semctx server can answer a graph or search request with a partial answer.
It then sets the `X-Semctx-Graph-State: partial` header, gives the reason in
`X-Semctx-Graph-Invalidation`, and gives the repair state in
`X-Semctx-Graph-Repair`. semctl keeps the answer and does not retry it. It
tells the user that the answer is partial and gives the reason:

- `semctl graph` and `semctl search` print the answer on stdout. Then they
  print one `warning:` line for each partial answer on stderr. `RUST_LOG` does
  not hide this line.
- An MCP tool result gets one more text block for each partial answer:
  `note: the graph answer is partial (<reason>); …`. A result through the
  shared daemon gets the same block. An error result gets no note.
- `semctl hook` shows no partial answer. Its stdout is the JSON context of the
  model, and it writes nothing to stderr. Its search hits are only candidates,
  and the tool that the agent calls next gives the note.

When the repair state is `none` (for example `providers-unavailable` or
`flow-truncated`), the text says that a retry returns the same result. When the
repair state is `pending` (for example `providers-loading`), the text says that
a later call can return more.

A checkout has its own copy of the codebase. Until that copy has published an
index, the server answers a read from the checkout with the published copy of
the project. It names that copy in `X-Semctx-Copy` and sets
`X-Semctx-Copy-Fallback: checkout-indexing`. `X-Semctx-Checkout-Progress`
gives the progress of the index job of the checkout copy. semctl shows this as
one more partial answer, in the same places:
`the copy of this checkout is still indexing (12/40 files indexed on the
server; local sync: uploading 3/10 files), so the answer comes from the
published copy <id>`. The local sync part comes from the daemon that syncs the
checkout, and is absent when no sync of it runs. A search that left out the
checkout copy (`X-Semctx-Result-Unindexed`) says that no published copy can
answer yet, so an empty search result has a reason.

While the server restores the code graph or a file, it answers `409` with the
typed code `GraphLoading` or `FileLoading` and a `Retry-After` delay. One call
waits for that delay, bounded to 1–5 s, within a 5 s budget and the call
deadline. Restores observed in session history lasted minutes, so a longer
wait rarely ends in an answer. When a call stops waiting, the client records
the loading state for that codebase for 15–60 s. During that window, later
graph or file calls in the same MCP session or CLI process make one attempt and
fail at once. The error names the loading state. Its `next:` line tells the
agent to use `search_codebase` or `grep`, which do not need the graph, and when
to try the graph tool again. Only a successful request of the same kind ends
the window early. Metadata, catalog, and selector requests do not end it.
`current_context` does not wait for a graph restore.

A refused request reads as the reason that the server gave, then the status
and the error code, for example `You do not have access to the codebase
"Payments service". Ada owns it. (HTTP 403 Forbidden, CodebaseAccessDenied)`.
The request URL and the raw response body go only to the debug log
(`RUST_LOG=semctl=debug`). When the answer tells what to do, a `next:` line
follows, in the CLI and in an MCP tool result:

- No access to a codebase of your tenant: how to request access, with the
  portal page of the codebase when the server sends it (`portalUrl`), or that
  only the owner can share a personal codebase.
- `CodebaseNotFound`: the codebase does not exist, or it belongs to another
  tenant. The server does not confirm which. The `next:` line tells how to
  select another tenant.
- `401`: sign in again with `semctl auth login`.
- A tenant refusal: list and select a tenant with `semctl auth tenants`.
- `CodebaseNotIndexed`: run `semctl index`, or wait for the first index.
- `429`: the wait that `Retry-After` asks for.

## Grammar-native editing

The server's edit operations are planners: they resolve one qualified or
positional symbol through semctx's grammar graph, reparse and re-resolve the
proposed postimages, then return a JSON `WorkspaceEditPlan`. They never write a
repository. For example:

```sh
semctl edit rename --path src/lib.rs --line 42 --column 8 NewName > plan.json
semctl edit apply plan.json
semctl edit undo <plan-id>
```

Apply and undo use one local transaction engine. Apply checks the checkout
identity and current server graph generation. It verifies every planned path,
preimage, edit range, and expected postimage before staging the complete plan.
Open directory handles keep mutations bound to the approved checkout.
Reapplying an unchanged completed plan is idempotent. Undo requires all current
files to match the retained postimage hashes.

Each replacement verifies the bytes it displaced. Installation and rollback
never replace a target created during the swap. Edits require filesystem
hard-link support; semctl checks this before changing source files. A conflict
retains private `.semctl-*.edit` recovery directories next to affected files
and reports their paths. Inspect retained files before retrying. Directory
renames can change those reported locations. Multiple file replacements are
not globally atomic. Semctl detects writes observed before cleanup, but a
writer can still change a displaced inode through an old open descriptor after
the final check. Stop such writers when full isolation is required.

Undo history stays in the local config directory's `edit-history/` folder.
A plan-supplied formatter runs only with explicit `--run-formatter` approval.
Formatter commands, arguments, and paths are bounded to the approved plan.
Each formatter receives only a planned
postimage through standard input. Semctl captures the formatted output before
it writes any file. Prettier runs without project configuration, EditorConfig
settings, or configured plugins. These restrictions keep formatter writes
within the approved plan.

The MCP surface exposes edits as immediate actions. `rename_symbol`,
`safe_delete_symbol`, `replace_symbol_body`, `insert_before_symbol`, and
`insert_after_symbol` ask the server for its internal plan and consume it inside
the same call; callers never shuttle plan JSON through MCP. Each action is
write/destructive in the host approval UI, returns an `editId`, and can be
reversed with the hash-guarded `undo_edit` action. Read-only additions include
`list_codebases`, `current_context`, `read_source`, `search_symbols`,
`type_hierarchy`, `call_graph`, `cycles`, `unused`, and `duplicates`; existing
reference/search/outline tools expose the richer occurrence, scope, and nesting
options instead of gaining aliases.

`current_context` reports the selected checkout's opaque source identity and
lists the server's indexed copies with their exact identities, canonical flag,
revision and file count. A copy matches only when its source identity equals
the checkout's. Historical copies remain intact. The codebase's reported graph
state does not establish per-copy freshness.

MCP results use ranked snippets, attributed batch tables, language-tagged source,
and phase-first sync snapshots. Source bytes, provenance, and full diagnostics
remain in the original result. Hybrid scores are query-relative, not confidence.
A hit that the reranker ordered shows its rerank score and keeps its fused
score: `Score: 0.877 (rerank; fused 0.031)`. The rank bars use the rerank
scores when the reranker ordered every hit. When the server skipped the rerank
(`X-Semctx-Rerank: none`) or the reranker failed (`degraded`), the search adds
one `note:` line with the reason, and the hits are in their fused order.
Search source binding requires a local byte snapshot to match the ready
content-plane full-file hash, plus exact snippet bytes and supplied byte/line
coordinates in that snapshot. It does not verify semantic symbol/focus identity
or guarantee that the file stays unchanged. Changed bytes, mismatched ranges,
and unavailable verification stay distinct. Use local Read/Grep for current
locations when binding is not established. Verification does not start a reindex.

The semctl OMP adapter presents search, reference, source, and graph results in
native tool cards. Compact results show the first six matches.
The native tool header opens the complete result.
A muted badge in the native tool header shows the codebase identity.
The badge text is the display name. Canonical copies add `· canonical`.
The badge tooltip shows the codebase ID, checkout path, and copy.
A search with an index freshness warning adds an `index warning` badge to the
header. The badge tooltip keeps the original diagnostic.
Result bodies start with the match chips. The result-graph toggle trails the
chips on their last row. Match chips
use Read-style icons, path links, spacing, and independent previews. Scored
matches use small native relevance bars; unscored matches reserve no bar space.
Relevance rails sit 6 pixels from the location text.
They use a rounded track and an accent fill that eases when values change.
Native rails and MCP text bars use the same query-relative scale, not confidence.
A result set with only nonnegative scores uses the ratio to its highest score.
A result set with any negative score uses the range from its lowest to highest
score, with a 10% floor for the lowest score.
Range-bar tooltips describe position between the lowest and highest result
scores, not confidence.
When a result set has equal signed scores, a missing score, a non-finite score,
or no usable ratio, its scored matches keep a neutral native rail and `—` in the
MCP text table.
Match chips fade and rise in with a short stagger on first appearance.
Reduced-motion mode disables this result-card effect.
Hover shows rank, score, or the verification diagnostic. A fixed-size composer
indicator sits above the native composer controls. It shows one native progress
circle for producer-backed sync and embedding counts. Unknown active work uses
subtle motion that respects reduced-motion mode. Select the indicator for status,
or use `/semctl` and `/semctl details`.
`/semctl graph` opens a native OMP/Tern popup card. The default overview
includes indexed files, directories, projects, imports, and resolved symbol
bindings. Native dots support individual hover and selection. Group and node
controls expose supplied relationships and metadata without a model turn.
The overview title has the checkout name below it. `Partial graph` and
`Relationship layers loading` are native badges. The line under the map shows
group and route counts. A right-aligned hint tells you to select a dot.
Graph drawings sit in a soft canvas well and are centered in it.
Uncolored dots use a soft neutral tone. Every dot has a thin ring in the canvas
color that separates it from links. A hovered dot grows slightly.
Links are thin, low-contrast lines.
Containment and project-association routes stay faint until selected or hovered.
In the compact popup, arrowheads appear only on links of the selected or
hovered node.
The compact toolbar uses native icons. Grouped analysis tabs and diagnostics
share a stable viewing area. Switching views preserves the selected node.
Shared graph colors identify the same source consistently across graph views.
Validated concepts also color match chips. Source-directory colors fill gaps
without claiming semantic similarity.
Concept groups use Markdown documentation from the local checkout.
Document titles name the groups. Explicit file paths and distinctive identifiers
connect documentation to catalog files. Reference and folder evidence can extend
an assignment. Broad index documents and ambiguous mentions do not seed concepts.
The map keeps source-directory groups where the evidence is insufficient.
Group details name the source document. Group labels distinguish projects with
the same directory names.
This step reads local files. It makes no embedding requests or model calls.
The client cannot retrieve the server's stored embedding vectors.

Concept map is the default layout for new profiles.
It combines documentation concepts, lexical term vectors, and recorded links.
The overview arranges groups in regions: documentation families first, then
groups that share a home folder (such as `hv/`), then linked groups with shared
identifier terms. Each region is one island, and the islands do not overlap.
Force also uses shared terms and family cohesion.
Term frequency and inverse document frequency weight paths, labels, and resolved
symbol names. Classical multidimensional scaling supplies stable coordinates.
The vectors are not the server's semantic embeddings.
Position does not prove a relationship or indicate confidence.
Input order does not change geometry.
Activity, selection, indexing state, scores, and theme do not move nodes.
Each group shows up to three key terms: identifier terms that are frequent in
the group and rare in the other groups.
Concept map and Force can draw soft tinted territories.
Documentation families have a solid border; home-folder regions have a dashed
border. Without regions, shared terms can name lexical families. A territory is
omitted if it would cover an unrelated node or most of the canvas. Compact
popups hide territory labels.
Radial, Layers, and Components draw no territories.
Overview group dots scale with member count.
Aggregated group routes use four weight tiers.
Each higher tier makes a route thicker and more opaque.
The folded remainder is a hollow dot in the lower right corner without routes.
In Radial, isolated nodes sit on one outer ring around the largest map when that
map has at least three nodes and every other component is smaller.
That ring does not show a distance. An isolated node has no recorded relation.
Ungrouped result graphs keep their previous dot sizes.
Nodes keep their identity across layout changes and refreshes.
They glide to new positions when geometry changes.
Routes and territories fade in after nodes settle. A refresh with the same
geometry does not replay the fade.
Dots arrive with a short staggered scale-in.
Labels fade in after their dot.
Reduced-motion mode and Motion Off disable these graph effects.
Tern owns transitions. The graph does not use SVG images or a web viewer.
`/semctl graph live` toggles a native live overview popup. The popup shows a
compact project map, observed request counts, and producer-backed progress.
The popup title is `Project map`. A subline shows `N files · M groups`.
A warning icon after the subline marks a partial map.
While some files are pending, processing, failed, or unreported, a slim stacked
indexing bar shows `N% ready`. This value is the ready share of the files that
report a catalog state. The bar tooltip shows the exact counts. The bar is
hidden when every reported file is ready.
The drawing fits the popup without stretching routes. The group inspector sits
beside the map when it fits, and below the map in narrow panes.
With no selection, a one-line legend explains that each dot is a group sized by
its files and that line weight shows links. It names the drawn territory kinds
only when territories are drawn. The popup hides while the full graph page is
open and returns unchanged when the page closes.
The `Most links:` chips select the individual groups with the most cross-group
links. The folded remainder does not compete with individual groups.
The small popup shows two chips; medium and large popups show three.
The chips are hidden while the group list is open.
The group list follows the map regions, with a heading per region.
In small and medium popups, the open group list replaces the drawing. Select
`Back to map` to return. In the large popup, the list scrolls beside the map
below its heading.
Select the grip at the upper left to enlarge the popup.
Shift+click makes it smaller. Both controls wrap through the three sizes.
Double-click the title to switch between small and large.
Tern does not expose continuous drag-resize events.
The popup size is saved per OMP profile.
Group rows show small stacked indexing bars only while some files are not ready.
The popup footer uses one row for a fixed progress ring, a percentage, a separate
warning badge, and request counters.
The counters show `↑` for sent requests and `↓` for returned requests.
Percentage digits animate when motion is allowed.
Producer phases stay in tooltips. The footer identifies loading relationship
layers and failed refreshes that leave the previous map on screen.
The warning badge appears only for a current problem.
It sits beside the ring in its own space.
The live popup and graph page show a native spinner and a shimmer label while
the first map loads. Refresh buttons show a native spinner during a refresh.
The graph page footer uses a native spinner while loading or working.
Reduced-motion mode and Motion Off use static icons, labels, and percentage digits.
Available structure stays visible while embeddings or relationship layers are
incomplete. A small status pip at the lower right of a dot shows the catalog
embedding state. A failed pip uses the error color. A processing pip uses the
accent color. A pending pip is hollow. Status pips use catalog evidence;
aggregate progress does not invent per-file activity.
On an overview group dot, the failed pip gets stronger as the failed share of
members grows: below 25%, from 25% to 60%, and above 60%.
The group dot tooltip states the failed share.
A failed refresh retains the last available map.
The popup's `Diagnostics` disclosure retains the full request error.
Compact hover text does not replace the diagnostic.
Overview group rows show a compact native stacked meter for catalog indexing
states: ready, processing, pending, failed, and unknown.
Exact counts stay in the tooltip.
Hosts without meters retain the text summary.
Typing, refreshing, and closing preserve the composer draft and focus.
The popup uses the extension APIs in stock OMP. No OMP patch is required.
The appearance icon opens compact native controls for layout, colors, detail,
labels, link contrast, motion, and popup size.
Concept map, Force, Radial, Layers, and Components provide different views.
Changes update the live popup and project page immediately.
Color choices apply to all graph views.
Preferences are saved per OMP profile. Existing layout choices remain unchanged.
System reduced motion always takes priority.
Graph-based feed results expose compact diagrams inside the native disclosure.
Match lists offer a graph icon that groups supplied matches by file and codebase.
Result chips wrap into compact rows and retain file directories.
Linked filenames open the checkout file. Tooltips use compact identity, score,
and state summaries; existing details retain the complete evidence.
Expanded snippets highlight reported match locations without asserting that
the current checkout matches the indexed source.
The adapter reads bounded, typed `_meta.semctlDisplay`
metadata. It does not parse transcript Markdown or change model-facing content.
The original MCP transcript, errors, approvals, and cancellation remain intact.
The extension adapts the native presentation hooks on OMP's existing MCP tools.
Tern supplies native elements and surface-scoped styles. Plain terminals retain
the stock MCP output and compact text status.
A cached overview supplies shared concept colors.
Result-card presentation makes no extra source fetches.
Overview concept discovery reads bounded Markdown files from the local checkout.
It makes no extra network searches or embedding calls.
The adapter does not automatically combine calls or establish token savings.
See the [plugin documentation](plugins/semctx/README.md) for limits.

Every read-only MCP tool call ends within one deadline. The default is 25
seconds, below the 30 seconds after which Oh My Pi ends an MCP request. Set
`SEMCTX_TOOL_DEADLINE_SECS` to change it. A value from 5 to 600 applies as
given, a smaller or larger value is held to that range, and `0` or an
unreadable value means the default. Inside the deadline, a request that meets a
gateway failure or a refused connection is sent once more after one second, and
only when it only reads. A call that has no answer in time returns an error
result that names the cause and the next step. A retrieval call also waits at
most 5 seconds for a first index before it reports that the index is still
running. The edit actions have no deadline: a limit that fired after the files
changed would report a failed edit that was applied.

The `index_codebase` tool does not wait for the first index. It registers the
codebase, starts the scan and upload in the background, and returns at once with
the codebase id and the path. The `sync_status` tool reports the first-index
phase: registering, syncing, embedding, ready, or failed. It reports the latest
local scan/upload step when available. `semctl daemon status` exposes the same
local phase and step for each checkout. Do not depend on a fixed line layout.
Status separates current local work, persisted catalog totals, and the last
recorded server job. Missing server counters are unknown; named reported counts
are not a processed/total completion ratio. A completed or zero-file job does not
establish checkout freshness. Inspect and correct a first-index failure before
calling `index_codebase` for the same path to retry. Active local checkouts use
their watcher and periodic reconciliation.

### Coming from the old `semctx` CLI

The first `semctl install` automatically retires a previous `semctx` install: it
migrates your config + credentials to `~/.config/semctl`, removes the old binary
and its PATH entry, and re-points the Claude Code / Codex plugin at semctl's
source (the plugin itself stays the same). A `cargo install`'d `semctx` is left
for you to remove with `cargo uninstall semctx-cli`.

## Shared local daemon

`semctl mcp` can serve its session from one shared local process instead of
serving it in the process the host started. One daemon serves every MCP session
of one operating-system user and one configuration directory. It keeps one
filesystem watcher, one reconcile queue, one scan cache, and one HTTP connection
pool per checkout, however many sessions use that checkout. Nothing changes at
the MCP tool boundary: the host still launches `semctl mcp`, and that process
becomes a byte pump between the host and the daemon.

A failed background sync retains pending changes and retries after 5 seconds.
Repeated failures double the delay up to 60 seconds. A complete sync resets the
delay. Retries continue when `SEMCTX_MCP_RESYNC_SECS=0` disables periodic sync.
Explicit index requests run immediately. `semctl daemon status` reports the
remaining retry delay for each checkout.

A background sync with no local change sends no manifest. After the scan, the
sync compares the manifest with the last manifest that the server accepted for
the checkout, and sends it only when it is different. It sends the manifest
again when that acceptance is older than 10 minutes, so the server cannot keep
another state for longer than that. The first sync of a session, an explicit
index request, a new codebase binding, and the first sync after a pause (see
below) always send the manifest. The sync reads the Git status with
`git --no-optional-locks status`, so it never writes the Git index, and the
watcher ignores the own modification of a directory. In 0.4.6 and earlier,
these two behaviors started the next sync about every 1.3 seconds on Windows:
the Git status of a sync rewrote the index, and Windows reported the change of
`.git`.

A refused background sync does not retry. When the server answers
`404 CodebaseNotFound` or `403 CodebaseAccessDenied` for the codebase of the
checkout, semctl drops the cached codebase of the checkout and looks the
checkout up once, by source id when the server reports `codebase-versions`. The
lookup finds only a codebase of the signed-in account, and the background sync
never registers one. When the lookup finds another codebase, the sync continues
there. When it finds no other codebase, or the server answers another `403`, the
sync stops. `semctl daemon status`, `sync_status`, and `current_context` report
the reason and the next step, for example `semctl index <path>` to index the
checkout for the signed-in account. The sync starts again after a new
`semctl auth login`, a new cached codebase for the checkout, or a call of
`index_codebase`.

`SEMCTX_MCP_DAEMON` selects the role of a `semctl mcp` invocation:

| Value | What it does |
| ------------------ | ----------------------------------------------------------------------------------------------------------- |
| `auto` (default) | Attach to the daemon, start one when none is running, and serve the session in this process when that fails. |
| `off` | Serve the session in this process, as every earlier version did. |
| `require` | Attach to the daemon, start one when none is running, and exit with status 1 when that fails. |

On Windows, a daemon that `semctl mcp` starts must belong to no job object
before it opens the shared endpoint. The client asks Windows to release the
daemon from the client's jobs. A job that forbids breakaway blocks that
request, and an ancestor job can keep the daemon even when the request
succeeds. The daemon rejects membership in any job, including a job that would
not end the daemon, because Windows offers no simple way to read an ancestor
job's limits. When the daemon still belongs to a job, `auto` serves this
session in its own process and `require` reports the startup failure. Clients
in a job can still attach to an existing daemon. Closing one client's job must
not end other clients' sessions.

Some hosts run every process in a job that forbids breakaway. To share one
daemon there, run `semctl daemon run` yourself as the same user and with the
same configuration as the clients, from a process whose lifetime you control.
A daemon started by hand skips the job check, and clients attach to it.

Two commands inspect and end a running daemon:

```sh
semctl daemon status        # version, pid, uptime, sessions, permits, checkouts, their first-index phase, and the progress of a running sync
semctl daemon status --json # the same facts as one JSON object
semctl daemon stop          # end every session and exit
```

Both exit with status 1 and report `no daemon is running for this
configuration` when no daemon answers. A daemon also exits by itself after ten
minutes with no session.

A running daemon keeps its loaded executable while it serves a session. It
checks its executable file every 30 seconds. After an on-disk update, such as
`semctl upgrade`, it exits as soon as its last session ends, and the next
`semctl mcp` starts a daemon from the new executable. Existing sessions keep the
old version until the host reconnects them. To switch at once, run
`semctl daemon stop` and reconnect the host's MCP sessions.

On Windows, the daemon and its Git probes use `CREATE_NO_WINDOW`: redirecting
standard streams alone does not prevent Windows from allocating a console for
each probe. Git source-policy checks skip the separate exclusion-path query when
the complete resolved configuration proves `core.excludesFile` is absent.
Explicit values still use Git's path expansion and participate in policy
fingerprints; ignore-source identity and byte checks remain in place.

| Env                            | What it sets                                                                                   |
| ------------------------------ | ---------------------------------------------------------------------------------------------- |
| `SEMCTX_DAEMON_IDLE_SECS`      | Seconds with no session before the daemon exits. Default 600; `0` exits with the last session.  |
| `SEMCTX_DAEMON_AUTO_UPDATE`    | `0` keeps an idle daemon running after its executable is updated on disk. Default on.          |
| `SEMCTX_DAEMON_SCAN_PERMITS`   | Concurrent checkout scans. Default: half the available CPUs, at least 2 and at most 8.          |
| `SEMCTX_DAEMON_UPLOAD_PERMITS` | Concurrent upload requests across every checkout. Default 8.                                    |
| `SEMCTX_DAEMON_REMOTE_PERMITS` | Concurrent remote requests from tool calls. Default 64.                                         |

Each permit override is clamped to the range 1 to 1024.

A daemon inherits the environment of the client that started it, minus the
seven per-session variables (`SEMCTX_TOKEN`, `SEMCTX_SERVER`, `SEMCTX_TENANT`,
`SEMCTX_CODEBASE`, `SEMCTX_MCP_RESYNC_SECS`, `SEMCTX_TOOL_DEADLINE_SECS`,
`SEMCTX_MCP_UPDATE_CHECK`). Every
later session of that daemon therefore runs with the first client's proxy
settings, its `PATH`, which decides which formatter an edit runs, and its Git
configuration variables, which decide which rules a source policy reads. Run
`semctl daemon stop` to change any of them: the next `semctl mcp` client starts
a daemon with its own environment. The daemon's working directory is not
inherited; each session carries its own in its attach request.

The endpoint and the daemon log live in the same place on each platform:

| Platform | Endpoint                                                             | Log                                     |
| -------- | -------------------------------------------------------------------- | --------------------------------------- |
| Linux    | `$XDG_RUNTIME_DIR/semctl/<id>.sock`, else `/tmp/semctl-<uid>/<id>.sock` | `<same directory>/<id>.log`             |
| macOS    | `$TMPDIR/semctl/<id>.sock`, else `/tmp/semctl-<uid>/<id>.sock`         | `<same directory>/<id>.log`             |
| Windows  | `\\.\pipe\semctl-<id>`                                                 | `%LOCALAPPDATA%\semctl\daemon-<id>.log` |

`<id>` is a hash of the configuration directory, the build version, and the
user. A new version therefore starts its own daemon and never attaches to a
daemon of another version.

On Unix the runtime directory and the socket are owner-only, semctl refuses a
runtime directory it does not own or one that carries group or other permission
bits, and the daemon checks each peer's user id before it reads a handshake. On
Windows the pipe carries a security descriptor that grants the current user's
SID alone, the first instance of the pipe name is the election, and the client
opens the pipe at identification level so the server cannot impersonate it.
Secrets travel only inside the handshake body: no token appears in an endpoint
name, a command argument, a log line, or status output.

The full shared-daemon lifecycle suite is Unix-only. Native Windows regressions
cover rejected startup in breakaway-denied and nested jobs, standalone
fallback, attachment to an existing daemon, console-free Git probes, and
source-policy syncing. Startup that survives its client's job needs a process
outside Cargo's job, so that case runs only from the test binary directly (see
`tests/daemon_windows_jobs.rs`). Windows named-pipe startup, MCP
initialization, tool listing/calls, and client EOF have also been
smoke-tested. The macOS daemon path remains compile-checked without runtime
measurements.

### One version syncs a configuration

Each semctl version sends the file set that its own file rules select, and the
server deletes each file that a manifest leaves out. Two versions that sync one
checkout therefore delete each other's files on every sync. One daemon runs for
each version, and an old session keeps an old daemon alive after an upgrade, so
only one version may sync the checkouts of one configuration directory.

The file `sync-owner.json` in the configuration directory names the version
that owns local sync and the executable that it runs from. Before each sync, a
daemon, a `semctl mcp` process that serves its own session, and `semctl index`
apply these rules, in this order:

1. A process whose executable file was replaced on disk, for example by
   `semctl upgrade` or by an installer, does not sync again.
2. A process of the recorded version syncs.
3. A process of a newer version than the record takes the record and syncs.
4. A process of an older version takes the record only when the recorded
   executable is gone, or when it runs from the recorded path (a downgrade in
   place). Otherwise it does not sync.

So the newest installed version wins. A downgrade works when the older version
replaces the newer executable at the same path, or when the newer executable
is removed: rule 1 stops the processes of the newer version, and rule 4 lets
the older version take the record. Ownership never goes back to an old process
on its own while the newer version stays installed, because an old process
that an open session keeps alive cannot tell itself apart from a deliberate
downgrade, and a wrong guess deletes indexed files.

A process that does not sync keeps serving its sessions. It checks the rules
again every 10 seconds and syncs again when they let it. `semctl daemon
status`, `sync_status`, and the daemon log report the pause, the owner, and the
next step, usually to restart the agent session so that it runs the installed
version. `semctl index` reports the same reason and exits with status 1.

Versions 0.2.0 to 0.4.6 cannot read the record. When a newer process syncs for
the first time, and every 5 minutes after that, it asks the daemon of each of
these versions for the same configuration to stop (`semctl daemon stop`). The
stop also ends the sessions of that daemon, and their hosts start `semctl mcp`
again from the installed executable. `semctl upgrade` sends the same request
after it installs a new version. A `semctl mcp` of these versions that serves
its own session (`SEMCTX_MCP_DAEMON=off`, or the fallback of `auto`) has no
endpoint: restart its agent session.

## Updating

```sh
semctl upgrade
```

For a binary installed the standard way (the install script), `upgrade` downloads
the latest release and self-replaces in place. If `semctl` was installed with
`cargo install`, it's cargo-managed — `upgrade` detects that and tells you to
re-run `cargo install … --force` instead of clobbering it. In both cases,
`upgrade` refreshes each installed integration through the same update path as
`semctl install`. This refresh can update hooks, skills, and MCP configuration.
The refresh also runs when the binary is already current. It does not install or
remove an integration. After `upgrade` installs a new version, it asks the
daemons of semctl 0.2.0 to 0.4.6 to stop, because they cannot hand local sync
to the new version (see [One version syncs a
configuration](#one-version-syncs-a-configuration)).

Release maintainers must run an asset rebuild from the existing version tag.
The workflow refuses a rebuild when the selected commit differs from that tag.
Publication verifies the tag again before it uploads assets.

## Configuration

Config lives at `~/.config/semctl/config.toml` (credentials in a sibling
`0600 credentials.json`); `XDG_CONFIG_HOME` overrides the base. A non-secret
`installation-id` in the same directory lets the server distinguish concurrent
local checkouts without receiving a host name or local path. Local codebases are
mapped by canonical checkout path, not guessed from Git remote or folder name:
servers without project-key support keep separate checkout slugs. Servers with
project-key support decide project membership from complete remote identities.
Ordinary checkout paths retain their existing source IDs. Native paths with
invalid UTF-8, the Unicode replacement character, or a literal Unix backslash
receive lossless source IDs and cache keys. Old ambiguous cache entries do not
authorize a checkout or reuse its single-manifest codebase. These paths require
indexing again because the old encoding could identify another checkout. An older
`~/.config/semctx/` install remains readable.
Legacy credentials migrate when their JWT issuer matches the configured server's
advertised authority. Credentials without that evidence require a new login.

Each stored login records its resource server, authentication authority, and
generation. Requests refuse credentials from another server. A server override
therefore needs a login for that server, or an explicit `SEMCTX_TOKEN` for the
invocation. Refresh tokens remain bound to the authority that issued them.
Login, logout, refresh, migration, and purge share one state lock. The non-secret
`.semctl.state.lock` and `.semctl.state.generation` files remain in the config
base after purge. They prevent pending operations from restoring cleared login
state. Blank server flags and environment values fall through to the next
configured source.

The codebase cache of `config.toml` belongs to one account. A login of another
account clears it, because a codebase id that one account may sync is stale for
another. A login of the same account keeps it.

`sync-cache/` stores non-secret per-checkout content hashes of the last scan.
Every scan reads and hashes current file bytes. Equal file sizes and timestamps
never prove unchanged content. Source contents are never written to this cache,
and `semctl uninstall --purge` removes it with the rest of the semctl config
directory.

A sync of a Git checkout uploads Git's view of the working tree, which is the
file set of the server's pull of the same commit. This is every tracked file,
also a hidden file or a file that an ignore rule matches, and every untracked
file that no Git exclusion matches (`.gitignore`, `.git/info/exclude`, and
`core.excludesFile`). The sync asks Git for this list (`git ls-files`), and the
file watcher asks Git (`git check-ignore`) whether a changed file is in it. A
change that only Git's index records, such as `git add --force` of an ignored
file, waits for the next periodic sync.

A sync of a Git checkout skips each nested repository and linked worktree, as
Git does. A nested directory with its own `.git` file or directory is another
checkout, so its files never enter this checkout's upload.

A folder that is not a checkout, such as a folder of several repositories,
indexes all of them by its own rules: `.gitignore` files, and `.semctlignore`
files (the legacy `.semctxignore` name remains supported) with Git ignore
syntax. Only these ignore files exclude a file. No built-in name excludes a
file: no build directory of a language (such as `target/` or `node_modules/`),
no hidden file, and no lock file. These ignore files have no effect in a Git
checkout, because the server's pull does not read them. A folder uploads
everything its ignore files allow, and the server decides which files are
build output. A sync aborts when any effective exclusion source cannot be read or
changes during the scan. This includes Git global exclusions, included
configuration, and worktree `info/exclude` files.

No rule looks at file content. Generated, minified, lock, empty, and binary
files are uploaded like other files, and the server ranks them for both copies
alike. A server that does not report the `binary-content` capability stores
uploads as text only, so semctl does not offer it a binary file. Both copies
leave out a file larger than 16 MiB.

| Setting         | Flag         | Env               |
| --------------- | ------------ | ----------------- |
| Server base URL | `--server`   | `SEMCTX_SERVER`   |
| Active tenant   | `--tenant`   | `SEMCTX_TENANT`   |
| Active codebase | `--codebase` | `SEMCTX_CODEBASE` |

Login clears the previous account's tenant and automatically selects a sole
membership. Tenant selection applies only while that login remains current.
If a saved tenant later becomes
invalid, an authenticated request repairs it the same way and retries once.
Explicit `--tenant` / `SEMCTX_TENANT` overrides are never replaced; with
multiple memberships, run `semctl auth tenants` in an interactive terminal to
pick by number, or choose non-interactively with
`semctl auth tenants --switch <slug>`.

With nothing configured, `semctl` talks to the hosted server at
`https://semctx.napbat.ca`.

### Agent integration data flow

The MCP server sends retrieval queries and opted-in repository content to the
configured semctx server. When trusted Claude/Codex hooks or the native Oh My Pi
extension are enabled, retrieval-shaped user prompts are also sent to `semctl
hook` for a bounded, best-effort candidate search. The OMP extension runs
in-process but delegates retrieval, authentication, and nudge state to the
`semctl` subprocess. Graph views are native OMP/Tern components, with no graph
HTTP listener, browser launcher, or viewer asset route. The subprocess owns
requests to the configured server. Set
`SEMCTX_HOOK_DISABLE=1` to disable all hook behavior,
`SEMCTX_HOOK_DISABLE_EVENTS=PostToolUse,SubagentStart` to disable the named
events, or `SEMCTX_NUDGE_DISABLE=1` to disable only shell-search reminders.
Every hook copy names only the MCP tools that the host's session lists. The
tool events stay local where they can: a path rescue asks the running daemon
for the indexed files of the checkout, and reads the server's file catalog
only when no daemon keeps it. A caller notice after an edit asks the server
for the outline and the callers, and caches the counts for the session.

Observed semctx use cools further reminders for the active prompt. A new prompt
or context reset re-arms guidance immediately; within one prompt, three
consecutive broad built-in searches re-arm it by default. Tune that streak with
`SEMCTX_NUDGE_REARM_BROAD`, and tune the existing escalation ladder with
`SEMCTX_NUDGE_GRACE`, `SEMCTX_NUDGE_COOLDOWN`, and `SEMCTX_NUDGE_MAX` (default
cap: four successful nudges per clear/compact segment).

## Development

Run `mise install` to install the repository's Rust, Bun, Python, nextest, and
prek tools. Install a POSIX shell and PowerShell 7 for the bootstrap tests. Run
`prek install` once to install the pre-push hooks: the format check, Clippy, and
the source policy (`scripts/check_policy.py`).

Before you report a change as complete, run the checks of the areas that it
reaches:

```sh
mise run check-changed
```

Before a merge, run every check. CI runs the same checks, and runs Clippy, the
documentation build, and the Rust tests on Linux, Windows, and macOS:

```sh
mise run ci
```

[`AGENTS.md`](AGENTS.md) lists each check and the area it covers.

The installer test runs the `sh` and `pwsh` installer cases for each shell that
is installed. It skips a missing shell and reports the skip. CI runs `sh` on
Linux and `pwsh` on Windows. Use `--shell all` to require both shells.

`plugins/semctx/` is the shared plugin root for every supported coding agent.
Its `.mcp.json` declares the MCP server once: Claude/Codex reference it, and OMP
discovers it in linked and npm-installed packages. Its
`skills/codebase-retrieval/` has one physical source. Claude/Codex consume the
shared hook manifest; OMP loads `adapters/omp/index.ts`, which maps native
lifecycle events onto the same `semctl hook` wire contract. See
[`plugins/semctx/README.md`](plugins/semctx/README.md) for native MCP presentation
and host ownership. Do not copy or symlink shared skills.

The deterministic hook and OMP-extension cases run under the normal Rust and Bun
test commands.

`tests/hosts/` runs each supported coding agent (OMP, Claude Code, and Codex)
with the plugin from this checkout and the `semctl` that Cargo builds from it.
Each host talks to a local scripted model, so a session is deterministic and
offline. `semctl` runs logged out against an unreachable server. The tests read
its decisions from the `SEMCTX_HOOK_TRACE` file. One scenario list runs on every
host. Each host adapter in `tests/hosts/hosts.ts` maps the scenarios to that
host's native tool calls. These tests are slow, so CI does not run them. Run
them locally:

```sh
SEMCTX_HOST_INTEGRATION=1 mise exec -c "bun test tests/hosts"
```

Without `SEMCTX_HOSTS`, the suite skips a host whose CLI is not on PATH.
`SEMCTX_HOSTS=omp,claude` selects hosts, and a selected host whose CLI is
missing fails. `SEMCTX_HOST_COMMAND_<ID>` replaces a host's launch command, for
example `SEMCTX_HOST_COMMAND_CODEX="bun x @openai/codex"`.

To add a host, add an adapter to `HOST_ADAPTERS` in `tests/hosts/hosts.ts`. If
the host speaks a new model API, also add a wire format to
`tests/hosts/model_server.ts`.

`SEMCTX_HOOK_TRACE=<file>` also helps with host debugging. Each `semctl hook`
run appends one JSON line with the event, host, tool name, session id,
decision, and whether the hook emitted context. A path appears only as a short
one-way hash. A trace line never contains prompt text, tool input, or context
text. `semctl hook stats` summarizes a trace: how often each event fired, and
how often the agent followed through, such as a semctx call after a reminder.

To record fresh Codex, Claude, and OMP tool-event traces for the model-level
golden prompts:

```sh
python3 scripts/run_skill_evals.py --host all
```

CI (`.github/workflows/ci.yml`) installs the current stable Rust toolchain and
runs these checks. Use the same Rust version for local checks. New stable
releases can add Clippy lints. Clippy uses `pedantic`. Warnings, including broken
doc links, fail the build.

Releases are cut by **bumping the version**: set a new `version` in `Cargo.toml`
(e.g. `0.1.0` → `0.1.1`) and push to `main`. `.github/workflows/release.yml`
detects the new version, builds the per-platform binaries, and publishes them as
release `v<version>` after the shared CI gate passes for the same commit. The
release tag points to that commit. `semctl upgrade` then picks it up. Pushes that
do not change the version are a no-op.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this project by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
