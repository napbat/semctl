Code intelligence over semctx-indexed repositories through `code`, `refactor`, and `index_codebase`.

- `code`: run a short read-only TypeScript or JavaScript REPL program over the compiler graph and local working tree. Batch symbol definitions, callers, impls, references, call paths, and concept search into one call instead of chaining grep and file reads. Use local read/grep directly for known paths, current working-tree bytes, or narrow checks.
- `refactor`: rename a declaration with every reference to it, or delete one that nothing uses, instead of text edits. It is the only tool that writes files, and it can undo its change.
- `index_codebase`: opt-in indexing for a directory that has never been indexed; ask the user first. A previously indexed repository or linked Git worktree already has consent, so query it without asking again by omitting `codebase` (current checkout) or passing its immutable codebase id or local path.
- A first-ever `index_codebase` call indexes in the background and returns at once; `code` waits at most 5 seconds before reporting that the first index is still running. Only `repo.status()` in `code` answers meanwhile.
