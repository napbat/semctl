# semctl

`semctl` is the command-line client for the **semctx** code-intelligence server.
It provides semantic search, exact compiler-backed code graphs, and a
programmable TypeScript/JavaScript query engine over your repositories.

One binary provides four roles:

- **Command-line interface (CLI)**: sign in, index repositories, run `code`
  programs, query the graph, read revision-pinned source, and apply verified
  symbolic edits.
- **MCP server** (`semctl mcp`): exposes `code`, `refactor`, and
  `index_codebase` to AI coding tools over stdio.
- **Shared local daemon**: serves every MCP session and `semctl code` call for
  one operating-system user and configuration directory.
- **Agent hooks** (`semctl hook`): feeds compact orientation, prompt context,
  and search guidance into supported coding agents.

`semctl` talks to semctx over HTTP and JSON and authenticates with the OIDC
(OpenID Connect) device-code flow. All indexing and retrieval run server-side,
so `semctl` links no server engine code and keeps a public dependency graph.

## Install

The bootstrap script downloads the prebuilt binary from the latest GitHub
release, verifies its SHA-256 checksum, and runs `semctl install` to place the
binary on `PATH` and wire it into installed coding tools. No Rust toolchain is
required.

**Linux / macOS** (shell):

```sh
curl -fsSL https://raw.githubusercontent.com/napbat/semctl/main/install-cli.sh | sh
```

**Windows** (PowerShell):

```powershell
irm https://raw.githubusercontent.com/napbat/semctl/main/install-cli.ps1 | iex
```

### From source

To build on a platform without a prebuilt binary, install with Cargo (requires
a [Rust toolchain](https://rustup.rs)):

```sh
cargo install --git https://github.com/napbat/semctl --locked semctl
```

### Quick start

```sh
semctl install      # interactive checklist of coding tools to integrate
semctl auth login   # OIDC device-code sign-in
semctl index        # register and sync the current repository
```

## Programmable `code` tool

The `code` tool (and `semctl code` CLI subcommand) evaluates a short, read-only
TypeScript or JavaScript program in an embedded sandboxed QuickJS
Read-Eval-Print Loop (REPL) against the compiler graph and the local working
tree. An agent batches several symbol lookups, graph traversals, semantic
searches, and JavaScript filters into one call within a single token budget
(default `3,000` tokens; clamped to `400..=32000`).

```sh
# Find callers and non-test implementations in one round trip
semctl code '
  find("Client::send").callers().not("tests");
  find("Handler").impls().not("tests").sigs();
'

# Read a program from stdin and emit structured JSON
semctl code - --budget 6000 --json < query.ts
```

Key primitives exposed in the REPL:

- `find(...queries)` — exact symbol name, file/line/directory path, literal or
  regex search, or semantic search by meaning.
- `symbols(query, opts?)`, `search(query, opts?)`, `at(path, line, col?)`,
  `changed(rev?)`.
- `reaches(from)`, `flowsInto(to)`, `flowsBetween(from, to)` — value-flow
  analysis.
- `repo.*` — `unused`, `cycles`, `duplicates`, `imports`, `externalLinks`,
  `symbolEdges`, `projects`, `domains`, `codebases`, `status`, `files`, `tree`,
  `read`, and `grep`. `repo.status()` describes the copy of this checkout and
  its sync state, and it also answers during a first index.
- `plan.rename(target, newName, opts?)`, `plan.delete(target, opts?)` — a
  preview of a refactoring: whether it applies, why not, the uncertain sites,
  the files, and the diff. One program can ask for 16 plans.
- Chainable `Places` navigators: `.callers()`, `.callees()`, `.refs()`,
  `.impls()`, `.members()`, `.parent()`, `.importers()`, `.imports()`,
  `.tests()`, `.supertypes()`, `.subtypes()`, `.hierarchy()`, `.callGraph()`,
  `.pathTo()`, plus `.in()`, `.not()`, `.kind()`, `.filter()`, `.first()`,
  `.lines()`, `.sigs()`, `.body()`, and `.around()`.

Call `help()` inside a `code` program to print the complete `.d.ts`
declarations. Pass `--fixture <path>` (or `SEMCTX_CODE_FIXTURE`) to run `code`
offline against an exported JSON graph fixture.

## Coding-agent integrations

`semctl install` wires `semctl` into eight supported hosts. Run it with no
arguments for an interactive checklist, or pass host ids (`--only` removes
unnamed hosts; `--all` and `--none` toggle every available host):

| Host | `install` id | Integration |
| --- | --- | --- |
| Claude Code | `claude` | Marketplace plugin: MCP server (`code` preloaded), `codebase-retrieval` skill, and lifecycle hooks. |
| Codex CLI | `codex` | Marketplace plugin: MCP server, skill, and lifecycle hooks (run `/hooks` in Codex to trust hooks). |
| Oh My Pi | `omp` | Native extension: native `code` tool, the other MCP tools, hooks, live sync status, and `/semctl graph`. |
| Antigravity | `agy` | Plugin via `agy plugin install`: MCP server, skill, and protojson lifecycle hooks. |
| Cursor | `cursor` | MCP server configuration. |
| VS Code | `vscode` | MCP server configuration. |
| OpenCode | `opencode` | MCP server configuration. |
| GitHub Copilot CLI | `copilot` | MCP server configuration. |

Refer to [`plugins/semctx/README.md`](plugins/semctx/README.md) for the shared
plugin layout, the hook wire contract, and the Oh My Pi extension and
`/semctl graph` overview.

### MCP tools and hooks

`semctl mcp` exposes three tools:

- `code` — read-only TypeScript/JavaScript REPL over the local working tree and
  the semctx graph and search APIs.
- `refactor` — renames a declaration with every reference to it, deletes one
  that nothing uses, or undoes such a change. It is the only tool that writes
  files. It plans the change, checks every local file, writes all files or
  none, and returns the diff and an undo id.
- `index_codebase` — registers a local directory after user opt-in, starts the
  scan and upload in the background, and returns immediately with the codebase
  id.

Every MCP tool call finishes within a deadline (`SEMCTX_TOOL_DEADLINE_SECS`,
default `25` seconds, clamped to `5..=600`). A `code` call waits at most 5
seconds for a first index before reporting that indexing is still running.

When hooks are enabled, retrieval-shaped prompts go to `semctl hook` for a
bounded candidate search, and broad shell or built-in searches receive passive
guidance toward `code`. Observed semctx use silences reminders for the rest of
the active prompt; a new prompt or context reset re-arms guidance.

| Environment variable | Effect |
| --- | --- |
| `SEMCTX_HOOK_DISABLE=1` | Disable all lifecycle hooks. |
| `SEMCTX_HOOK_DISABLE_EVENTS` | Comma-separated event names to disable (for example `PostToolUse,SubagentStart`). |
| `SEMCTX_NUDGE_DISABLE=1` | Disable broad-search reminders while keeping other hooks. |
| `SEMCTX_NUDGE_GRACE` | Broad searches before the first reminder (default `2`). |
| `SEMCTX_NUDGE_COOLDOWN` | Broad searches between reminders (default `5`). |
| `SEMCTX_NUDGE_MAX` | Maximum reminders per context segment (default `2`). |
| `SEMCTX_NUDGE_REARM_BROAD` | Re-arm within one prompt after `N` consecutive broad searches (`0` disables turn cooling). |

## CLI commands

| Command | What it does |
| --- | --- |
| `semctl code <js\|->` | Evaluate a read-only TypeScript/JavaScript program against the working tree and code graph. |
| `semctl search <query>` | Run cross-domain semantic search. |
| `semctl index [path]` | Register the current Git worktree (or non-Git folder) and sync its files. |
| `semctl graph …` | Query definitions, references, callers, implementations, hierarchies, call/value-flow paths, cycles, unused symbols, duplicates, outlines, and file affinity. |
| `semctl edit …` | Plan grammar-native symbolic edits and apply or undo them locally. |
| `semctl files …` | List the file catalog (`tree`, `list`) and read revision-pinned source ranges (`read`). |
| `semctl inspect …` | Inspect detected `projects`, registered `domains`, visible `codebases`, and the effective `context`. |
| `semctl mcp` | Run the MCP stdio server (launched by the coding host). |
| `semctl daemon status \| stop` | Inspect or stop the shared local daemon. |
| `semctl install [<host>…]` | Wire or update coding-agent integrations (`--only`, `--all`, `--none`). |
| `semctl uninstall [--purge]` | Unwire integrations, remove from `PATH`, and delete the binary (`--purge` deletes config and credentials). |
| `semctl upgrade` | Update the binary and refresh installed integrations (aliases: `update`, `self-update`). |
| `semctl agents print-config <host>` | Print the MCP server entry for a host (`generic` for any other MCP host). |
| `semctl doctor` | Check login status and each host's integration state and tool count. |
| `semctl context write [path]` | Write or refresh the semctx block in `AGENTS.md` or `CLAUDE.md` from the index. |
| `semctl auth login \| logout \| whoami \| tenants` | Manage authentication and tenant selection. |

### Grammar-native editing

The server's edit operations (`rename`, `safe-delete`, `replace-body`,
`insert-before`, `insert-after`) plan edits against the grammar graph and print
a JSON `WorkspaceEditPlan`. They never modify files directly. `semctl edit
apply` verifies checkout identity, graph generation, every file preimage hash,
and that the plan read each file as it is now, before staging and swapping files; `semctl edit undo <plan-id>` restores
the retained preimages from `edit-history/` while postimage hashes still match.
The MCP tool `refactor` uses the same path for `rename` and `safe-delete`;
`replace-body` and the insertions are in the CLI only.

```sh
semctl edit rename --path src/lib.rs --line 42 --column 8 NewName > plan.json
semctl edit apply plan.json
semctl edit undo <plan-id>
```

Pass `--run-formatter` to `semctl edit apply` to approve a bounded plan
formatter. See [`docs/reference.md`](docs/reference.md#grammar-native-edit-guarantees)
for conflict recovery, hard-link requirements, and formatter isolation rules.

## Indexing and sync

- **Git checkouts**: `semctl` uploads Git's view of the working tree — every
  tracked file and every untracked file that no Git exclusion matches
  (`git ls-files`, `git check-ignore`), skipping nested repositories and linked
  worktrees.
- **Linked Git worktrees**: a linked worktree (`git worktree add`) of an
  indexed repository inherits indexing consent. On first use, `semctl` binds it
  under the main worktree's codebase and uploads only the files that existing
  copies do not hold.
- **Non-Git folders**: `semctl` uploads every file except those excluded by
  `.gitignore`, `.ignore`, and `.semctlignore`. No built-in directory or file
  name is excluded; the server classifies build output.
- **Content and size**: `semctl` never filters by file content. Both copies
  skip files larger than 16 MiB.
- **Resilience**: `semctl index` uploads files in batches, retries transient
  batch failures once, commits received files, and reports any remaining paths.
  A local `sync-cache/` avoids re-reading unchanged files on subsequent scans.

## Shared local daemon

One local daemon serves every `semctl mcp` session and `semctl code` command
for one operating-system user and configuration directory. It shares one
filesystem watcher, one scan cache, one reconcile queue, and one HTTP
connection pool across all sessions on a checkout.

`SEMCTX_MCP_DAEMON` controls how a client connects:

| Value | Behavior |
| --- | --- |
| `auto` (default) | Attach to the running daemon, start one if absent, or fall back to in-process execution. |
| `off` | Run in-process without starting or attaching to a daemon. |
| `require` | Attach to or start the daemon, and exit with status 1 on failure. |

Inspect or stop the daemon with:

```sh
semctl daemon status        # version, pid, uptime, sessions, permits, checkouts, and sync progress
semctl daemon status --json # machine-readable status
semctl daemon stop          # end active sessions and exit
```

On Windows hosts that place child processes in a breakaway-denied job object,
run `semctl daemon run` manually in a terminal you control so clients can share
one daemon.

| Environment variable | Effect |
| --- | --- |
| `SEMCTX_DAEMON_IDLE_SECS` | Idle seconds before exit (default `600`; `0` exits when the last session closes). |
| `SEMCTX_DAEMON_AUTO_UPDATE` | `0` disables automatic idle exit after an on-disk binary update (default on). |
| `SEMCTX_DAEMON_SCAN_PERMITS` | Concurrent checkout scans (default: half CPU count, clamped `2..=8`). |
| `SEMCTX_DAEMON_UPLOAD_PERMITS` | Concurrent upload requests across checkouts (default `8`). |
| `SEMCTX_DAEMON_REMOTE_PERMITS` | Concurrent remote tool requests (default `64`). |

Each permit override is clamped to `1..=1024`. Endpoints and logs live at:

| Platform | Endpoint | Log |
| --- | --- | --- |
| Linux | `$XDG_RUNTIME_DIR/semctl/<id>.sock` (fallback `/tmp/semctl-<uid>/<id>.sock`) | `<same directory>/<id>.log` |
| macOS | `$TMPDIR/semctl/<id>.sock` (fallback `/tmp/semctl-<uid>/<id>.sock`) | `<same directory>/<id>.log` |
| Windows | `\\.\pipe\semctl-<id>` | `%LOCALAPPDATA%\semctl\daemon-<id>.log` |

`<id>` hashes the configuration directory, build version, and user, so each
version runs its own daemon. A daemon checks its executable every 30 seconds
and exits after its last session ends once replaced on disk.

### One version syncs a configuration

Each `semctl` version uploads the file set that its own rules select, and the
server deletes files omitted from a manifest. Only one version may therefore
sync the checkouts of one configuration directory.

`sync-owner.json` in the configuration directory records the version and
executable path that own sync. Before every sync, a daemon, an in-process
`semctl mcp`, and `semctl index` apply these rules in order:

1. A process whose executable file was replaced on disk never syncs again.
2. A process of the recorded version syncs.
3. A process of a newer version takes ownership and syncs.
4. A process of an older version takes ownership only if the recorded
   executable is missing or it runs from the same path (an in-place downgrade).
   Otherwise it pauses sync.

A paused daemon keeps serving sessions and re-checks ownership every 10
seconds. `semctl daemon status` reports the pause and the owning version;
`semctl index` prints the reason and exits with status 1.

## Configuration and updating

Configuration lives in `~/.config/semctl/config.toml` and credentials in
`0600 credentials.json` (`XDG_CONFIG_HOME` overrides the base directory). With
nothing configured, `semctl` targets `https://semctx.napbat.ca`.

| Setting | Flag | Environment variable |
| --- | --- | --- |
| Server base URL | `--server` | `SEMCTX_SERVER` |
| Active tenant | `--tenant` | `SEMCTX_TENANT` |
| Active codebase | `--codebase` | `SEMCTX_CODEBASE` |

Login clears the prior account's tenant, selects a sole membership
automatically, and clears the cached codebase map if the account changed. With
multiple tenants, pick one interactively with `semctl auth tenants` or pass
`semctl auth tenants --switch <slug>`.

Run `semctl upgrade` to update a release binary in place and refresh every
installed coding-agent integration (hooks, skills, and MCP configuration).
Cargo-installed binaries still refresh integrations and report the
`cargo install` command needed to update the binary.

For protocol headers, partial-graph notices, `409` loading-window backoff,
sync-cache mechanics, Windows job-object rules, and legacy `0.2.0`–`0.4.6`
daemon handoff, see [`docs/reference.md`](docs/reference.md).

## Development

Install the pinned toolchain (Rust, Bun, Python, nextest, and prek) and the
pre-push hooks:

```sh
mise install
prek install
```

Run the inner-loop check before reporting a change as complete, and the full
continuous integration (CI) suite before merging:

```sh
mise run check-changed
mise run ci
```

[`AGENTS.md`](AGENTS.md) lists all verification checks, coding rules, and
architecture invariants.

`plugins/semctx/` is the single plugin root for all supported coding agents:
`.mcp.json` declares the MCP server once, `skills/codebase-retrieval/` has one
physical source (never copy or symlink it), Claude Code and Codex consume
`hooks/hooks.json`, Antigravity installs the plugin directly, and Oh My Pi
loads `adapters/omp/index.ts`.

### Host integration tests and hook tracing

`tests/hosts/` exercises Claude Code, Codex CLI, Oh My Pi, and Antigravity with
the plugin and binary from this checkout. Because these tests require installed
agent CLIs and run slowly, CI skips them. Run them locally:

```sh
SEMCTX_HOST_INTEGRATION=1 mise exec -c "bun test tests/hosts"
```

Select specific hosts with `SEMCTX_HOSTS=omp,claude` (missing CLIs fail when
explicitly named and skip otherwise). Override a host binary with
`SEMCTX_HOST_COMMAND_<ID>` (for example
`SEMCTX_HOST_COMMAND_CODEX="bun x @openai/codex"`).

Set `SEMCTX_HOOK_TRACE=<file>` to log one JSON line per `semctl hook` event
(containing hashed paths only, never prompt text or tool input). Run
`semctl hook stats` to summarize event counts and follow-through rates. To
record model-level eval traces for golden prompts, run:

```sh
python3 scripts/run_skill_evals.py --host all
```

### Releases

Bump `version` from `x.y.z` in `Cargo.toml`, `Cargo.lock` (the `semctl`
package), `plugins/semctx/.claude-plugin/plugin.json`,
`plugins/semctx/.codex-plugin/plugin.json`, and `plugins/semctx/package.json`,
and merge to `main`. `.github/workflows/release.yml` verifies CI on the commit,
builds binaries for Linux (`x64`), macOS (`arm64`), and Windows (`x64`), binds
tag `v<version>`, and publishes the GitHub release. Pushes that do not change
`Cargo.toml` are a no-op.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this project by you, as defined in the Apache-2.0 license,
shall be dual licensed as above, without any additional terms or conditions.
