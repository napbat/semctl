# semctl Operational Reference

This document records the protocol headers, retry windows, sync guarantees,
daemon isolation rules, and edit transaction contracts of `semctl`. For
installation, quick start, and daily usage, see [`README.md`](../README.md).

## Partial answers, loading windows, and error guidance

### Partial graph and copy-fallback headers

The semctx server can return a partial answer to a graph or search request. It
sets `X-Semctx-Graph-State: partial`, names the cause in
`X-Semctx-Graph-Invalidation`, and reports the repair state in
`X-Semctx-Graph-Repair`. `semctl` keeps the answer without retrying and reports
the cause:

- `semctl graph` and `semctl search` print the answer on stdout and write one
  `warning:` line per partial answer on stderr (`RUST_LOG` does not suppress
  it).
- MCP tool results include an extra text block (`note: the graph answer is
  partial (<reason>); …`). Results served through the shared daemon include the
  same block; error results do not.
- `semctl hook` suppresses partial-answer notices because its stdout is JSON
  model context and its search hits are candidates only.

When `X-Semctx-Graph-Repair` is `none` (such as `providers-unavailable` or
`flow-truncated`), retrying produces the same result. When it is `pending`
(such as `providers-loading`), a later call can return more complete results.

Each checkout has its own copy of the codebase. Until that copy publishes an
index, the server answers reads from the published copy of the project and sets
`X-Semctx-Copy`, `X-Semctx-Copy-Fallback: checkout-indexing`, and
`X-Semctx-Checkout-Progress`. `semctl` reports this as a partial answer,
including live local sync progress from the daemon when a sync is active. When
`X-Semctx-Result-Unindexed` is set, search reports that no published copy can
answer yet.

### `409` graph and file loading backoff

When the server is restoring the code graph or a file, it returns HTTP `409`
with typed error code `GraphLoading` or `FileLoading` and a `Retry-After`
delay. A single call waits for that delay, bounded to 1–5 seconds, within a
5-second budget and the call deadline.

If the restore does not finish within that wait, the client records the loading
state for that codebase for 15–60 seconds. During that window, later graph or
file calls in the same MCP session or CLI process attempt once and fail
immediately with a `next:` line suggesting `code` with `search(...)` or
`repo.grep(...)` (which do not require the graph) and when to retry graph
lookups. Only a successful request of the same kind clears the window early.
Metadata, catalog, and selector requests do not clear it, and `semctl inspect
context` never waits for a graph restore.

### Refused requests and `next:` actions

A refused request displays the server's reason followed by the HTTP status and
error code (for example `You do not have access to the codebase "Payments
service". Ada owns it. (HTTP 403 Forbidden, CodebaseAccessDenied)`). Request
URLs and raw response bodies go only to debug logs (`RUST_LOG=semctl=debug`).
Actionable errors include a `next:` line in both CLI and MCP output:

- `403 CodebaseAccessDenied` — how to request access (with `portalUrl` when
  provided), or a note that only the owner can share a personal codebase.
- `404 CodebaseNotFound` — the codebase does not exist or belongs to another
  tenant; tells how to switch tenants.
- `401` — sign in again with `semctl auth login`.
- Tenant refusal — list and select a tenant with `semctl auth tenants`.
- `CodebaseNotIndexed` — run `semctl index` or wait for the first index.
- `429` — wait for the `Retry-After` duration.

### Search reranking and source binding

CLI search renders ranked snippets, attributed tables, and language-tagged
source. Hybrid scores are query-relative, not confidence values. Reranked hits
show both scores (`Score: 0.877 (rerank; fused 0.031)`), and rank bars use the
rerank score when every hit was reranked. If the server skipped reranking
(`X-Semctx-Rerank: none`) or degraded it (`degraded`), output adds a `note:`
line and keeps fused order.

Search source binding verifies that a local byte snapshot matches the indexed
full-file hash and the exact snippet bytes and coordinates. It does not prove
semantic symbol identity or prevent subsequent edits. Changed bytes, mismatched
ranges, and unavailable verification stay distinct, and verification never
triggers a reindex.

`semctl inspect context` reports the selected checkout's opaque source identity
and lists server copies with their exact identities, canonical flag, revision,
and file count. A copy matches only when its source identity equals the
checkout's; codebase graph state does not prove per-copy freshness.

## Grammar-native edit guarantees

`semctl edit apply`, `semctl edit undo`, and the `refactor` MCP tool share one
local transaction engine (`src/editing.rs`):

- `apply` verifies checkout identity, current server graph generation, every
  planned path, preimage hash, edit range, and expected postimage before
  staging files. Open directory handles keep mutations bound to the verified
  checkout. Reapplying an unchanged completed plan is idempotent. The server
  reports the graph generation of the canonical copy only, so the plan of
  another copy rests on the other checks.
- `apply` compares every source that the plan read with a scan of the checkout
  as its last step before the commit. A changed, new, or missing file refuses
  the plan with `unsynced_checkout`. Files that the index skips, binary files,
  and the plan file itself do not count. `refactor` syncs the checkout and
  waits for its job before it plans.
- `undo` restores retained preimages from `edit-history/` in the configuration
  directory only while every current file still matches its postimage hash.
- Every swap verifies the bytes it displaced and never overwrites a file
  created during the swap. Hard-link support is required and checked before any
  write.
- On conflict, `semctl` retains private `.semctl-*.edit` recovery directories
  beside affected files and reports their paths. Multi-file swaps are not
  globally atomic; stop concurrent writers that hold open descriptors when full
  isolation is required.
- Plan-supplied formatters run only with explicit `--run-formatter` approval.
  Commands, arguments, and paths stay bounded to the approved plan, formatters
  receive planned postimages on stdin only, and Prettier runs without project
  configuration, EditorConfig, or plugins.

## Sync, cache, and authentication state

### Authentication and checkout identity

- A non-secret `installation-id` in the configuration directory lets the server
  distinguish concurrent local checkouts without receiving host names or local
  paths.
- Local codebases bind by canonical checkout path, never by guessing from a Git
  remote or folder name. Native paths containing invalid UTF-8, the Unicode
  replacement character, or a literal Unix backslash use lossless source ids
  and cache keys; plain-text cache entries for such paths do not authorize a
  checkout.
- Stored credentials bind to their resource server, authentication authority,
  and state generation. A `--server` or `SEMCTX_SERVER` override requires a
  login for that server or an explicit `SEMCTX_TOKEN`. Blank flags and
  environment values fall through to the next configured source.
- Login, logout, refresh, and purge share a lock (`.semctl.state.lock` and
  `.semctl.state.generation`). Those two non-secret files remain after
  `semctl uninstall --purge` so in-flight operations cannot restore cleared
  credentials.
- If a saved tenant becomes invalid, an authenticated request clears and
  auto-selects a sole membership and retries once. Explicit `--tenant` and
  `SEMCTX_TENANT` overrides are never replaced.

### Incremental scan cache and exclusions

- `sync-cache/` stores non-secret content hashes alongside file size, change
  time, modification time, and file id. Source contents are never written to
  the cache, and `semctl uninstall --purge` deletes it.
- A scan re-reads a file whenever any cached attribute differs, when the file
  changed within the last two seconds before the prior read, or on volumes that
  are not recognized local filesystems (NTFS on Windows, APFS/HFS+ on macOS,
  and standard local filesystems on Linux).
- On Windows, writes through a memory map that preserve size or unflushed open
  writes may not update timestamps. Delete `sync-cache/` to force the next
  `semctl index` to re-read every file.
- In a Git checkout, changes recorded only in the Git index (such as
  `git add --force` on an ignored file) wait for the next periodic sync.
  `.ignore` and `.semctlignore` have no effect inside a Git checkout because
  the server's clone does not read them.
- In a non-Git folder, sync aborts before uploading if a legacy `.semctxignore`
  file exists; rename it to `.semctlignore` and re-run `semctl index`. Sync
  also aborts if any effective exclusion source (including global Git
  exclusions, included config, or worktree `info/exclude`) cannot be read or
  changes during a scan.

## Shared local daemon internals

### Background sync, retries, and no-op suppression

- Failed background syncs retain pending changes and retry after 5 seconds,
  doubling up to 60 seconds until a complete sync resets the delay. Retries
  still run when `SEMCTX_MCP_RESYNC_SECS=0` disables periodic sync. Explicit
  index requests run immediately, and `semctl daemon status` shows the
  remaining retry delay.
- A background sync with no local changes compares its manifest against the
  last server-accepted manifest and skips sending it unless the last acceptance
  is older than 10 minutes. The first sync of a session, an explicit index, a
  new codebase binding, and the first sync after an ownership pause always send
  the manifest.
- Git probes run with `git --no-optional-locks status` so read-only checks do
  not write `.git/index` and re-trigger the watcher.
- A background sync refused with `404 CodebaseNotFound` or
  `403 CodebaseAccessDenied` drops the cached binding and looks up the checkout
  once by source id under the signed-in account. It never auto-registers a
  codebase. If no accessible codebase is found, sync stops and reports the next
  step in `semctl daemon status` until a new login, cached binding, or
  `index_codebase` call occurs.
- `semctl mcp` tool calls retry a transient gateway failure or refused
  connection once after 1 second within the tool deadline, for read-only
  operations only. A `503` with `Retry-After` is retried after that delay until
  the deadline.

### Environment inheritance and endpoint security

A daemon inherits the environment of the client that started it, minus these
per-session variables:

- `SEMCTX_TOKEN`
- `SEMCTX_SERVER`
- `SEMCTX_TENANT`
- `SEMCTX_CODEBASE`
- `SEMCTX_MCP_RESYNC_SECS`
- `SEMCTX_TOOL_DEADLINE_SECS`
- `SEMCTX_MCP_UPDATE_CHECK`
- `SEMCTX_CODE_FIXTURE`
- `SEMCTX_CODE_SIMULATE_RTT_MS`

Later sessions share the starting client's proxy settings, `PATH`, and Git
configuration variables, while carrying their own working directory in the
attach handshake. Run `semctl daemon stop` to restart the daemon with an
updated environment.

On Unix, the runtime directory and socket are owner-only; `semctl` refuses a
runtime directory it does not own or one with group/other permission bits, and
verifies peer user id before reading the handshake. On Windows, the named pipe
grants access to the current user's security identifier (SID) only, the first
instance elects the daemon, and clients connect at identification level so the
server cannot impersonate them. Tokens travel only inside the handshake body
and never appear in endpoint names, arguments, logs, or status output.

### Windows job objects and console-free probes

A daemon launched automatically by `semctl mcp` or `semctl code` on Windows
requests job breakaway and refuses to bind the shared pipe if it still belongs
to any job object, because an ancestor job's termination could kill other
clients' sessions. Under `SEMCTX_MCP_DAEMON=auto`, the caller falls back to
in-process execution; under `require`, startup fails. Clients inside a job can
still attach to an existing daemon started via `semctl daemon run`.

The Windows daemon and its Git probes spawn with `CREATE_NO_WINDOW` to prevent
console window flashing. Source-policy checks skip the separate exclusion-path
query when resolved Git config proves `core.excludesFile` is absent. Full
shared-daemon lifecycle tests run on Unix in CI; native Windows regressions
live in `tests/daemon_windows_jobs.rs` (the cross-job survival case runs only
when invoking the test binary outside Cargo's job).

### Legacy `0.2.0`–`0.4.6` daemon handoff

Versions `0.2.0` through `0.4.6` do not read `sync-owner.json`. On its first
sync and every 5 minutes thereafter (and after `semctl upgrade`), a newer
process asks any running `0.2.0`–`0.4.6` daemon for the same configuration to
stop so hosts reconnect to the installed binary. Restart any standalone
(`SEMCTX_MCP_DAEMON=off`) agent session running those versions manually.

### Release asset rebuilds

To rebuild release assets from an existing version tag via manual
`workflow_dispatch` (`rebuild: true`), select that tag as the workflow ref.
`.github/scripts/verify_release_source.py` refuses any commit that differs from
the tag and verifies the tag again before uploading assets.
