#!/usr/bin/env python3
"""Enforce the source policy of semctl (AGENTS.md).

The script checks these rules:

1. Each Rust file has at most 1,000 lines (`MAX_LINES`).
2. The root `Cargo.toml` keeps the levels of `REQUIRED_LINTS` in
   `[workspace.lints]`, and the package has `[lints] workspace = true` and no
   other lint setting. That keeps the ban of `#[allow]`, of `mod.rs` files
   and of unsafe code without an `#[expect]`, so this script does not check
   them again.
3. A re-export (`pub use`, `pub(crate) use`, `pub(super) use`) names items of
   a child module that the same file declares, never an external crate, a
   sibling, `crate::` or `super::`.
4. That child module is private (`mod name;`), so each re-exported item
   keeps one path.
5. No re-export uses a glob (`pub use name::*;`).
6. No `static` holds mutable state or a lazily filled value (`Mutex`,
   `RwLock`, `OnceLock`, `OnceCell`, `RefCell`, `Cell`), no `static mut`
   exists, and no `thread_local!` exists in `src/`. An owner keeps such state
   and lends it. An atomic counter for unique names and a constant table stay
   permitted.
7. Only the host layer (`src/host.rs`, `src/host/`) names a coding agent. The
   rest of `src/`, with its comments, tests, and documents, and the skill work
   for every host, so they use the facts that the host layer states. The rule
   does not look for `Cursor`, which is also an ordinary word.

`policy_allowlist.py` lists the violations that the tree had when a rule came
in. A violation of the list does not fail the check; a new violation does. An
entry that no longer matches a violation fails the check too, and so does a
file of `FILE_SIZE` whose count is higher than its length, so the list only
gets shorter.

Run `python scripts/check_policy.py`. The exit status is 0 when every check
passes, 1 when a check finds a violation, and 2 when the check cannot start.
`--self-test` runs the detectors over planted violations instead.
"""

from __future__ import annotations

import re
import subprocess
import sys
import tomllib
from dataclasses import dataclass, field
from pathlib import Path, PurePosixPath

import policy_allowlist

REPOSITORY_ROOT = Path(__file__).resolve().parents[1]
# The maximum number of lines of one Rust file.
MAX_LINES = 1000
# The directory of the product source. Rules 3 to 6 read only this tree: an
# integration test is a crate of its own with no re-exports.
SOURCE_DIRECTORY = "src/"
# The lint levels that the root `Cargo.toml` keeps, by lint table.
REQUIRED_LINTS: dict[str, dict[str, str]] = {
    "rust": {
        "warnings": "deny",
        "missing_docs": "deny",
        "missing_debug_implementations": "deny",
        "unsafe_code": "deny",
    },
    "clippy": {
        "allow_attributes": "deny",
        "allow_attributes_without_reason": "deny",
        "pedantic": "deny",
        "undocumented_unsafe_blocks": "deny",
        "mod_module_files": "deny",
        "unwrap_used": "deny",
        "dbg_macro": "deny",
    },
}
# The only files of the product source that name a coding agent (rule 7).
HOST_LAYER = ("src/host.rs", "src/host/")
# The shared texts outside `SOURCE_DIRECTORY` that rule 7 reads.
SHARED_TEXTS = ("plugins/semctx/skills/codebase-retrieval/SKILL.md",)
# The names of coding agents. `CLAUDE.md` is the name of a file that several
# agents read.
HOST_NAME = re.compile(
    r"claude(?!\.md)|codex|opencode|copilot|oh[ -]?my[ -]?pi|vs ?code|visual studio code"
    r"|antigravity|(?<![a-z])omp(?![a-z])|(?<![a-z])agy(?![a-z])",
    re.IGNORECASE,
)
# The types that make a `static` hold mutable or lazily filled state (rule 6).
STATEFUL_TYPES = frozenset({"Mutex", "RwLock", "OnceLock", "OnceCell", "RefCell", "Cell"})
# One Rust token, or whitespace or a comment. A string prefix and a raw string
# come before an identifier, and a character literal comes before a lifetime.
TOKEN = re.compile(
    r"(?P<space>\s+)"
    r"|(?P<comment>//[^\n]*)"
    r"|(?P<block>/\*)"
    r'|(?P<raw>[bc]?r(?P<hashes>#*)".*?"(?P=hashes))'
    r'|(?P<string>[bc]?"(?:\\.|[^"\\])*")'
    r"|(?P<char>b?'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]{1,6}\}|.)|[^'\\\n])')"
    r"|(?P<lifetime>'(?:r#)?[A-Za-z_][A-Za-z0-9_]*)"
    r"|(?P<ident>r#[A-Za-z_][A-Za-z0-9_]*|[A-Za-z_][A-Za-z0-9_]*)"
    r"|(?P<number>[0-9][A-Za-z0-9_]*)"
    r"|(?P<punct>::|.)",
    re.DOTALL,
)
BLOCK_COMMENT = re.compile(r"/\*|\*/")


@dataclass(frozen=True)
class Token:
    """One lexical token of Rust source."""

    kind: str
    text: str
    line: int


@dataclass
class Report:
    """The violations of one run, and the allowlist entries that matched."""

    violations: list[str] = field(default_factory=list)
    used: set[tuple[str, object]] = field(default_factory=set)

    def allowed(self, rule: str, key: object, allowlist) -> bool:
        """Tests whether `key` is on the allowlist of `rule`, and records the match."""
        if key in allowlist:
            self.used.add((rule, key))
            return True
        return False


def tokenize(source: str) -> list[Token]:
    """Splits Rust source into tokens. Comments and whitespace produce none."""
    tokens: list[Token] = []
    index = 0
    line = 1
    while index < len(source):
        match = TOKEN.match(source, index)
        kind = match.lastgroup
        if kind == "block":
            depth = 0
            end = len(source)
            for comment in BLOCK_COMMENT.finditer(source, index):
                depth += 1 if comment.group() == "/*" else -1
                if depth == 0:
                    end = comment.end()
                    break
            line += source.count("\n", index, end)
            index = end
            continue
        text = match.group()
        if kind not in ("space", "comment"):
            tokens.append(Token(kind, text, line))
        line += text.count("\n")
        index = match.end()
    return tokens


def visibility_end(tokens: list[Token], index: int) -> int:
    """Returns the index after the visibility that starts at `index`, or `index`."""
    if tokens[index].text != "pub":
        return index
    if index + 1 < len(tokens) and tokens[index + 1].text == "(":
        end = index + 2
        while end < len(tokens) and tokens[end].text != ")":
            end += 1
        return end + 1
    return index + 1


def declared_modules(tokens: list[Token]) -> dict[str, bool]:
    """Returns each module that one file declares, and whether it is public."""
    modules: dict[str, bool] = {}
    for index, token in enumerate(tokens[:-1]):
        if token.kind != "ident" or token.text != "mod" or tokens[index + 1].kind != "ident":
            continue
        public = index > 0 and (tokens[index - 1].text == "pub" or (
            tokens[index - 1].text == ")" and any(
                tokens[back].text == "pub" for back in range(max(0, index - 5), index))))
        modules[tokens[index + 1].text] = public
    return modules


@dataclass(frozen=True)
class Reexport:
    """One re-export: its line, the first segment of each path, and its globs."""

    line: int
    roots: tuple[str, ...]
    globs: tuple[str, ...]


def reexports(tokens: list[Token]) -> list[Reexport]:
    """Returns each `pub use` item of one file, of every visibility."""
    found: list[Reexport] = []
    for index, token in enumerate(tokens):
        if token.kind != "ident" or token.text != "pub":
            continue
        start = visibility_end(tokens, index)
        if start >= len(tokens) or tokens[start].text != "use":
            continue
        end = start + 1
        while end < len(tokens) and tokens[end].text != ";":
            end += 1
        body = tokens[start + 1 : end]
        roots: list[str] = []
        globs: list[str] = []
        path: list[str] = []
        depth = 0
        for item in body:
            if item.text == "{":
                depth += 1
            elif item.text == "}":
                depth -= 1
            elif item.text == "," and depth == 0:
                path = []
            elif item.kind == "ident" and item.text != "as" and depth == 0:
                if not path and item.text == "self":
                    continue
                if not path:
                    roots.append(item.text)
                path.append(item.text)
            elif item.text == "*":
                globs.append("::".join(path) or "*")
        found.append(Reexport(token.line, tuple(roots), tuple(globs)))
    return found


def run(command: list[str]) -> bytes:
    """Runs a command in the repository root and returns its standard output."""
    process = subprocess.run(command, cwd=REPOSITORY_ROOT, capture_output=True)
    if process.returncode != 0:
        raise RuntimeError(f"{' '.join(command)} failed: {process.stderr.decode(errors='replace')}")
    return process.stdout


def repository_files() -> list[str]:
    """Returns the files of the repository that git tracks or does not ignore."""
    output = run(["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z"])
    return sorted({path for path in output.decode().split("\0") if path
                   and (REPOSITORY_ROOT / path).is_file()})


def check_file_sizes(sources: dict[str, str], report: Report, allowlist: dict[str, int]) -> int:
    """Rule 1. Returns the number of checked Rust files."""
    for path, text in sources.items():
        lines = len(text.splitlines())
        limit = allowlist.get(path)
        if limit is not None:
            report.used.add(("file_size", path))
            if lines > limit:
                report.violations.append(
                    f"{path}:{lines}: the file has {lines} lines, more than its {limit} of the "
                    "allowlist; split it, do not make it longer")
            elif lines < limit and lines > MAX_LINES:
                report.violations.append(
                    f"scripts/policy_allowlist.py: lower the count of {path} to {lines}")
            elif lines <= MAX_LINES:
                report.violations.append(
                    f"scripts/policy_allowlist.py: {path} has {lines} lines; remove its entry")
            continue
        if lines > MAX_LINES:
            report.violations.append(
                f"{path}:{lines}: the file has {lines} lines, more than {MAX_LINES}; split it "
                "into submodules by responsibility")
    return len(sources)


def lint_level(value: object) -> object:
    """Returns the level of a lint entry: a string or a table with `level`."""
    return value.get("level") if isinstance(value, dict) else value


def check_lints(manifest: dict, report: Report) -> None:
    """Rule 2."""
    lints = manifest.get("workspace", {}).get("lints", {})
    for table, levels in REQUIRED_LINTS.items():
        for lint, level in levels.items():
            found = lint_level(lints.get(table, {}).get(lint))
            if found != level:
                report.violations.append(
                    f"Cargo.toml: `[workspace.lints.{table}]` sets `{lint}` to {found!r}; "
                    f"keep it at {level!r}")
    if manifest.get("lints") != {"workspace": True}:
        report.violations.append(
            "Cargo.toml: the package needs `[lints] workspace = true` and no other lint setting")


def check_reexports(path: str, tokens: list[Token], report: Report) -> None:
    """Rules 3 to 5 for one file."""
    modules = declared_modules(tokens)
    for item in reexports(tokens):
        for glob in item.globs:
            key = (path, f"glob {glob}")
            if not report.allowed("reexport", key, policy_allowlist.REEXPORTS):
                report.violations.append(
                    f"{path}:{item.line}: re-exports `{glob}::*` with a glob; re-export each "
                    "item by name")
        for root in item.roots:
            if root not in modules:
                key = (path, f"outside {root}")
                message = (f"re-exports from `{root}`, which is no child module of this file; "
                           "name the item by its own path")
            elif modules[root]:
                key = (path, f"public {root}")
                message = (f"re-exports from the public module `{root}`, so the items get two "
                           f"paths; make `{root}` private or drop the re-export")
            else:
                continue
            if not report.allowed("reexport", key, policy_allowlist.REEXPORTS):
                report.violations.append(f"{path}:{item.line}: {message}")


def global_state(tokens: list[Token]) -> list[tuple[int, str]]:
    """Returns the line and the kind of each process-wide state item of one file."""
    found: list[tuple[int, str]] = []
    for index, token in enumerate(tokens):
        if token.kind != "ident":
            continue
        if token.text == "thread_local" and index + 1 < len(tokens) \
                and tokens[index + 1].text == "!":
            found.append((token.line, "thread_local!"))
            continue
        if token.text != "static" or index + 1 >= len(tokens):
            continue
        if tokens[index + 1].text == "mut":
            found.append((token.line, "static mut"))
            continue
        end = index + 1
        while end < len(tokens) and tokens[end].text not in ("=", ";"):
            if tokens[end].text in STATEFUL_TYPES:
                found.append((token.line, f"static {tokens[end].text}"))
                break
            end += 1
    return found


def check_global_state(path: str, tokens: list[Token], report: Report) -> None:
    """Rule 6 for one file."""
    for line, kind in global_state(tokens):
        if report.allowed("state", (path, kind), policy_allowlist.GLOBAL_STATE):
            continue
        report.violations.append(
            f"{path}:{line}: `{kind}` keeps process-wide state; let an owner keep it and lend it")


def check_host_names(path: str, text: str, report: Report) -> None:
    """Rule 7 for one file."""
    shared = path.startswith(SOURCE_DIRECTORY) and not path.startswith(HOST_LAYER)
    if not shared and path not in SHARED_TEXTS:
        return
    for line, content in enumerate(text.splitlines(), start=1):
        name = HOST_NAME.search(content)
        if name:
            report.violations.append(
                f"{path}:{line}: names the host `{name.group()}`; state the fact in `src/host/` "
                "and use the fact here")


def stale_entries(report: Report) -> None:
    """Reports each allowlist entry that matched no violation."""
    for rule, entries in (
        ("file_size", policy_allowlist.FILE_SIZE),
        ("reexport", policy_allowlist.REEXPORTS),
        ("state", policy_allowlist.GLOBAL_STATE),
    ):
        for entry in entries:
            if (rule, entry) not in report.used:
                report.violations.append(
                    f"scripts/policy_allowlist.py: the entry {entry!r} of rule `{rule}` matches "
                    "no violation; remove it")


def self_test() -> int:
    """Runs the detectors over planted violations. Returns the exit status."""
    failures: list[str] = []
    source = """
        mod private;
        pub(crate) mod open;
        pub mod wide;
        pub use private::{A, b::C as D};
        pub(crate) use open::E;
        pub(super) use wide::*;
        pub use crate::F;
        pub(crate) use reqwest::Client;
        use other::G;
        const TEXT: &str = "pub use hidden::H;";
        // pub use commented::I;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        static CACHE: OnceLock<Vec<u8>> = OnceLock::new();
        static TABLE: &[u8] = &[1];
        static mut COUNT: u32 = 0;
        thread_local! { static SLOT: RefCell<u8> = RefCell::new(0); }
    """
    tokens = tokenize(source)
    if declared_modules(tokens) != {"private": False, "open": True, "wide": True}:
        failures.append(f"the module scan found {declared_modules(tokens)}")
    report = Report()
    check_reexports("planted.rs", tokens, report)
    expected = [
        "planted.rs:6: re-exports from the public module `open`",
        "planted.rs:7: re-exports `wide::*` with a glob",
        "planted.rs:7: re-exports from the public module `wide`",
        "planted.rs:8: re-exports from `crate`",
        "planted.rs:9: re-exports from `reqwest`",
    ]
    for text in expected:
        if not any(violation.startswith(text) for violation in report.violations):
            failures.append(f"the re-export check did not report: {text}")
    if len(report.violations) != len(expected):
        failures.append(f"the re-export check reported {report.violations}")
    state = [kind for _, kind in global_state(tokens)]
    if state != ["static OnceLock", "static mut", "thread_local!", "static RefCell"]:
        failures.append(f"the state check reported {state}")
    hosts = Report()
    planted = (
        "// Claude Code\nlet omp_tools = 1;\nVsCode\n// Antigravity\nlet agy_hook = 1;\n"
        "// compute, strategy, CLAUDE.md, a cursor\n"
    )
    check_host_names("src/planted.rs", planted, hosts)
    check_host_names("src/host/planted.rs", planted, hosts)
    check_host_names("README.md", planted, hosts)
    if [text.split(": ")[0] for text in hosts.violations] != [
            f"src/planted.rs:{line}" for line in (1, 2, 3, 4, 5)]:
        failures.append(f"the host name check reported {hosts.violations}")
    sizes = Report()
    long_text = "x\n" * (MAX_LINES + 2)
    check_file_sizes({"long.rs": long_text, "listed.rs": long_text, "short.rs": "x\n"}, sizes,
                     {"listed.rs": MAX_LINES + 5, "short.rs": MAX_LINES + 1})
    if len(sizes.violations) != 3:
        failures.append(f"the size check reported {sizes.violations}")
    for failure in failures:
        print(f"self test: {failure}", file=sys.stderr)
    if failures:
        return 1
    print("Policy self test passed.")
    return 0


def main(argv: list[str]) -> int:
    """Runs all policy checks."""
    if argv == ["--self-test"]:
        return self_test()
    if argv:
        print("usage: check_policy.py [--self-test]", file=sys.stderr)
        return 2
    try:
        files = repository_files()
        sources = {path: (REPOSITORY_ROOT / path).read_text(encoding="utf-8")
                   for path in files if PurePosixPath(path).suffix == ".rs"}
        documents = {path: (REPOSITORY_ROOT / path).read_text(encoding="utf-8")
                     for path in files if PurePosixPath(path).suffix == ".md"}
        manifest = tomllib.loads((REPOSITORY_ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    except (OSError, RuntimeError, UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        print(f"policy check failed to start: {error}", file=sys.stderr)
        return 2

    report = Report()
    sized = check_file_sizes(sources, report, policy_allowlist.FILE_SIZE)
    check_lints(manifest, report)
    product = 0
    for path, text in sources.items():
        if not path.startswith(SOURCE_DIRECTORY):
            continue
        product += 1
        tokens = tokenize(text)
        check_reexports(path, tokens, report)
        check_global_state(path, tokens, report)
    for path, text in (sources | documents).items():
        check_host_names(path, text, report)
    stale_entries(report)

    if report.violations:
        print("Policy violations:", file=sys.stderr)
        for violation in sorted(set(report.violations)):
            print(f"  - {violation}", file=sys.stderr)
        return 1
    print(
        f"Policy checks passed ({sized} Rust files under the {MAX_LINES:,}-line limit, "
        f"{product} product files under the re-export and state rules; "
        f"{len(report.used)} known violations in scripts/policy_allowlist.py).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
