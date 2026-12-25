---
name: codebase-retrieval
description: Use when answering codebase questions in a semctx-indexed repo — "how does X work", "where is X defined", "who calls X", "what implements Y", "find references to Z", "trace through", or any other "find code in this repo" task — with the `code` tool, and when renaming or deleting a declaration with the `refactor` tool.
---

# codebase-retrieval

Use `code` for repository discovery, symbol lookup, call graphs, type hierarchies, data flow, implementations, references, file outlines, repo-wide audits, and concept search in a semctx-indexed repository.

## Tools

- `code` — runs a short read-only TypeScript or JavaScript REPL program and prints source code directly within one token budget (`default` 3,000 tokens). Batch 3-6 related lookups (semicolon-separated) into one call instead of issuing one lookup per call or chaining text searches and file reads. Call `help()` for the full `.d.ts` API declarations.
- `refactor` — renames a declaration with every reference to it, or deletes one that nothing uses. It is the only tool that writes files, and it returns the diff and an undo id.
- `index_codebase` — explicit opt-in indexing for a directory that was never indexed. Ask the user before calling it.

## Recipes

```ts
// Batch declaration, non-test callers, and literal header grep in one call
const send = find("Client::send");
send; send.callers().not("tests"); find(/X-Custom-Header/).in("src/")

// Partial or fuzzy symbol discovery when unsure of the exact name
symbols("Budget", { mode: "fuzzy" }).sigs()
symbols("Handler", { mode: "substring", kinds: ["struct", "trait"] })

// Concept search or cross-domain/org search
find("how are stale results invalidated").first(4)
search("auth", { domains: ["code", "docs"], scope: "Org", topK: 8 })

// Type hierarchy, call graph, call chain, and inter-procedural data flow
find("Reconciler").hierarchy().sigs(); find("run").pathTo("send")
flowsBetween("http.Request", "sql.Query")

// Repo-wide audits and orientation (call help() for full .d.ts)
repo.unused(0, 20).items.lines(); repo.cycles(); repo.projects(); repo.status()

// Preview changes: which test doubles can go, and what does a rename touch
find("Handler").impls().filter(p => plan.delete(p).applicable).lines()
plan.rename("net::Client::send", "post")

// What changed since a Git revision and who calls it
changed("HEAD~1").callers().not("tests").lines()
```

## Rules

- Trust a result marked `complete`: do not re-check it with a text search. When unresolved uses exist, `code` reports how many so you know whether a text sweep is still needed.
- Rename or delete with `refactor`, not with text edits. Preview with `plan` when the reach of the change is unknown. After a refusal, read the uncertain sites before you allow them.
- Pass `codebase` with a linked worktree path or another indexed directory path when working outside the launch checkout. A previously indexed repository or linked worktree already has consent, so query it without asking again.
- A first-ever `index_codebase` call runs in the background and returns at once. `code` waits at most 5 seconds, then reports that the first index is still running; use local reads until it finishes. Only `repo.status()` answers meanwhile, with the progress.
- Current file bytes, compiler diagnostics, and tests outrank a stale snapshot when they disagree.
