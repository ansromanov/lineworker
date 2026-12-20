#!/usr/bin/env python3
"""Check production source file sizes on a PR or across the full tree."""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
from pathlib import Path

DEFAULT_LIMIT = 800
ROOTS = ("src",)
SUFFIXES = (".rs",)


def is_test(path: Path) -> bool:
    name = path.name
    return (
        name.endswith("_test.rs")
        or name in ("tests.rs", "test.rs")
        or "tests" in path.parts
    )


def count_lines(data: bytes) -> int:
    """Count lines by \\n only, plus a trailing line without a newline."""
    return data.count(b"\n") + (1 if data and not data.endswith(b"\n") else 0)


def line_count(path: Path) -> int:
    return count_lines(path.read_bytes())


def production_files() -> list[Path]:
    found: list[Path] = []
    for root in ROOTS:
        base = Path(root)
        if not base.is_dir():
            print(f"[file-size] missing source directory: {root}", file=sys.stderr)
            raise SystemExit(2)
        found.extend(
            path
            for path in base.rglob("*")
            if path.is_file() and path.suffix in SUFFIXES and not is_test(path)
        )
    return sorted(found)


def check_sizes(
    current: dict[str, int],
    base: dict[str, int],
    changed: set[str] | None,
    limit: int,
) -> list[str]:
    """Return size violations; changed=None checks the complete current tree."""
    names = current if changed is None else current.keys() & changed
    problems = []
    for name in sorted(names, key=lambda item: -current[item]):
        lines = current[name]
        if changed is None:
            if lines > limit:
                problems.append(f"{name}: {lines} lines over the limit ({limit}); split the module")
            continue

        previous = base.get(name)
        if previous is not None and previous > limit:
            if lines > previous:
                problems.append(f"{name}: grew from {previous} to {lines} lines; split the module")
        elif lines > limit:
            problems.append(f"{name}: {lines} lines over the limit ({limit}); split the module")
    return problems


def git_output(*args: str) -> str:
    return subprocess.run(
        ["git", *args], check=True, capture_output=True, text=True, encoding="utf-8"
    ).stdout


def merge_base(base_ref: str) -> str:
    return git_output("merge-base", base_ref, "HEAD").strip()


def changed_files(base: str) -> dict[str, str]:
    """Map each changed path to its path at `base` (differs for renames)."""
    tokens = git_output("diff", "--name-status", "-M", "-z", f"{base}...HEAD").split("\0")
    changed: dict[str, str] = {}
    i = 0
    while i + 1 < len(tokens):
        status = tokens[i]
        if status.startswith(("R", "C")):
            changed[tokens[i + 2]] = tokens[i + 1]
            i += 3
        else:
            changed[tokens[i + 1]] = tokens[i + 1]
            i += 2
    return changed


def base_line_counts(base: str, paths: dict[str, str]) -> dict[str, int]:
    counts = {}
    for name, old_name in paths.items():
        result = subprocess.run(["git", "show", f"{base}:{old_name}"], capture_output=True)
        if result.returncode == 0:
            counts[name] = count_lines(result.stdout)
    return counts


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--changed-from", metavar="REF", help="check production files changed from REF")
    mode.add_argument("--full", action="store_true", help="check every production file (default)")
    args = parser.parse_args()

    try:
        limit = int(os.environ.get("FILE_SIZE_LIMIT", DEFAULT_LIMIT))
    except ValueError:
        print("[file-size] FILE_SIZE_LIMIT must be an integer", file=sys.stderr)
        return 2
    if limit < 1:
        print("[file-size] FILE_SIZE_LIMIT must be positive", file=sys.stderr)
        return 2

    files = production_files()
    current = {path.as_posix(): line_count(path) for path in files}
    if args.changed_from:
        base_commit = merge_base(args.changed_from)
        paths = changed_files(base_commit)
        changed = set(paths)
        base = base_line_counts(base_commit, {n: p for n, p in paths.items() if n in current})
    else:
        changed = None
        base = {}

    problems = check_sizes(current, base, changed, limit)
    if problems:
        print("\n".join(problems))
        return 1
    scope = "changed production files" if changed is not None else "production files"
    print(f"[file-size] {scope} are within {limit} lines")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
