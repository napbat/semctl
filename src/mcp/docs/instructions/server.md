Code intelligence over semctx-indexed repositories through two tools: `code` and `index_codebase`.

## Tools

- `code` — run a short read-only TypeScript or JavaScript REPL program over the local working tree and compiler code graph. Batch multiple questions into one call: exact declarations, fuzzy symbol search, callers, callees, references, implementations, type hierarchies, call chains, file outlines, regexes, Git diffs, and semantic search. Each expression prints source code directly within one token budget, and marks completeness explicitly.
- `index_codebase` — explicit opt-in indexing for a directory that has never been indexed. Ask the user for permission first.

## Scope and indexing

Omit `codebase` to query the launch repository. Pass an immutable codebase id or an indexed local directory path to query another repository.

A previously indexed local repository already has consent for retrieval and background watching, so query it without asking again. A linked Git worktree of an indexed repository carries the same consent: pass its path, and the first use indexes it in the background while reading from the canonical copy until ready.

A first-ever `index_codebase` call starts indexing in the background and returns at once. `code` never serves a partial first index: it waits at most 5 seconds, then reports that the first index is still running. Use local file tools until indexing completes, or call `index_codebase` again if it failed. Later re-syncs keep serving the last complete snapshot with freshness notes.
