Query this indexed codebase with a short TS/JS REPL program instead of chained text searches and file reads. Batch 3-6 queries or JS filters/aggregations into one call.

// API (call help() for full .d.ts declarations)
find(...q: (string | RegExp | Places)[]): Places
  find("send")  find("Client::send")       // exact symbol name
  find("src/net.rs")  find("src/net.rs:80-120")  find("src/net/")  // file, lines, dir
  find(/X-Header|unwrap\(/)                // literal/regex search across files
  find("how are retries capped")           // semantic search by meaning, best first
symbols(q: string, opts?: { mode?: "exact"|"prefix"|"substring"|"fuzzy"; kinds?: string[]; in?: string; limit?: number }): Places
search(q: string, opts?: { topK?: number; domains?: string[]; scope?: string; codebases?: string[]; kinds?: string[]; prefer?: "code"|"docs" }): Places
at(path: string, line: number, col?: number): Places
changed(rev?: string): Places
reaches(from: string): string[];  flowsInto(to: string): string[];  flowsBetween(from: string, to: string): Places
repo.{unused,cycles,duplicates,imports,externalLinks,symbolEdges,projects,domains,codebases,status,files,tree,read,grep}

// Places extends Array<Place>; every navigation method returns chainable Places.
// Place: { name, owner, kind, path, line, end, sig, text, isTest, note? }
.callers(d?) .callees(d?) .refs(ns?) .impls() .members() .parent() .importers() .imports() .tests(d?) .supertypes(d?) .subtypes(d?) .hierarchy(dir?, d?) .callGraph(dir?, d?) .pathTo(target)
.in(...) .not("tests") .kind("fn") .filter(p => ...) .and(x) .minus(x) .or(x) .first(n) .lines() .sigs() .body() .around(n)

// Batch & JS aggregation examples:
find("Client::send"); find("Client::send").callers().not("tests")
find("Handler").impls().not("tests").filter(p => p.text.includes("retry")).sigs()

Names and relations come from the compiler. "complete" means all of them — no text re-check needed; "none" means none.
