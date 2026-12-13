"""The known violations of the source policy (`scripts/check_policy.py`).

Each entry is a violation that the tree had when the rule came in
(chore/standards, December 2026). Do not add an entry for a new violation:
fix the code. The change that fixes a violation removes its entry.

An entry that no longer matches a violation is an error, so the list only
gets shorter. A file of `FILE_SIZE` must not get longer than its count, and
its count must follow the file down.
"""

from __future__ import annotations

# Rule 1: the Rust files above 1,000 lines, with their line count.
# Rule 1: the Rust files above 1,000 lines, with their line count. Each is
# within 6% of the limit; the next change that touches one splits it by
# responsibility.
FILE_SIZE: dict[str, int] = {
    "src/client.rs": 1003,
    "src/mcp/tests.rs": 1057,
    "src/query/inspection.rs": 1012,
}

# Rules 3 to 5: the re-exports, as `(file, "<kind> <module>")`, where the kind
# is `outside`, `public` or `glob`.
REEXPORTS: frozenset[tuple[str, str]] = frozenset()

# Rule 6: the process-wide state, as `(file, kind)`.
GLOBAL_STATE: frozenset[tuple[str, str]] = frozenset()
