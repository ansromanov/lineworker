#!/usr/bin/env python3
"""Fail closed: every job the `ok` aggregator needs must have succeeded.

A job listed in ALLOW_SKIPPED may also be `skipped` (it runs only for some events).
Anything else - failure, cancelled, skipped, an empty or unknown result - fails.

Environment: NEEDS (the `toJSON(needs)` of the workflow), ALLOW_SKIPPED (comma list).
"""
import json
import os
import sys


def bad_jobs(needs, allow_skipped):
    if not needs:
        return ["(no needed jobs)"]
    bad = []
    for name, job in needs.items():
        result = job.get("result")
        if result == "success" or (result == "skipped" and name in allow_skipped):
            continue
        bad.append(name)
    return bad


def main():
    needs = json.loads(os.environ["NEEDS"])
    allow = {n.strip() for n in os.environ.get("ALLOW_SKIPPED", "").split(",") if n.strip()}
    for name, job in needs.items():
        print(f"{name}: {job.get('result')!r}")
    bad = bad_jobs(needs, allow)
    if bad:
        print("not successful: " + ", ".join(bad), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
