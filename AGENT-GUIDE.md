# AGENTS.md — lineworker

> Canonical instructions for this repository, read by Claude Code, Codex and other
> agents. Keep it short: no file tree and no symbol index, they rot. Use `ls`, `grep`
> and the module docs instead.

lineworker is a timer-driven helper that finds stuck pull requests, repairs what it safely can and never merges. Licence: MIT OR Apache-2.0. This repository is public: nothing private
(credentials, host names, internal paths, other people's licensed material) goes in.

## Layout

- `src/classify.rs`, `src/mainline.rs`, `src/decide.rs` — the model-free detector and the decisions.
- `src/github.rs` — reads a GitHub repository; `src/scan.rs` ties them together.
- `docs/design.md` — the design; read it before changing behaviour.

## Rules worth knowing

- lineworker never merges, approves or changes branch protection. Keep it that way.
- Decisions are pure functions of what was read; keep I/O out of `classify`, `mainline` and `decide`.
- Check the default branch first, so one broken `main` is not mistaken for many broken pull requests.

## Gate

Run this before opening a pull request. CI runs the same checks.

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
python3 scripts/check-file-size.py
```

## Testing

Every feature and fix starts with a failing test: write the test, run it and see it fail, then change the
code until it passes. CI (`scripts/require-tests.py`) fails a pull request that changes production code
without changing a test; for a change that cannot have one (a pure move, a comment), write
`[skip-tests: <reason>]` in the pull request description.

Unit tests sit next to the code in `#[cfg(test)]` modules; decisions are tested with plain values, not the network. Add or update tests with every behaviour change; say in the pull request why
something cannot be tested.

## Workflow

- Work in a git worktree on a branch, never on `main`. Fetch and base the branch on the latest `origin/main`.
- `main` is protected: every change is a pull request with green CI. Never push to `main`.
- A large pull request (more than 200 changed lines without lockfiles, or more than 10 files) links an issue:
  `Closes #N`. Open the issue yourself when there is none, and also for a problem you find during other
  work or a request made in chat. CI checks it (`scripts/require-issue.py`); Dependabot is exempt.
- Open the pull request first, without auto-merge: `gh pr create --title "fix: what changed" --body-file body.md`.
  Run `/code-review` on it and fix the confirmed findings and push. Then mark the review done with a
  comment that names the current head:
  `gh pr comment <url> --body "<!-- code-review: done --> head $(git rev-parse HEAD): findings fixed"` (run from the branch's checkout, after the push).
  Only then turn auto-merge on: `gh pr merge --auto --squash`. If a session ends before that, the scheduled
  `rearm` job (`dependabot-automerge.yml`, from `ansromanov/ci-workflows`) arms a pull request whose owner's marker
  names its current head, or merges it at once when it is already mergeable; a new commit voids the marker. To hold a marked pull request, convert it to a
  draft (turning auto-merge off is not enough). Then handle the review-bot threads (`gh-pr-threads wait|list|resolve`) and follow
  `gh pr checks --watch`. Never merge by hand or with `--admin`. Small tasks of one subsystem go into one pull
  request (`Closes #A`, `Closes #B`). Dependabot's pull requests get auto-merge from
  `dependabot-automerge.yml`; the same workflow arms a marked pull request as the owner (`RELEASE_TOKEN`).
- The review is the author's own `/code-review` and the marker comment above; there is no review-bot check in
  CI (the Kilo bot is not installed for this owner). The `code-review` check
  (`.github/workflows/code-review.yml`, from `ansromanov/ci-workflows`) is green only when the marker names the current head.
- Commit messages and pull request titles are [Conventional Commits](https://www.conventionalcommits.org)
  (`feat:`, `fix:`, `docs:`, `refactor:`, `ci:`, `chore:`); the changelog and versions come from them.
- On pull requests, changed production files stay within the configured limit (default 800); an existing
  over-limit file must not grow. On `main`, the full check enforces the limit across all production files.
- Update the documentation in the same pull request as the behaviour: README.md and `docs/design.md`.
- Releases are automatic except the decision to publish: after every merge to `main`, `release-pr.yml`
  keeps the pull request `chore(release): vX.Y.Z` up to date (the version and the notes come from the
  Conventional Commits). The owner merges it to publish. Never bump the version or write release notes by hand.
  See [RELEASING.md](RELEASING.md).
- Never commit secrets. CI scans for them; a finding is a blocker, not noise.
