#!/usr/bin/env python3
"""Fail closed: every job the `ok` aggregator needs must have succeeded.

A job listed in ALLOW_SKIPPED may also be `skipped` (it runs only for some events).
Anything else - failure, cancelled, skipped, an empty or unknown result - fails.

Environment: NEEDS (the `toJSON(needs)` of the workflow), ALLOW_SKIPPED (comma list),
EVENT_NAME (on `pull_request` nothing in ALLOW_SKIPPED may be skipped),
ALLOW_SKIPPED_ALWAYS (comma list: jobs a `changes` job may skip in any event, e.g. on a
pull request that does not touch their inputs).
"""
import json
import os
import sys


def bad_jobs(needs, allow_skipped, event="", always_skippable=()):
    if event == "pull_request":
        allow_skipped = ()  # the pull-request-only jobs must have run
    allow_skipped = set(allow_skipped) | set(always_skippable)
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
    try:
        needs = json.loads(os.environ["NEEDS"])
        if not isinstance(needs, dict):
            raise ValueError("not a JSON object")
    except (KeyError, ValueError) as e:
        print(f"NEEDS must hold the JSON of the needs context: {e!r}", file=sys.stderr)
        return 1
    allow = {n.strip() for n in os.environ.get("ALLOW_SKIPPED", "").split(",") if n.strip()}
    for name, job in needs.items():
        print(f"{name}: {job.get('result')!r}")
    always = {n.strip() for n in os.environ.get("ALLOW_SKIPPED_ALWAYS", "").split(",") if n.strip()}
    bad = bad_jobs(needs, allow, os.environ.get("EVENT_NAME", ""), always)
    if bad:
        print("not successful: " + ", ".join(bad), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
