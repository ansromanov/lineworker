<p align="center">
  <img src="docs/logo.png" alt="lineworker" width="160">
</p>

<h1 align="center">lineworker</h1>

<p align="center"><b>Keeps your pull requests moving: finds the stuck ones, repairs what it safely can, never merges.</b></p>

<p align="center">
  <a href="https://github.com/ansromanov/lineworker/actions/workflows/ci.yml"><img src="https://github.com/ansromanov/lineworker/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/ansromanov/lineworker/releases"><img src="https://img.shields.io/github/v/release/ansromanov/lineworker" alt="Release"></a>
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" alt="License: MIT OR Apache-2.0"></a>
</p>

When AI agents open pull requests, the agent that opened one is often gone by the time it breaks.
The pull request then sits red, in conflict, or out of the merge queue until someone looks.
lineworker is the one who looks, on a timer. It works with **GitHub** (first) and **Gitea**.

- **Who it is for:** anyone who runs AI agents (or a busy team) that open pull requests on GitHub
  or Gitea and wants the stuck ones noticed without watching them: maintainers of one repository
  and people running a fleet of them.
- **What it never does:** merge, approve, force-push or change branch protection; it resolves a
  review thread only after a model fixed or answered it with evidence (opt-in, GitHub). It queues a green pull request, reruns an infrastructure failure once, repairs a
  conflict that is only in files a repository regenerates (when the repository opts in), and
  hands the rest to a person with one label and one comment.
- **Status:** 0.x. Detection, queueing, reruns, hand-overs and conflict repair without a model
  (opt-in) work; repair of conflicts and of red checks with Claude Code headless is built
  (opt-in per repository and per case, not yet run against a real model). See the
  [roadmap](ROADMAP.md).

## What it does

On every run lineworker reads the open pull requests of the repositories you list and puts each
one into a class, without a model:

| Class | What it means | What lineworker does |
|---|---|---|
| Red | a required check failed | reruns an infrastructure failure once (GitHub Actions; Gitea has no API for it); with `[repository.repair.model]` and `cases = ["conflict", "red"]`, gives the end of the failed checks' logs to Claude Code headless (`claude -p`) as data and pushes one commit on the head only if the fast check passes; otherwise hands it over (saying when the log could not be read or too many checks failed) |
| Removed from the queue | the merge queue dropped the current head | does not put it back until something changed |
| Conflict | the branch cannot merge | with `[repository.repair]`, when every conflict is in a file the repository regenerates (a lock file, a generated index): merges the base, regenerates, runs the fast check and pushes one merge commit; with `[repository.repair.model]`, other conflicts go to Claude Code headless (`claude -p`), and one merge commit is pushed only if the fast check passes; otherwise hands it over |
| Not queued | green, but nobody queued it | queues it (GitHub auto-merge; on any forge, a queue that reacts to a label with `merge_queue = "label"`; other queues, such as `gitea-mq`, as optional adapters) |
| Unresolved threads | green, but threads of a review bot you named are open | with `[repository.repair.model]` and `cases = ["threads"]` (GitHub, local runner), gives each thread's file, line and text to Claude Code headless as data; the model fixes the code (pushed only if the fast check passes) or says why the finding is no problem; lineworker then replies with that evidence and resolves only the threads the model addressed, and hands the rest over with their text; otherwise hands it over |
| Not reviewed | green, but (when configured) its author left no code-review marker | hands it over |
| Awaiting review | every other required check is green or pending, and only the `code-review` check waits for the review marker of the current head (needs the marker configured) | tells the branch at once (no quiet window) with the reason `awaiting-review`; chappe routes it to the branch, the developers, then the coordinator, never the owner (chappe with the reason, 0.11 or later; an older server refuses it and lineworker logs it and tries again next pass); never handed to the owner |
| Moving, skipped | running checks, drafts, `WIP:`, a person's open "request changes", release pull requests (titles and labels of the usual release tools; configurable with `release_titles` and `release_labels`) | leaves it alone |

Model repair has limits beyond the per-repository budgets: `[model] repairs_per_day`, `tokens_per_day` and `cost_usd_per_day` cap the whole installation (one run can overshoot a token or cost limit, since its spend is known only when it returns), and `[repository.repair.model] disable_after_failures` (default 3) switches model repair off for a repository after that many attempts in a row that pushed nothing. With `auth = "subscription"`, `subscription_max_share_5h` and `subscription_max_share_week` (0 < x <= 1) keep a share of the five-hour and weekly limits free: no model run starts while that window is at or above the share, and unknown usage holds the run (local runner only; see "Shares of a subscription's limits" in [docs/design.md](docs/design.md)).

Review (opt-in, `review = true` on a `[[repository]]`, which needs `[model]` and `[repository.repair.model]` for its model and limits): once per head of an open, ready pull request (not Dependabot's, not a release), Claude Code headless reads the branch with read-only tools and the diff as data, and lineworker posts one advisory comment, at most ten findings with file, line and confidence, marked with the head so it is not repeated (with `review_inline = true`, on GitHub, as a pull request review whose findings on a line of the diff are inline comments; the others stay in its text). It never approves, requests changes or blocks, and repair does not act on it; its runs count in `repairs_per_day`, `tokens_per_day` and `cost_usd_per_day`.

A pull request waits `quiet_secs` (10 minutes by default) before a repair or hand-over, with no
new commit or comment from its author. A green pull request nobody queued and an eligible one-time
infrastructure rerun act on the next pass; `not_queued_secs` can set a longer queueing wait.
lineworker checks the default branch first, so that one broken `main` is not mistaken for many
broken pull requests, and it reports commits that reached the default branch without going through
the queue. With `main_red_enabled = true` for a repository, a red default-branch head is traced
to its merged pull request and sent through the branch-session `main-red` hand-over. After
`main_red_wait_secs` (600 seconds by default) with no open fix pull request, GitHub can open a
model-generated repair proposal. This opt-in path is GitHub-only and fails closed when the
merged pull request, failed-check logs, or current branch head cannot be read.
The proposal branch name is the durable per-head dedupe marker; an unreadable branch ref blocks
another attempt. GitHub's Actions run attempt also records an infrastructure rerun, so this guard
does not depend on the optional state store.

**It never merges, approves, force-pushes or changes branch protection, and it resolves a
review thread only after a model fixed or answered it (opt-in).** Whatever it cannot fix goes to a person as one label, one comment and (with an optional notifier such as
[chappe](#telling-the-author-optional-chappe)) one message, once per head commit. State lives in marked pull
request comments, so lineworker itself is stateless: run it from cron, a systemd timer, a CI
schedule or a Kubernetes `CronJob`.

## Install

Pick one.

**A release binary** (Linux and macOS, `x86_64` and `aarch64`; static on Linux):

```bash
os=linux arch=x86_64     # or macos / aarch64
curl -fsSLO "https://github.com/ansromanov/lineworker/releases/latest/download/lineworker-$os-$arch.tar.gz"
curl -fsSLO "https://github.com/ansromanov/lineworker/releases/latest/download/SHA256SUMS"
sha256sum --ignore-missing -c SHA256SUMS      # shasum -a 256 -c on macOS
tar -xzf "lineworker-$os-$arch.tar.gz" && install "lineworker-$os-$arch/lineworker" ~/.local/bin/
lineworker --version
```

**A container image** (`linux/amd64` and `linux/arm64`, no shell, runs as a non-root user):

```bash
docker run --rm ghcr.io/ansromanov/lineworker:latest --version
```

**From source** (Rust 1.90 or newer):

```bash
cargo install --git https://github.com/ansromanov/lineworker
```

## Quick start

Five minutes, on a repository of your own or someone else's, GitHub first.

1. Look first, with no token and nothing written. A public repository can be read without one
   (60 requests an hour):

   ```bash
   lineworker scan --github owner/repo
   ```

   With a token (`GITHUB_TOKEN` or `GH_TOKEN`, read access to pull requests and checks) the limit
   is far higher and private repositories work. For Gitea:

   ```bash
   GITEA_URL=https://gitea.example.com GITEA_TOKEN=... lineworker scan --gitea owner/repo
   ```

   The output looks like this (an example):

   ```text
   acme/shop · default branch main: green
   #41 feat: refunds
     conflict for 3 h → would repair the conflict
   #42 fix: typo
     green, not queued for 2 h → would put it into the merge queue
   #43 WIP: new checkout
     skipped: not ready (title)
   ```

2. Write a configuration for every repository you want watched (`lineworker.toml`); the
   [Authentication](#authentication) section says how to run as a GitHub App instead of with a
   personal token:

   ```toml
   [[repository]]
   name = "acme/shop"            # GitHub, the default

   [[repository]]
   name = "acme/deploy"
   forge = "gitea"               # needs GITEA_URL
   ```

3. Do a dry run for all of them, then let it write:

   ```bash
   lineworker run --config lineworker.toml           # prints what it would write
   lineworker run --config lineworker.toml --apply   # writes: queue, rerun, label, comment
   ```

   Without `--apply` nothing is written, to a forge or to a notifier. Read a dry run for a few
   days before adding `--apply`. Schedule the second command (every five minutes is a good
   start; a run is one pass and exits): ready-made examples for Kubernetes and systemd are in
   [`deploy/`](deploy).

Every option of the configuration is documented in
[docs/design.md](docs/design.md#configuration): per-repository merge method, which review bots'
threads block, which direct pushes to the default branch are expected (an automation that pushes
image updates, for example), what counts as an infrastructure failure, and more. A misspelt key is
an error, not a silent default.

## Authentication

A token read from the environment is enough for one owner:

| Forge | Variables | What it needs |
|---|---|---|
| GitHub | `GITHUB_TOKEN` or `GH_TOKEN` (`GITHUB_API_URL` for GitHub Enterprise) | the permissions below |
| Gitea | `GITEA_URL`, `GITEA_TOKEN` | a token of an account that can read the repositories and, to write, comment and label (and create the hand-off label once, if the repository lacks it) |

**Fine-grained GitHub token.** Select the repositories, then these repository permissions:

| Run | Permissions |
|---|---|
| Dry run (no `--apply`) | Metadata, Contents, Pull requests, Checks, Commit statuses, **Actions**: read |
| `--apply` | the same, and Pull requests, Issues, Actions: **write** |

Where each comes from (the endpoints are in `src/github.rs` and `src/github_write.rs`): Contents,
for the commits of the default branch and a commit's files; Pull requests, for the pull requests,
their reviews and review threads (GraphQL); Checks and Commit statuses, for the checks and
statuses of a head; Metadata and the rules of the default branch; Actions, for the scheduled runs
of the default branch, the jobs and their logs (an infrastructure failure is told from the log),
and, as write, rerunning failed jobs; Issues write (or Pull requests write: GitHub accepts
either) for comments and labels; Pull requests write for enabling auto-merge. Reading the
issue comments needs Issues or Pull requests read. Actions read is not in the short list some
guides give, but the code reads workflow runs and jobs; without it those reads fail, and
lineworker then cannot tell an infrastructure failure or read the scheduled run. The Checks
write permission is needed only for `state = "checks"`, and only a GitHub App can create check
runs.

This was derived from the code and from GitHub's table of
[permissions for fine-grained tokens](https://docs.github.com/en/rest/authentication/permissions-required-for-fine-grained-personal-access-tokens),
not tried against a real token. Not confirmed there: the permission for reading check runs
(Checks: read is documented elsewhere), and what the GraphQL `enablePullRequestAutoMerge`
mutation needs (the table covers only REST; Pull requests write is the expectation).

More than one server (two Gitea instances, GitHub Enterprise next to github.com), or tokens in files
rather than the environment: describe each in a `[[forge]]` section and let a repository name it with
`forge = "<name>"`; see [Forge servers](docs/design.md#forge-servers). Instead of listing every
repository, give a forge `owners` (and `include` / `exclude` patterns): see
[Discovering repositories](docs/design.md#discovering-repositories).

A fine-grained GitHub token has one owner, and a personal token makes lineworker act as you. To
serve repositories of **several owners**, and to have its comments come from `lineworker[bot]`, run
it as a **GitHub App**:

```toml
[github.app]
app_id = 123456
private_key_file = "/etc/lineworker/github-app/private-key.pem"
```

Create the app without a webhook, give it these repository permissions, generate a private key and
install it on every owner you watch:

| Permission | Access |
|---|---|
| Metadata, Contents, Checks, Commit statuses | read |
| Pull requests, Issues, Actions | read and write |

The app wins over `GITHUB_TOKEN` when both are set; a repository where it is not installed is
reported and skipped. Details: [Authenticating to GitHub](docs/design.md#authenticating-to-github).
Tokens and keys are read from the environment or from files, never from arguments, and are never
logged.

## Telling the author (optional: chappe)

lineworker works on its own: the notifier is `none` by default. chappe is one optional notifier.
With a `[chappe]` section it first asks
[chappe](https://github.com/ansromanov/chappe), a coordination chat for AI agents, who works on a
pull request's branch: a working session gets one notice (what is wrong, what lineworker will do
and when) and the pull request is left alone for a while; an idle author or nobody, and lineworker
acts itself. Before it hands a pull request nobody works on to a person, it sends the ordinary
notice (`checks-red`, `not-merging` or `review-threads`) to the branch, which chappe 0.10.0 or later
offers to the project's developers (`chappe take`), and waits `offer_secs` (an hour by default) or
until a new push; a repair with a model runs before that. Even then it hands over only a pull
request that has had no new push for `handover_after_secs` (four hours by default), since developer
sessions often repair it later; a push starts the offer over. When chappe has no developer to offer
it to and gives it to the owner, the hand-over follows after that quiet time without a second message. A red default branch is one message about the merge it followed, once per red period.
For conflict and red handovers, the decision sequence is branch session, model repair after the
session notice wait, then the owner. A pull request that needs the owner gets the label
`needs-owner` (the `label` setting) and nothing else is sent: the label is added while the pull
request is handed over at its head and removed once it is not, read from the forge each pass. The
read-only `/` dashboard also lists current owner-stage pull requests with their class, branch
session and repair history, wait time, and link; resolved or moved pull requests disappear after
the next pass. This section is independent of `[owner_digest]`. With `[owner_digest] enabled = true`
owner-stage pull requests are also collected into one digest per
`digest_secs` (3600 for a webhook, 72000 for chappe, which takes one digest per 20 hours and 500
characters; entries that do not fit wait for the next digest). Pending entries live in process
memory. `owner_digest.issue` and `owner_digest.notify` are reserved for a later slice.
While lineworker changes a branch, its claim comment uses chappe's lock form
(`<!-- agent-lock: claimed -->`); without chappe it is lineworker's own marker. A generic
`[webhook]` notifier posts hand-overs as JSON instead (see
[Configuration](docs/src/configuration.md#notifiers-choose-one)).

```toml
[chappe]
url = "https://chappe.example.com"
token_file = "/etc/lineworker/chappe-token"
# offer_secs = 3600   # how long the developers may take a stuck pull request; 0 hands over at once
# handover_after_secs = 14400   # hand over only after this long with no new push; 0 adds no wait beyond offer_secs
```

See [Telling the author](docs/design.md#telling-the-author-chappe).

A repair with a model can race a session that is already fixing the pull request. Set
`repair_coordination = "ask"` (globally or per repository) and lineworker first asks: a session on
the branch is never repaired over, a pull request nobody works on is offered to the developers and
repaired after `repair_offer_secs` if nobody takes it, and without chappe only a pull request idle
for `repair_idle_secs` is repaired; the branch is claimed before the repair and the result is
dropped (`superseded`) if the head moved. `off` is the default. Every duration is a key; see
[Coordinating a model repair](docs/src/configuration.md#coordinating-a-model-repair).

```toml
repair_coordination = "ask"   # off (default) | ask | idle-only
# repair_ask_secs = 900       # a told session has this long to answer
# repair_offer_secs = 900     # an offer to the developers stays open this long
# repair_idle_secs = 14400    # no chappe: repair only after this long with no activity
```

## Run on a schedule

A run is one stateless pass (state lives in marked pull request comments), so a timer is all it
needs. [`deploy/kubernetes`](deploy/kubernetes) is a kustomize base (a dry-run `CronJob`, a
ConfigMap, an egress `NetworkPolicy`) and [`deploy/systemd`](deploy/systemd) a service and timer;
both are checked in CI. Egress it needs: `api.github.com` on 443, your Gitea, and a notifier if
configured.

To watch it, `lineworker serve --config FILE` runs the same pass every `--interval` (default 5m)
and serves Prometheus metrics on `/metrics` and `/healthz` (default `127.0.0.1:9464`; another
address needs `--allow-remote`, the page has no authentication). In batch,
`lineworker run --metrics-file PATH` writes the metrics for node-exporter's textfile collector.
The stats page puts the stuck pull requests (age, last action, who was told) and each distinct
problem once at the top. The metrics, the stats page and a Grafana dashboard ([`docs/grafana/lineworker.json`](docs/grafana/lineworker.json)) are in [Observability](docs/src/observability.md).

## Status

Early (0.x) and honest about it. Today lineworker detects and classifies, queues green pull
requests, reruns infrastructure failures, hands over what it cannot do, discovers repositories
from owners or a GitHub App's installations, serves several forge servers, and can tell the
author's session through chappe or post hand-overs to a webhook, and repairs conflicts in
regenerable files without a model where a repository opts in ([Repair without a
model](docs/design.md#repair-without-a-model)), and other conflicts with Claude Code headless
where a repository opts in ([Repair with a model](docs/design.md#repair-with-a-model); not yet
run against a real model), and red checks the same way where it also opts into that case
([Red checks with a model](docs/design.md#red-checks-with-a-model)). A repair runs the pull
request's code (the regeneration and the fast check) as lineworker's own user: enable it only for
repositories whose same-repository pull requests you trust. An isolated runner, a Kubernetes Job
per attempt whose stage that runs that code holds no credential, can be configured per
repository when lineworker runs in that cluster (not yet run against a real cluster); elsewhere
such a repository's repair fails closed ([An isolated
runner](docs/design.md#an-isolated-runner-kubernetes-job)). The review step
uses the same Job, read-only, when the repository names that runner (not yet run against a
real cluster). The
plan is in [ROADMAP.md](ROADMAP.md); the design and the reasoning are in
[docs/design.md](docs/design.md) (see [Known gaps](docs/design.md#known-gaps) for what a public
tool still lacks). `Retry-After` is accepted as seconds or as an HTTP date (RFC 9110), measured from now; a date already past waits one second. Without a notifier the only guard against acting on a branch someone is
working on is the quiet time; see
[Running without a notifier](docs/design.md#running-without-a-notifier).

GitHub is supported first and Gitea second: a feature is built and tested on GitHub, then on
Gitea, and where Gitea cannot do something (rerunning a check has no API) the docs say so.

## Contributing

Bug reports, ideas and pull requests are welcome; see [CONTRIBUTING.md](CONTRIBUTING.md) and the
[Code of Conduct](CODE_OF_CONDUCT.md). Report security problems privately
([SECURITY.md](SECURITY.md)).

```bash
just check   # fmt, clippy, tests: the same gate as CI
```

## Related projects

- [mantis](https://github.com/ansromanov/mantis): a terminal file tree viewer for reviewing what
  agents change.
- [chappe](https://github.com/ansromanov/chappe): a coordination chat for AI agents.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.
