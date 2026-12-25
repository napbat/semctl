"""Check what the changes of this checkout reach.

`mise run check-changed` is the check of the inner loop: it runs before a
commit, in seconds to minutes. `mise run ci` stays the check before a merge.

The changes are the files that differ from the merge base of `HEAD` and the
base (`origin/main` by default, `--base`): the commits of the branch, the
staged and unstaged changes, and the new files that git does not ignore.
Each changed file selects the checks of its area (`AREAS`):

- The policy (`scripts/check_policy.py`) and the format check always run.
- A file of the Rust package (any file outside the other areas and outside
  `NO_CHECK`) runs Clippy and nextest with the default profile. The
  arguments after `--` go to nextest, for example `-- --profile ci`.
- A file of the OMP adapter runs its Bun tests.
- An installer or its test runs the installer test.
- The release source script or its test runs the release source test.
- A policy script runs the self test of the policy.

It leaves out what only `mise run ci` runs: the heavy tier of nextest, the
doc tests and `cargo doc`.

Usage: `python scripts/check_changed.py [--base REF] [--all] [--list]
[-- NEXTEST ARGUMENTS]`. `--all` selects every area. `--list` prints the
selected areas and runs nothing.
"""

from __future__ import annotations

import argparse
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
# The default base of the changes: the branch that a merge goes to.
DEFAULT_BASE = "origin/main"
# The areas other than the Rust package, each with the path prefixes of its
# files. A file of no area and outside `NO_CHECK` belongs to the Rust package.
AREAS: dict[str, tuple[str, ...]] = {
    "adapter": ("plugins/semctx/adapters/",),
    "installers": ("install-cli.sh", "install-cli.ps1", "tests/bootstrap_installers.py"),
    "release": (".github/scripts/verify_release_source.py", "tests/release_source.py"),
    "policy": ("scripts/check_policy.py", "scripts/policy_allowlist.py"),
}
# The files that no check reads: guides, licenses, the host tests that need
# installed hosts (`tests/hosts/`), and the configuration of the tools and of
# the workflows. A change of one runs only the policy and the format check.
NO_CHECK: tuple[str, ...] = (
    "AGENTS.md",
    "README.md",
    "docs/",
    "LICENSE-",
    ".github/workflows/",
    ".gitignore",
    ".gitattributes",
    "mise.toml",
    "prek.toml",
    "scripts/",
    "tests/hosts/",
)
# The commands of each area, in the order of `AREAS`, after the Rust package.
COMMANDS: dict[str, list[list[str]]] = {
    "rust": [
        [sys.executable, "scripts/lint_cargo.py", "clippy", "--workspace", "--all-targets",
         "--locked", "--", "-D", "warnings"],
    ],
    "adapter": [["bun", "test", "plugins/semctx/adapters/omp"]],
    "installers": [[sys.executable, "tests/bootstrap_installers.py"]],
    "release": [[sys.executable, "tests/release_source.py"]],
    "policy": [[sys.executable, "scripts/check_policy.py", "--self-test"]],
}


def run(command: list[str]) -> int:
    """Runs `command` in the repository root and returns its exit code."""
    print("check-changed:", " ".join(command), flush=True)
    return subprocess.call(command, cwd=ROOT)


def git(*arguments: str) -> list[str]:
    """Returns the lines of the standard output of git."""
    process = subprocess.run(["git", *arguments], cwd=ROOT, check=True, text=True,
                             stdout=subprocess.PIPE)
    return [line for line in process.stdout.splitlines() if line]


def changed_files(base: str) -> list[str]:
    """Returns the files that differ from the merge base of `HEAD` and `base`."""
    merge_base = git("merge-base", "HEAD", base)[0]
    files = git("diff", "--name-only", "--no-renames", merge_base)
    files += git("ls-files", "--others", "--exclude-standard")
    return sorted(set(files))


def areas_of(files: list[str]) -> list[str]:
    """Returns the areas that `files` reach, in the order of `COMMANDS`."""
    reached = set()
    for file in files:
        area = next((name for name, prefixes in AREAS.items() if file.startswith(prefixes)), None)
        if area is not None:
            reached.add(area)
        elif not file.startswith(NO_CHECK):
            reached.add("rust")
    return [name for name in COMMANDS if name in reached]


def parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="check_changed.py",
                                     description=__doc__.splitlines()[0])
    parser.add_argument("--base", default=DEFAULT_BASE,
                        help=f"the base of the changes ({DEFAULT_BASE} by default)")
    parser.add_argument("--all", action="store_true", help="select every area")
    parser.add_argument("--list", action="store_true",
                        help="print the selected areas, and run nothing")
    return parser


def main(arguments: list[str]) -> int:
    split = arguments.index("--") if "--" in arguments else len(arguments)
    options = parser().parse_args(arguments[:split])
    nextest = arguments[split + 1:]
    files = changed_files(options.base)
    areas = list(COMMANDS) if options.all else areas_of(files)
    print(f"check-changed: {len(files)} changed files; areas: {', '.join(areas) or 'none'}",
          flush=True)
    if options.list:
        return 0
    commands = [
        [sys.executable, "scripts/check_policy.py"],
        ["cargo", "fmt", "--all", "--", "--check"],
    ]
    for area in areas:
        commands += COMMANDS[area]
        if area == "rust":
            commands.append(["cargo", "nextest", "run", "--workspace", "--locked", *nextest])
    for command in commands:
        if code := run(command):
            return code
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
