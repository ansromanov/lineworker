#!/usr/bin/env python3
"""List the open pull requests whose review is done, so auto-merge can be turned on for them.

The owner's rule: a pull request merges by itself once CI is green and no review comment is
open; the author reviews it (`/code-review`) before that. After the review and its fixes the
author leaves a comment with the marker `<!-- code-review: done -->` and the full SHA of the
head commit. A session that ends before it turns auto-merge on would leave a green pull
request hanging, so the scheduled `rearm` job of dependabot-automerge.yml arms it instead.

A pull request is listed only when all of these hold:
- it is not a draft, its branch is in this repository (not a fork) and its title does not
  start with `chore(release)` (the owner merges release pull requests himself);
- auto-merge is not on yet, and it is not Dependabot's (that path has its own step);
- a comment written by the repository owner (`author_association == OWNER`) holds the marker
  and the SHA of the current head. A new commit makes an older marker void.

The script only reads. It prints `NUMBER HEAD_SHA` per line on stdout and the reason for
every pull request on stderr; the workflow arms each with `--match-head-commit`.

Usage: arm-reviewed.py
Environment: GH_TOKEN (read access is enough), REPO (owner/name).
"""

from __future__ import annotations

import json
import os
import re
import sys
import urllib.request
from typing import Any, Callable, Dict, List, Tuple

MARKER = "<!-- code-review: done -->"
EXEMPT_AUTHORS = {"dependabot[bot]", "app/dependabot"}
RELEASE_PR = re.compile(r"^chore\(release\)")
PAGE = 100

# typing aliases, not `X | Y`: CI runners may still run Python 3.9.
Item = Dict[str, Any]


def names_head(body: str, sha: str) -> bool:
    """The comment holds the marker and the full SHA as a word of its own."""
    if MARKER not in body or not re.fullmatch(r"[0-9a-fA-F]{40}", sha):
        return False
    return re.search(r"(?<![0-9a-f])" + sha.lower() + r"(?![0-9a-f])", body.lower()) is not None


def decide(repo: str, pr: Item, comments: List[Item]) -> Tuple[bool, str]:
    """(arm or not, reason) for one open pull request and its issue comments."""
    if (pr.get("user") or {}).get("login") in EXEMPT_AUTHORS:
        return False, "Dependabot pull requests are armed by the Dependabot step"
    if pr.get("draft"):
        return False, "a draft"
    head = pr.get("head") or {}
    head_repo = (head.get("repo") or {}).get("full_name") or ""
    if head_repo.lower() != repo.lower():
        return False, "the branch is in a fork"
    if RELEASE_PR.match((pr.get("title") or "").lstrip()):
        return False, "a release pull request; the owner merges it"
    if pr.get("auto_merge"):
        return False, "auto-merge is already on"
    sha = head.get("sha") or ""
    marked = [c for c in comments if MARKER in (c.get("body") or "")]
    if not marked:
        return False, "no review marker comment"
    by_owner = [c for c in marked if c.get("author_association") == "OWNER"]
    if not by_owner:
        return False, "the review marker is not written by the repository owner"
    if not any(names_head(c.get("body") or "", sha) for c in by_owner):
        return False, f"no owner's review marker names the current head {sha[:12]}"
    return True, f"the owner's review marker names the current head {sha[:12]}"


def collect(fetch_page: Callable[[int], List[Item]]) -> List[Item]:
    """Every item of a paginated list: follow `page` until a page comes back short."""
    items: List[Item] = []
    page = 1
    while True:
        batch = fetch_page(page)
        items.extend(batch)
        if len(batch) < PAGE:
            return items
        page += 1


def fetch_all(url: str, token: str) -> List[Item]:
    def fetch_page(page: int) -> List[Item]:
        separator = "&" if "?" in url else "?"
        request = urllib.request.Request(
            f"{url}{separator}per_page={PAGE}&page={page}",
            headers={"Authorization": f"Bearer {token}", "Accept": "application/vnd.github+json"},
        )
        with urllib.request.urlopen(request, timeout=30) as response:
            return json.load(response)

    return collect(fetch_page)


def main() -> int:
    repo, token = os.environ.get("REPO", ""), os.environ.get("GH_TOKEN", "")
    if not (repo and token):
        print(__doc__, file=sys.stderr)
        return 2
    api = f"https://api.github.com/repos/{repo}"
    for pr in fetch_all(f"{api}/pulls?state=open", token):
        number = pr.get("number")
        comments: List[Item] = []
        if not pr.get("draft") and not pr.get("auto_merge"):
            comments = fetch_all(f"{api}/issues/{number}/comments", token)
        armed, reason = decide(repo, pr, comments)
        print(f"[arm-reviewed] #{number}: {'arm' if armed else 'skip'}: {reason}", file=sys.stderr)
        if armed:
            print(f"{number} {pr['head']['sha']}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
