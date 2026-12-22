# Agent rules

These rules apply to the complete repository and to every agent that changes
it. Obey all rules in all changes.

Before you report a change as complete, run `mise run check-changed`. Before a
merge, run `mise run ci`. The CI workflow (`.github/workflows/ci.yml`) runs the
same checks on each push and pull request. It runs Clippy, the documentation
build, and the Rust tests on Linux, Windows, and macOS, because each platform
has its own `cfg` code paths and its own file-watcher backend.

`mise run check-changed` (`scripts/check_changed.py`) runs the policy and the
format check, and then the checks of the areas that the changes of the checkout
reach: Clippy and the default nextest profile for the Rust package, the Bun
tests for the OMP adapter, and the installer, release, or policy tests for
their scripts. The changes are the files that differ from the merge base with
`origin/main`, with the files that are not committed. `mise run lint` runs the
format check, Clippy, and `scripts/check_policy.py`. `mise run ci` runs every
check of [Verification](#verification). `mise run fmt` formats the Rust code.

`prek install` installs the pre-push hooks of `prek.toml`: the format check,
Clippy, and the policy. The hooks run no tests.

## Purpose

semctl is the command-line client of the semctx code-intelligence server. One
binary, `semctl`, has these roles:

- The command-line interface: login, search, graph lookups, source reads,
  symbolic edits, indexing, and the installation of the agent plugins.
- The MCP server (`semctl mcp`): it exposes the retrieval endpoints of the
  server as MCP tools to a coding agent.
- The shared local daemon: one process that serves every MCP session of one
  operating-system user and one configuration directory.
- The agent hooks (`semctl hook`): the lifecycle events of a coding agent go
  through one wire contract.

semctl speaks HTTP and JSON to the server, and authenticates to Identity with
the OIDC (OpenID Connect) device-code flow.

## Map

- `src/main.rs`: the entry point. `src/cli.rs`: the top-level parser and the
  dispatch of each command to `src/commands/`.
- `src/commands/`: one module for each subcommand, with its clap arguments and
  its `run` entry point. `uninstall` is in `install`, next to the install logic
  that it reverses.
- `src/auth.rs`: the device-code flow and the orchestration that gets a valid
  token. `src/session.rs`: the invocation context of one session.
- `src/config.rs`: the configuration on disk (`config.toml`) and the private
  state files.
- `src/client.rs`: the HTTP client of the server. `src/client/api.rs`: the
  hand-typed wire types, which mirror the C# records of the server.
- `src/query.rs`: the tool bodies. Each one calls one REST endpoint and renders
  the text that an MCP host shows the model.
- `src/host.rs`: the coding agents that semctl integrates with, one child module
  for each: its facts, its installer, and the reader of its hook payload.
- `src/mcp.rs`: the MCP stdio server. The tool registry is `TOOLS` in
  `src/mcp/registry.rs`. The tool documentation and the server instructions are
  in `src/mcp/docs/`.
- `src/daemon.rs` and `src/ipc.rs`: the shared daemon and the local endpoint
  that a client uses to reach it.
- `src/engine.rs`: the engine that one process shares between its sessions.
  `src/sync.rs`: the file sync of `semctl index` and of the MCP auto-index.
- `src/codebase.rs`: the codebase that a local checkout maps to.
  `src/editing.rs`: the verified local application and undo of edit plans.
- `plugins/semctx/`: the plugin root for every supported coding agent. It holds
  the MCP declaration (`.mcp.json`), the hook manifest, the
  `codebase-retrieval` skill, and the OMP adapter (`adapters/omp/`, TypeScript
  that Bun tests).
- `tests/`: the integration tests of the binary, the installer and release
  tests (Python), and the host tests (`tests/hosts/`, Bun).
- `install-cli.sh` and `install-cli.ps1`: the bootstrap installers.
- `scripts/`: the policy, the inner-loop check, the Clippy wrapper, and the
  skill evaluation runner.

## Invariants

- One engine for each process owns the work permits, the filesystem watch hub,
  and the registry of checkout coordinators. A session holds a handle to the
  engine and a lease on each checkout that it uses. Nothing that another
  session on the same checkout owns exists a second time.
- One daemon serves one operating-system user and one configuration
  directory. The endpoint name carries a hash of both and the build version, so
  an old client attaches to the old daemon and a new client starts a new one.
- The daemon picks its role before any Tokio runtime exists.
- Only one semctl version syncs the checkouts of one configuration directory.
  Every path that sends a manifest asks `SyncOwner` (`src/sync/owner.rs`)
  first: the coordinator before each run, and `semctl index` before its sync.
  The newest installed version owns sync. A process whose executable was
  replaced on disk never syncs again. README.md ("One version syncs a
  configuration") states the rules.
- An automatic sync with no local change sends no manifest. It sends an
  unchanged manifest again only after `RECONCILE_EVERY` (`src/sync.rs`). A
  read-only Git probe of a sync must not write to the repository (for example,
  `git --no-optional-locks status`): the watcher reports the write, and the
  write then starts the next sync.
- `SessionContext` is the only path by which per-session invocation state (the
  working directory and the `SEMCTX_*` session variables) enters the program.
- `src/editing.rs` is the only filesystem mutation boundary for an edit plan.
  It verifies the checkout identity and every preimage hash before it writes.
- A failed tool call returns a `ToolError`, not text. Every MCP tool and CLI
  command shares that one typed failure surface.
- Tokens are never in `config.toml`. They are in `credentials.json`, which only
  the user can read.
- The `codebase-retrieval` skill has one physical source. Do not copy or
  symlink it. The skill and the server instructions name every tool of
  `TOOLS`; the tests of `src/mcp/tests.rs` check this.
- Keep backward compatibility at the protocol, configuration, and command-line
  boundaries unless the task explicitly removes it.
- semctl supports the current release of each coding agent that it integrates
  with. Do not keep code for an older release of one.
- Only the host layer (`src/host.rs`, `src/host/`) names a coding agent. The
  other modules use the facts that it states: `Presentation` for an MCP session,
  and `Event` for a lifecycle hook. When a host needs a new behavior, add a fact
  that any host can state, not a test for that host. Rule 7 of
  `scripts/check_policy.py` checks it.
- Fail closed when an operation can corrupt, delete, or misidentify indexed
  state.
- Do not log credentials, tokens, private source, or other secrets.
- The upload file set of a Git checkout is Git's view of the working tree:
  every tracked file and every untracked file that no Git exclusion matches,
  without nested checkouts. Ask Git for it (`git ls-files`, `git check-ignore`).
- The upload file set of a folder that is not a checkout is every file except
  those that the ignore files present in the tree exclude (`.gitignore`,
  `.ignore`, `.semctlignore`). Do not add a built-in exclusion by name, such as
  `target/`, `node_modules/`, `bin/`, a hidden file, or a lock file: not every
  repository is in one language. A folder uploads everything its ignore files
  allow, and the server decides which files are build output.
- The client does not decide by content. Generated, minified, lock, empty, and
  binary files upload like other files. The one shared rule is on the server
  (`SourceFiles` of semctx, the size limit) and in docstore (the file class).

## Toolchain

The package builds with the stable toolchain of `rust-toolchain.toml`, with
Clippy and rustfmt. The CI workflow floats on stable too: a new lint arrives
alone and gets a fix. `mise install` installs Rust, Bun, nextest, prek, and
Python (`mise.toml`). The Bun version in `mise.toml` is the single source of
truth.

## Worktrees and builds

Work in a git worktree of your own, never in the main checkout of another
agent:

```text
git worktree add ../semctl-<name> -b <name> origin/main
git worktree remove ../semctl-<name>
```

Build in the default target directory of the worktree. Do not set
`CARGO_TARGET_DIR`, and do not build in a target directory of another checkout.
Use absolute paths for all edits in a worktree.

## Language

Write all new and changed text in a controlled English like ASD-STE100
Simplified Technical English. This includes documentation, doc comments, code
comments, help text, logs, and change summaries.

- Use short sentences and the active voice.
- Put one instruction or fact in each sentence when practical.
- Use one term for one concept. Do not change terms without a reason.
- Define an acronym on first use unless it is a standard Rust, Cargo, HTTP, or
  MCP term.
- Avoid idioms, slang, filler, rhetorical questions, and vague pronouns.
- State the actor and the action when ambiguity is possible.
- Preserve exact protocol names, command names, code identifiers, and quoted
  external text. Controlled language must not reduce technical accuracy.

## Scope and change discipline

- Make the smallest cohesive change that solves the stated problem.
- Preserve unrelated work in the working tree.
- Read the current implementation before you edit it.
- Follow an existing local pattern when that pattern is correct.
- Fix a root cause. Do not add a symptom-only workaround when a shared fix is
  available.
- Do not perform an unrelated cleanup in the same change.

## Layout

semctl follows the Cargo package layout.

- Keep `Cargo.toml` and `Cargo.lock` at the package root.
- Keep product source in `src/`, with the binary entry point at `src/main.rs`.
  Put an additional binary in `src/bin/` only when the repository needs a
  separate executable.
- Put integration tests in the top-level `tests/` directory. An integration
  test with several files is `tests/<name>.rs` with its modules in
  `tests/<name>/`.
- Put module `foo` in `foo.rs` and its child modules in `foo/`. Do not use
  `mod.rs` files. The workspace denies `clippy::mod_module_files`.
- Use `snake_case` for module and source-file names.
- Put private unit tests next to their implementation in one
  `#[cfg(test)] mod tests` block, or in an external `tests.rs` that the parent
  declares as `#[cfg(test)] mod tests;`.
- Do not use descriptive test-module names such as `page_envelope_tests`. Put
  descriptive names on the test functions.

## Module boundaries

- Split by ownership and behavior. Do not split at an arbitrary line number.
- Give each module one clear purpose and a narrow interface.
- Keep orchestration and re-exports in the parent module. Move implementation
  details into named child modules.
- Do not create dumping-ground modules named `utils`, `common`, or `helpers`.
- Use the narrowest practical visibility. Prefer private or `pub(crate)` items.

## File size

Each Rust file has at most 1,000 lines. This includes tests. Rule 1 of
`scripts/check_policy.py` checks it in `mise run lint` and `mise run ci`.

- If a change makes a file longer than 1,000 lines, split the file into child
  modules by responsibility.
- Start a split before a file reaches the limit.
- If you change a file of the allowlist, do not make it longer, and do not add
  another responsibility to it. Extract a cohesive responsibility when the
  extraction is safe and relevant to the task.
- Do not edit generated code by hand.

## Lints

`Cargo.toml` sets the lint block of `[workspace.lints]`, and the package
inherits it with `[lints] workspace = true`. Rule 2 of `scripts/check_policy.py`
checks that the levels stay. The block denies:

- every warning, `missing_docs`, `missing_debug_implementations`, and
  `unsafe_code`;
- the Clippy groups `correctness`, `suspicious`, `style`, `complexity`, `perf`,
  and `pedantic`;
- `clippy::allow_attributes`, `clippy::allow_attributes_without_reason`,
  `clippy::undocumented_unsafe_blocks`, and `clippy::mod_module_files`;
- `clippy::unwrap_used`, `clippy::dbg_macro`, `clippy::todo`, and
  `clippy::unimplemented` in product code. A test may unwrap (`clippy.toml`).

Obey these rules:

- Do not lower a lint level in `Cargo.toml` or in the code.
- Do not use `#[allow(...)]`. If a lint must not apply, put
  `#[expect(lint, reason = "...")]` on the smallest item. An `expect` fails
  when the lint stops firing, so an exception cannot outlive its reason. For a
  lint that fires on one platform only, use
  `#[cfg_attr(<platform>, expect(...))]`.
- Do not add an entry to `clippy.toml` to hide a lint. It holds thresholds and
  scopes only. `too_many_lines` keeps the Clippy default of 100 lines for each
  function.
- Use `unsafe` code only for a Win32 or libc call that no safe crate wraps.
  Put `#[expect(unsafe_code, reason = "...")]` on the smallest item that holds
  it, and a `// SAFETY:` comment on each `unsafe` block that states the
  invariant and why it holds.
- Format Rust with `cargo fmt` (`rustfmt.toml`). Keep imports minimal and let
  rustfmt order them.
- End text files with one newline. Do not leave trailing whitespace, dead code,
  commented-out code, or temporary diagnostics.

## Rust guidelines

- A fallible function keeps the cause of its failure. A function whose caller
  branches on the failure returns a typed error that implements
  `std::error::Error`, such as `ApiFailure`, `ToolError`, or `HandshakeError`.
  When the typed error wraps another error, `source()` returns it. Command and
  orchestration code returns `anyhow::Error` and adds context at each file,
  process, parse, and network boundary (`.context`, `.with_context`). Do not
  map an error to its text, to a unit variant, or to `None`. The text of an
  error states the whole chain of causes.
- Do not discard an error unless the operation is explicitly best effort.
  Document why a best-effort failure is safe.
- Avoid `unwrap` and `expect` in production paths. Use `expect` only for a
  proven invariant, and state the invariant in its message.
- Validate external data at the boundary. Keep internal code strongly typed.
  Prefer typed state and enums over loosely related booleans or strings.
- Give each type that leaves its module (`pub` or `pub(crate)`) a `Debug`
  implementation. `missing_debug_implementations` checks only exported types,
  and a binary exports none, so the review checks the others. A type that holds
  a secret implements `Debug` by hand and redacts the secret. An older type
  without `Debug` gets one when a change touches it.
- Keep no process-wide cache and no mutable global state, in a `static` or in a
  `thread_local!`. The engine, a session, or another owner keeps the state and
  lends it explicitly. A `static` holds only a value that never changes, such
  as a constant table, or an atomic counter for unique names. Rule 6 of
  `scripts/check_policy.py` checks it.
- Do not write a tuning value inline. A limit, threshold, size, interval, or
  count is a named `const` with a doc comment that states its unit and why it
  has that value. Tests use the constant, not a copy of its value. A value
  that a user may need to change is a setting, a `SEMCTX_*` environment
  variable or a key of `config.toml`, with a named, documented default.

## Re-exports

Each item has one path.

- A parent module re-exports only the items of a private child module that it
  declares itself (`mod name;` and `pub(crate) use name::Item;`). Rules 3 and 4
  of `scripts/check_policy.py` check it.
- Do not re-export an item of an external crate, of a sibling module, or
  through `crate::` or `super::`. Name the item by its own path.
- Do not re-export from a public child module (`pub mod` or `pub(crate) mod`):
  the item then has two paths. Make the module private, or drop the re-export
  and use the module path.
- Do not re-export with a glob (`pub use name::*;`). Rule 5 checks it.

## Design

- Keep one source of truth for each protocol shape, validation rule, state
  transition, and algorithm.
- Reuse shared domain types. Do not create a second wire type for the same
  response shape.
- Route all triggers for one behavior through one engine. Transport,
  scheduling, progress, and readiness wrappers delegate to that engine.
- Extract repeated logic after the shared responsibility is clear. Do not add
  an abstraction for a single speculative future use.
- Prefer small functions with explicit names and one level of responsibility.
- Separate pure decisions from file, process, network, and clock I/O.
- Keep platform-specific behavior behind a narrow `cfg` boundary.
- Make ownership and cancellation behavior explicit in asynchronous code.
- Do not block a Tokio worker with filesystem walks, process waits, or other
  blocking work.
- Write comments that explain a constraint or a reason. Do not restate the
  code. Document non-obvious invariants and public behavior.

## Tests

- Add a regression test for each fixed defect when a deterministic test is
  practical. Make sure that the test fails before the fix.
- Test the behavior that a caller can see and the important boundary cases.
  Do not test a derive, a getter, a constructor that only stores its fields, a
  constant, or the text of the source.
- Do not add a test that runs the same path with the same assertions as
  another test. Write one table test for cases of one function that differ
  only in their input, and put the name of each row in its failure message.
- Keep unit tests deterministic and offline. Do not use tight wall-clock
  bounds: use paused Tokio time or explicit signals.
- Name tests after the behavior and the expected result.
- Reuse test builders and fixtures when they improve clarity. Do not share
  mutable global test state.
- Use an integration test only for behavior that must cross the package
  boundary. Put it in a module of an existing test binary when it needs no
  setup of its own.
- Keep compatibility tests for current and legacy wire formats while both stay
  supported.
- Do not remove or weaken a test to make a change pass.

### Test profiles

`.config/nextest.toml` has three profiles:

- `default`: the run of the inner loop. It leaves out the heavy tier.
- `ci`: every test, with the heavy tier. `mise run ci` and the CI workflow run
  it.
- `slow`: every test, with fewer threads and longer limits, for a loaded or
  slow machine.

A test that takes more than about 5 seconds belongs to the heavy tier: add it
to the `default-filter` of the default profile. Remove a test from the tier
when it takes less than about 2 seconds. Prefer to make the test faster. A test
that runs longer than 60 seconds is stopped as a hang.

## Known violations

`scripts/policy_allowlist.py` lists the violations of the policy that the tree
had when a rule came in, with the line count of each file above the limit. A
new violation fails the check. Do not add an entry: fix the code. The change
that fixes a violation removes its entry. The check fails on an entry that no
longer matches, and on a line count that is higher than the file, so the list
only gets shorter.

## Verification

Run the checks that cover every changed area. `mise run ci` runs all of them
in this order:

| Area | Command |
| --- | --- |
| Policy scripts | `python scripts/check_policy.py --self-test` |
| File size, lint levels, re-exports, global state | `python scripts/check_policy.py` |
| Rust format | `cargo fmt --all -- --check` |
| Rust lints | `cargo clippy --workspace --all-targets --locked -- -D warnings` |
| Rust tests | `cargo nextest run --workspace --locked --profile ci` |
| Rust documentation | `cargo doc --workspace --no-deps --document-private-items --locked` |
| OMP adapter | `bun test plugins/semctx/adapters/omp` |
| Bootstrap installers | `python tests/bootstrap_installers.py` |
| Release source | `python tests/release_source.py` |
| Whitespace | `git diff --check` |

semctl has no library target, so it has no doc tests. The host tests
(`tests/hosts/`) need the installed coding agents and are slow, so no task and
no workflow runs them; README.md ("Development") gives their command.

- Run `mise run ci` before you hand off a change, unless the environment
  prevents it.
- Report each skipped check and its reason.
- Do not claim completion while a relevant check fails.
