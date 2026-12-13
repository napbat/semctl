"""Run one cargo command on half of the logical processors.

The pre-push hooks (`prek.toml`) and `mise run lint` run Clippy over the whole
workspace. By default cargo starts one compiler for each logical processor, and
the compilers take every processor and much memory from the other programs of
the machine until the check ends. This script limits cargo to half of the
logical processors. When the caller sets `CARGO_BUILD_JOBS`, that value wins.
The script works the same on Windows, Linux and macOS.

Usage: `python scripts/lint_cargo.py <cargo arguments>`, for example
`python scripts/lint_cargo.py clippy --workspace --all-targets -- -D warnings`.
The exit code is the exit code of cargo.

Each napbat repository holds a copy of this file in `scripts/`. Keep the
copies identical.
"""

from __future__ import annotations

import os
import subprocess
import sys


def main(arguments: list[str]) -> int:
    """Run cargo with `arguments`, and return its exit code."""
    environment = dict(os.environ)
    environment.setdefault("CARGO_BUILD_JOBS", str(max(1, (os.cpu_count() or 2) // 2)))
    return subprocess.call(["cargo", *arguments], env=environment)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
