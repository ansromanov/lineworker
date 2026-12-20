# Configuration reference

One TOML file, given with `--config FILE`. A misspelt key is an error, not a silent default.
Secrets (tokens, keys, URLs that hold a secret) are read from **files** named in the
configuration or from the environment, never from arguments. The reasoning and longer examples
are in the [design](design.md#configuration).

## Top level

| Key | Default | Meaning |
|---|---|---|
| `label` | `lineworker: needs a person` | The label of a hand-over. |
| `merge_method` | `squash` | How a queued pull request is merged. |
| `fail_on_repository_error` | `true` | `false`: a repository that cannot be read is reported with a summary line and the run still succeeds. |
| `state` | `"comments"` | `"checks"` keeps rerun/notified/queued/offered records in a check run named `lineworker` instead of comments (GitHub App with Checks: write; refused without an app; Gitea ignores it). See [State in a check run](design.md#state-in-a-check-run-github). |
| `cache_file` | off | A file that remembers `ETag`s between runs, so unchanged reads cost 304s; it must survive runs ([Conditional requests](design.md#conditional-requests)). |
| `review_bots` | none | Logins of review bots whose unresolved threads block a pull request, for every repository that does not name its own. |
| `release_titles` | `chore(release)`, `chore: release`, `chore(main): release`, `chore(master): release` | Title prefixes (compared without case) of release pull requests, which lineworker never touches. A list replaces the default; `[]` means none. Used by every repository that does not name its own. |
| `release_labels` | `autorelease: pending` | Labels of release pull requests, same rules as `release_titles`. |
| `repair_coordination`, `repair_ask_secs`, `repair_offer_secs`, `repair_idle_secs` | `off`, `900`, `900`, `14400` | The default of every repository for [coordinating a model repair](#coordinating-a-model-repair). |

## `[[repository]]`

| Key | Default | Meaning |
|---|---|---|
| `name` | required | `owner/name`, compared without case. With a `*` it is a **pattern**: settings for every repository it matches, serving nothing itself. The entry of the same name wins over a pattern. |
| `forge` | `github` | `github`, `gitea`, or the `name` of a `[[forge]]`. |
| `merge_queue` | GitHub `forge`, Gitea `none` | `none`, `forge` (GitHub auto-merge or merge queue), `gitea-mq` (Gitea only) or `label` (any forge; see `queue_label`). A queue of the wrong forge is an error. |
| `queue_label` | none | With `merge_queue = "label"` (required there, an error elsewhere): the label that puts a pull request into the queue. lineworker adds it to a green pull request nobody queued; one carrying it counts as queued. A head whose label the queue took off is not labelled again ([A label queue](design.md#a-label-queue)). |
| `merge_method` | the top level | Overrides it for this repository. |
| `quiet_secs` | `600` | How long to wait before a repair or hand-over, with no push or comment of its author. Eligible queue actions and one-time infrastructure reruns act on the next pass. |
| `not_queued_secs` | none | Optional longer wait before queueing a green pull request nobody queued. |
| `review_bots` | the top level | Replaces the default review bots. |
| `review_marker` | off | A comment of the author that marks the pull request as reviewed. |
| `review_inline` | false | With `review`, on GitHub: post the review as a pull request review (event `COMMENT`, never an approval) whose findings on a line of the diff are inline comments; the rest stay in its text. If GitHub refuses it, the ordinary comment is written. |
| `review` | false | A model reviews each head once, in one advisory comment (needs `[model]` and `[repository.repair.model]`, whose model and limits it uses). Runs in lineworker's process, or, when the repository's repair runner is a Kubernetes Job, in a read-only Job of that runner (`Read`, `Glob`, `Grep`; no write token). |
| `release_titles` | the top level | Replaces the release title prefixes for this repository (`[]` means none). |
| `release_labels` | the top level | Replaces the release labels for this repository (`[]` means none). |
| `skip_title_prefixes` | none | Added to `WIP:`, `Draft:` and the release titles. |
| `direct_push_authors` | none | Accounts, commit author names or e-mails whose direct pushes to the default branch are expected. |
| `direct_push_subjects` | none | Commit subjects (`*` is any text) of expected direct pushes. |
| `infrastructure_fast_failure_secs` | `2` | A check that failed faster than this did not reach the repository's own commands; `0` is off. |
| `infrastructure_jobs` | none | Check names (`*` is any text) that only prepare a runner. |
| `infrastructure_log_patterns` | built-in | Texts, added to the built-in ones, that mark an infrastructure failure in a log. |
| `chappe_project` | the name in lowercase | The chappe project, with `[chappe]`. |
| `repair_coordination`, `repair_ask_secs`, `repair_offer_secs`, `repair_idle_secs` | the top level | Override that key of the top level for this repository ([below](#coordinating-a-model-repair)). |
| `repair` | off | A `[repository.repair]` table: repair a conflict in regenerable files without a model (below). |

### `[repository.repair]`

Opt-in per repository; without it a conflict is handed over. See [Repair without a
model](design.md#repair-without-a-model).

**`regenerate` and `fast_check` run code from the pull request as the lineworker user; enable repair only for repositories whose same-repository pull requests you trust, and run lineworker with only the secrets it needs; an isolating runner is future work ([#154](https://github.com/ansromanov/lineworker/issues/154)).** The commands get no token in their environment and an empty home, but a process of the same user can still read files by absolute path (a mounted token file, for example); only an isolating runner (a container, a separate user, a VM) removes that. Pull requests from forks are never repaired.

| Key | Default | Meaning |
|---|---|---|
| `regenerable` | required | Patterns of whole paths (`*` is any text, `/` included) of files the repository regenerates. Every conflicting file must match one. |
| `regenerate` | required | The command that regenerates them, as argv (`["cargo", "generate-lockfile"]`); no shell. |
| `fast_check` | required | The repository's fast check, as argv; a repair is pushed only when it passes. |
| `attempts_per_head` | `2` | Failed attempts on one head before the pull request goes to a person. |
| `per_pull_per_day` | `3` | Repairs of one pull request within 24 hours. |
| `per_day` | `10` | Repairs of the repository within 24 hours, counted from the markers on its **open** pull requests (closed ones are not counted; no installation-wide limit yet, [#153](https://github.com/ansromanov/lineworker/issues/153)). |
| `allow_gitea` | `false` | Repair on a Gitea forge; off until pushing with the token is verified there. GitHub ignores it. |
| `timeout_secs` | `600` | The time each command may take. |
| `model` | off | A `[repository.repair.model]` table: repair other conflicts, and optionally red checks, with a model (below). With it, `regenerable` and `regenerate` may both be left out: then every conflict goes to the model. |

### `[repository.repair.model]`

Repairs, with Claude Code headless (`claude -p`), a conflict the repair without a model cannot
take (a conflict in code), and, where `cases` names `"red"`, the failed required checks of a
head from the end of their logs. Needs a top-level `[model]`. See [Repair with a
model](design.md#repair-with-a-model) and [Red checks with a
model](design.md#red-checks-with-a-model). The same trust warning as above applies: the fast
check runs the pull request's code, and the model reads it.

| Key | Default | Meaning |
|---|---|---|
| `model` | `haiku` | The model; a run whose result reports another model is a failure. |
| `cases` | `["conflict"]` | What the model repairs: `"conflict"`, `"red"` (failed required checks: the end of their logs goes into the prompt as data, one ordinary commit is pushed on the head), or both. With `"red"`, a red pull request whose log cannot be read, or with more than three failed checks, is handed over with that reason. An empty list is refused; remove the section to turn the model off. |
| `max_turns` | `20` | Turns of one run. |
| `timeout_secs` | `900` | The time one run may take. |
| `max_diff_bytes` | `60000` | The most of the conflict diff, or of the failed checks' logs (shared among them, each keeping its end), the prompt holds (at most 65536); a longer one is cut with a marker. |
| `attempts_per_head` | `1` | Failed runs on one head before the pull request goes to a person. This and the two below count both cases together. |
| `per_pull_per_day` | `2` | Runs on one pull request within 24 hours. |
| `per_day` | `5` | Runs in the repository within 24 hours, counted on its **open** pull requests (no installation-wide limit yet, [#153](https://github.com/ansromanov/lineworker/issues/153)). |
| `allowed_paths` | any | Paths the change may touch. A pattern ending in `/` is a directory; one starting with `**/` matches at any depth; otherwise the whole path, `*` being any text. Case does not count, nor a leading `./`; a symlink or submodule in the change is always refused. |
| `deny_paths` | `[".github/", "**/*.pem", "**/.env*"]` | Paths it may never touch; a list replaces the default. |

### Coordinating a model repair

A repair with a model can start while a session of a person or an agent is already fixing the same
pull request. `repair_coordination` makes the order **ask, claim, repair**; every duration is a
key, none is fixed in the code, and a repository overrides each key on its own (the top level is
the default; a key set in neither takes the built-in default).

| Key | Default | Meaning |
|---|---|---|
| `repair_coordination` | `off` | `off`: today's behaviour, a model repair starts as soon as the pull request is quiet (`quiet_secs`) and no session works on its branch. `ask`: a session that works on the branch is told and the pull request is never repaired while it is alive; where nobody works on it, it is offered to the project's developers first (`[chappe]`) and repaired only when nobody takes the offer. `idle-only`: never ask, repair only a pull request that has been idle. |
| `repair_ask_secs` | `900` | `ask`: how long a session that was told about this head has to answer before the repair may start (once it is gone). |
| `repair_offer_secs` | `900` | `ask`: how long an offer to the developers stays open before the repair starts. Separate from `[chappe] offer_secs` (the grace before a hand-over). |
| `repair_idle_secs` | `14400` | `ask` and `idle-only`: with no chappe, chappe unreachable, or an offer chappe could not give to anybody, repair only a pull request with no push, no comment of its author and no new review thread for this long. |

Each duration is from 0 to 604800 seconds (a week). With `ask` or `idle-only` the repair also claims
the pull request **before** it starts (the claim comment, and chappe's session where chappe holds
branches) and releases it when it ends, pushed or not; and right before the push it reads the
pull request's head again and drops the result, recording the outcome `superseded`, if the head
moved. A claim chappe or the forge refuses means the repair does not start. When chappe cannot be
read, `off` leaves the pull request alone as before (and the run fails); `ask` and `idle-only` let
a repair start only when the pull request is idle. See [Coordinating a repair](design.md#coordinating-a-repair).

## `[[forge]]`

Describes a server a repository can name with `forge = "<name>"`. Without any, `github` and
`gitea` are the environment's (`GITHUB_TOKEN`, `GITEA_URL`, `GITEA_TOKEN`).

| Key | Meaning |
|---|---|
| `name`, `kind` | A unique name; `github` or `gitea`. |
| `url` | The Gitea URL, or the API URL of GitHub Enterprise. |
| `token_file` | A file with the token. |
| `account` | The account the token acts as, for a token that cannot read `/user`. |
| `app` | `{app_id, private_key_file}`: a GitHub App instead of a token (GitHub only). |
| `owners` | Serve every repository of these users or organizations. |
| `discover` | `"installations"`: serve every repository the app is installed on (needs `app`, not `owners`). |
| `include`, `exclude` | Patterns of `owner/name` (`*` is any text, no case) to keep and to drop. |
| `include_archived`, `include_forks`, `include_mirrors` | Off by default: archived repositories, forks and mirrors are skipped. |

## Notifiers (choose one)

Without either section the notifier is `none`: lineworker writes only to the forge, and a claim
comment uses its own marker (`<!-- lineworker: claimed -->`).

`[chappe]`: `url`, `token_file`, optional `wait_secs` (how long a told session gets, default 600)
and `offer_secs` (how long a pull request nobody works on is offered to the project's developers
before the hand-over, default 3600, at most a day; 0 hands it over at once, as before) and
`handover_after_secs` (an offered pull request is handed over only after it has had no new push
this long, counted from the later of its head's commit and the offer; default 14400, at most a
week; 0 adds no wait beyond the `offer_secs` grace, as before) and `digest_secs` (an hour to a week: also send the `/digest` text, squeezed to one line, to the owner as a chappe notice with the reason `digest` that often; the first one a period after the start; it comes from the steward session of the project of the first repository named without a `*`; chappe takes one per bot per 20 hours, and a refusal is reported on stderr and tried again next pass). A claim on a repository chappe knows uses chappe's lock form,
`<!-- agent-lock: claimed -->`.

`[webhook]`: `url_file` (the URL, read from a file), optional `wait_secs`, optional `digest_secs` (an hour to a week: also POST the `/digest` text as `{"event": "lineworker.digest", "text": ...}` that often; the first one a period after the start). Hand-overs and the digest only; see
[A generic webhook](design.md#a-generic-webhook). A claim keeps lineworker's own marker.

## Authentication

`[github] app = {app_id, private_key_file}` and `account`; `[gitea] account`. See
[Authenticating to GitHub](design.md#authenticating-to-github).

## `[model]`

| Key | Default | Meaning |
|---|---|---|
| `auth` | `api_key` | `api_key` or `subscription`. |
| `api_key_file` | environment | A file with the API key (`api_key` only); without it `ANTHROPIC_API_KEY` is read. |
| `token_file` | environment | A file with the token of `claude setup-token` (`subscription` only); without it `CLAUDE_CODE_OAUTH_TOKEN` is read. |
| `personal_use`, `subscription_authors` | off | Required for `subscription`: you state it is individual use and name the authors whose pull requests may use it. |
| `subscription_max_share_5h`, `subscription_max_share_week` | unset | Only with `subscription`: 0 < x <= 1. No model repair starts while that window of the subscription is at or above the share (read with one tiny probe turn before a repair); unknown usage holds the run. Local runner only. |
