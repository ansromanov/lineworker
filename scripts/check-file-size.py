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


def line_count(path: Path) -> int:
    with path.open(encoding="utf-8") as source:
        return sum(1 for _ in source)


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


def changed_files(base_ref: str) -> set[str]:
    return set(git_output("diff", "--name-only", f"{base_ref}...HEAD").splitlines())


def base_line_counts(base_ref: str, names: set[str]) -> dict[str, int]:
    counts = {}
    for name in names:
        result = subprocess.run(
            ["git", "show", f"{base_ref}:{name}"],
            capture_output=True,
            text=True,
            encoding="utf-8",
        )
        if result.returncode == 0:
            counts[name] = len(result.stdout.splitlines())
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
        changed = changed_files(args.changed_from)
        relevant = changed & current.keys()
        base = base_line_counts(args.changed_from, relevant)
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
