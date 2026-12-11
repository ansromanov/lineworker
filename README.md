# lineworker

**Keeps your pull requests moving: finds the stuck ones, repairs what it safely can, never merges.**

[![CI](https://github.com/ansromanov/lineworker/actions/workflows/ci.yml/badge.svg)](https://github.com/ansromanov/lineworker/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

When AI agents open pull requests, the agent that opened one is often gone by the time it breaks.
The pull request then sits red, in conflict, or out of the merge queue until someone looks.
lineworker is the one who looks, on a timer:

- a **detector without a model** sorts open pull requests into red, removed from the queue, in
  conflict, green and not queued, or green but blocked by a review bot's unresolved threads or a
  missing code review, and checks the default branch first, so that one broken
  `main` is not mistaken for many broken pull requests;
- **cheap fixes need no model**: a green pull request is queued, a flaky infrastructure step is rerun
  once, a conflict in a lock file or a generated index is resolved by regenerating it, and a head
  the queue rejected is not put back until something changed;
- **a repair** runs Claude Code headless in a clean workspace for what remains, pushes one commit
  only if the repository's own fast check passes, and reports what it spent;
- whatever it cannot fix goes to a person as **one label, one comment, one message**.

It never merges, approves or changes branch protection. Repairing conflicts comes first, because
that is what keeps pull requests waiting for hours after their authors are gone.

## Status

Early. The decisions are built and tested (`src/classify.rs`, `src/mainline.rs`, `src/decide.rs`);
lineworker reads a GitHub or Gitea repository and says what it would do:

```bash
GITHUB_TOKEN=... lineworker scan --github owner/repo
GITEA_URL=https://gitea.example.com GITEA_TOKEN=... lineworker scan --gitea owner/repo
```

Commits pushed straight to the default branch are reported as bypass merges unless the
configuration expects them (an automation's image updates, for example):
`lineworker scan --github owner/repo --config lineworker.toml`, see
[Configuration](docs/design.md#configuration).

```text
acme/shop · default branch main: green
#41 feat: refunds
  conflict for 3 h → would repair the conflict
#42 fix: typo
  green, not queued for 2 h → would put it into the merge queue
#43 WIP: new checkout
  skipped: not ready (title)
```

Act mode does what needs no model, for every repository of the configuration. Without
`--apply` it only prints what it would write:

```bash
GITHUB_TOKEN=... lineworker run --config lineworker.toml           # dry run
GITHUB_TOKEN=... lineworker run --config lineworker.toml --apply   # writes
```

It queues a green pull request nobody queued (GitHub auto-merge where the repository allows it,
`gitea-mq` where its check is required), reruns an infrastructure failure once per head (GitHub
Actions), and hands the rest to a person with one label and one comment, once per head. It never
merges, approves, resolves a review thread or force-pushes, and leaves release pull requests
(`chore(release)…` and the like) alone. The token needs to comment, label, enable auto-merge and rerun jobs.

lineworker works on its own. With a `[chappe]` section in the configuration it first asks
[chappe](https://github.com/ansromanov/chappe), the coordination chat for AI agents, who works on
a pull request's branch: a working session gets one notice (what is wrong, what lineworker will
do and when) and the pull request is left alone for a while; an idle author or nobody, and
lineworker acts itself. A hand-over to a person also sends one chappe message (to the session
on the branch, or the owner), and a red default branch is one message about the merge it
followed, once per red period. The token is read from a file. See
[Telling the author](docs/design.md#telling-the-author-chappe).

Next: conflict repair without a model (lock files, generated files), then repair with Claude
Code. The plan is in [`docs/design.md`](docs/design.md).

## Run in Kubernetes

Each release publishes `ghcr.io/ansromanov/lineworker:<version>` (static binary, runs as user 65534, no
shell). One run is one pass and exits, and state lives in marked pull request comments, so a
`CronJob` with `concurrencyPolicy: Forbid` fits:

```yaml
containers:
  - name: lineworker
    image: ghcr.io/ansromanov/lineworker:<version>
    args: ["run", "--config", "/config/lineworker.toml"]   # add --apply to let it act
    envFrom: [{ secretRef: { name: lineworker } }]          # GITHUB_TOKEN, GITEA_URL, GITEA_TOKEN
    volumeMounts: [{ name: config, mountPath: /config }]    # a ConfigMap with lineworker.toml
```

Tokens come from environment variables or, for chappe, from a file (`token_file`); never from
arguments. Repositories of several GitHub owners are served through a GitHub App
(`[github.app]` with `app_id` and `private_key_file`, see
[Authenticating to GitHub](docs/design.md#authenticating-to-github)); it wins over `GITHUB_TOKEN`.

## Build

```bash
cargo build
cargo test
```

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.
