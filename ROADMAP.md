# Roadmap

What is planned, in the order it is likely to land. It is a direction, not a promise; the issues
are the source of truth, and the design is in [docs/design.md](https://github.com/ansromanov/lineworker/blob/main/docs/design.md). GitHub is built
and tested first, Gitea second.

## Now (0.7 and what follows)

Released: detection and classification, queueing, infrastructure reruns, hand-overs, fail-closed
marker trust, several forge servers (`[[forge]]`), discovery from owners and GitHub App
installations, neutral defaults, a planner/executor/state split ([ADR 0001](https://github.com/ansromanov/lineworker/blob/main/docs/adr/0001-planner-executor-state.md)),
a `[model]` access section, a generic webhook, rate-limit backoff, deployment examples.

In progress:

- Newcomer and contributor documentation ([#111](https://github.com/ansromanov/lineworker/issues/111)).
- CI on Windows ([#112](https://github.com/ansromanov/lineworker/issues/112)), fuzzing the parsers
  ([#113](https://github.com/ansromanov/lineworker/issues/113)), a docs site
  ([#114](https://github.com/ansromanov/lineworker/issues/114)).

## Next

- Conditional requests (ETag) and skipping repositories without open pull requests, which need a
  state store that survives runs ([#88](https://github.com/ansromanov/lineworker/issues/88)).
- A GitHub check run instead of marker comments, with a commit status on Gitea
  ([#89](https://github.com/ansromanov/lineworker/issues/89)).
- Conflict repair without a model: lock files and generated files
  ([#33](https://github.com/ansromanov/lineworker/issues/33)).

## Later

- Repair with Claude Code headless, with usage accounting and budgets
  ([#34](https://github.com/ansromanov/lineworker/issues/34)); model access follows the
  `[model]` section (an API key by default).
- A review step: one advisory review per head ([#69](https://github.com/ansromanov/lineworker/issues/69)).
- Deduplicating the red-default-branch notice in lineworker itself, so every notifier can carry it
  ([#101](https://github.com/ansromanov/lineworker/issues/101)).

## Not planned

lineworker will not merge, approve, resolve review threads, force-push or change branch
protection. See [Deliberately not built](https://github.com/ansromanov/lineworker/blob/main/docs/design.md#deliberately-not-built).
