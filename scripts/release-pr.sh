#!/usr/bin/env bash
# Keeps the release pull request up to date. .github/workflows/release-pr.yml runs it after
# every push to main. The next version comes from the Conventional Commits since the last tag
# (git-cliff --bumped-version and the [bump] rules in cliff.toml); scripts/set-version.sh
# writes it into the version files, the new section is added to CHANGELOG.md, and the result is pushed to
# the branch release/next with the pull request "chore(release): vX.Y.Z" whose description is
# the release notes. The owner merges that pull request to publish; release-tag.yml then tags
# the merge. With nothing releasable since the last tag, an open release pull request is closed.
#
# Needs git, git-cliff and gh (GH_TOKEN). DRY_RUN=1 changes nothing remote and prints the plan.
set -euo pipefail

branch=release/next
last=$(git describe --tags --abbrev=0 --match 'v[0-9]*' 2>/dev/null || true)
next=$(git-cliff --bumped-version 2>/dev/null)
next="v${next#v}"
if [[ ! "$next" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "git-cliff gave no SemVer version: $next" >&2
  exit 1
fi
# Automation never decides 1.0 or a later major: a major version >= 1 needs the file STABLE (docs/versioning.md).
major=${next#v}
major=${major%%.*}
if (( 10#$major >= 1 )) && [[ ! -s "$(git rev-parse --show-toplevel)/STABLE" ]]; then
  echo "Refusing to release $next: major version >= 1 needs the owner's decision." >&2
  echo "Add a file STABLE (one line: date and link to the 'Ready for 1.0' issue) to the repository root, see docs/versioning.md." >&2
  exit 1
fi

open_pr() {
  [[ -n "${DRY_RUN:-}" ]] && return 0
  gh pr list --head "$branch" --state open --json number --jq '.[0].number // empty'
}

if [[ "$next" == "$last" ]]; then
  echo "Nothing to release since $last."
  pr=$(open_pr)
  if [[ -n "$pr" ]]; then
    gh pr close "$pr" --delete-branch --comment "No feat, fix or breaking change since $last any more."
  fi
  exit 0
fi

git switch --quiet -C "$branch"
scripts/set-version.sh "${next#v}"
notes=$(git-cliff --unreleased --tag "$next" --strip header)
# Add the new section above the newest release; the header and earlier entries, including
# anything written by hand, stay as they are.
NOTES="$notes" python3 - <<'PY'
import os, pathlib
path = pathlib.Path("CHANGELOG.md")
text = path.read_text() if path.exists() else "# Changelog\n"
lines = text.splitlines(keepends=True)
at = next((i for i, line in enumerate(lines) if line.startswith("## ")), len(lines))
# A stale "Unreleased" section is replaced by the release it became.
if at < len(lines) and lines[at].lower().startswith("## unreleased"):
    end = next((i for i in range(at + 1, len(lines)) if lines[i].startswith("## ")), len(lines))
    del lines[at:end]
section = os.environ["NOTES"].strip() + "\n\n"
path.write_text("".join(lines[:at]) + ("\n" if at and lines[at - 1].strip() else "") + section + "".join(lines[at:]))
PY
body="Merging this publishes $next. Everything here is generated from the Conventional Commits since ${last:-the start}; it is updated after every merge to main.

$notes

[skip-tests: generated release pull request]"

git add -A
git -c user.name="github-actions[bot]" -c user.email="41898282+github-actions[bot]@users.noreply.github.com" \
  commit --quiet -m "chore(release): $next"

if [[ -n "${DRY_RUN:-}" ]]; then
  echo "Would push $branch and open or update: chore(release): $next"
  git --no-pager show --stat --oneline HEAD
  printf '%s\n' "$body"
  exit 0
fi

git push --quiet --force origin "$branch"
pr=$(open_pr)
if [[ -n "$pr" ]]; then
  gh pr edit "$pr" --title "chore(release): $next" --body "$body"
else
  gh pr create --base main --head "$branch" --title "chore(release): $next" --body "$body"
fi
