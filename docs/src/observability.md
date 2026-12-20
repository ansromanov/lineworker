# Observability

lineworker is one stateless pass, so by default there is nothing to watch but its log. Two ways
to see more, both read-only:

- `lineworker serve` runs the same pass on a timer and serves **Prometheus metrics**, a **health
  check** and a **stats page**.
- `lineworker run --metrics-file PATH` writes the metrics of one run in the text format, for
  node-exporter's textfile collector or a batch job's artifact.

```sh
lineworker serve --config lineworker.toml --interval 5m --listen 127.0.0.1:9464
```

| Path | What |
| --- | --- |
| `/metrics` | Prometheus text format, version 0.0.4 |
| `/healthz` | `200` until the first pass starts and while the last pass started at most three intervals ago, else `503` |
| `/` | the stats page (below) |

`serve` takes `--apply` like `run` (without it nothing is written to a forge), re-reads the
configuration every pass, and refuses a `--listen` address that is not loopback unless you add
`--allow-remote`: the page and `/metrics` have no authentication, so put them behind a proxy that
has one (the stats page shows repository names, pull request links and file names from the
configuration). It speaks plain HTTP/1.1 (`GET` and `HEAD`, 16 connections, timeouts) with no
dependency; it is not meant to face the internet.

A broken configuration at start exits with status 2; later it makes the pass fail and the last
picture stays until the file is fixed. The ETag cache (`cache_file`) is kept across passes, and an
entry nobody read in a pass is dropped at its save.

## Metrics

All names start with `lineworker_`. Labels are bounded: forge kind, repository names and owners
from the configuration, and fixed sets. Pull request numbers, users and branches are never
labels. Counters count from the process start (they restart at zero with every restart, as Prometheus expects); a `run` has them for its one pass.

| Metric | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `lineworker_build_info` | gauge | `version`, `mode` | `1`; `mode` is `run` or `serve` |
| `lineworker_passes_total` | counter | `outcome` | passes over every repository; `ok` is a pass with no failed repository, `failed` otherwise (including a configuration that could not be used) |
| `lineworker_pass_duration_seconds` | histogram | | how long a pass took (0.5 s to 10 min) |
| `lineworker_last_pass_success_timestamp_seconds` | gauge | | Unix time the last `ok` pass ended; absent until there is one |
| `lineworker_repositories_failed` | gauge | | repositories that failed in the last pass |
| `lineworker_pull_requests` | gauge | `repo`, `class` | open pull requests by class as of the last pass that read the repository; a repository that failed or left the configuration has no series |
| `lineworker_actions_total` | counter | `action`, `outcome` | what lineworker planned or did |
| `lineworker_forge_requests_total` | counter | `forge`, `status`, `conditional` | API requests by HTTP status (`error` when there was no answer) |
| `lineworker_forge_requests_refused_total` | counter | `forge`, `status`, `endpoint` | the answers `403` and `404` by endpoint: the method and a path template such as `GET /repos/{r}/branch_protections/{branch}` (no owner, repository, number, commit or branch) |
| `lineworker_notifications_total` | counter | `notifier`, `outcome` | hand-over notices (`chappe`, `webhook`) |
| `lineworker_model_runs_total` | counter | `step`, `outcome` | model runs (`step` is `repair`); `outcome` is `pushed`, `unresolved`, `usage_limit` or `failed` |
| `lineworker_model_tokens_total` | counter | `step`, `kind` | tokens of model runs as they reported them; `kind` is `input`, `output`, `cache_read` or `cache_write` |
| `lineworker_model_cost_usd_total` | counter | `step` | the list-price equivalent of model runs in US dollars, as Claude Code reported it (also for a subscription) |
| `lineworker_repairs_total` | counter | `repository`, `case`, `outcome`, `model` | model repair attempts; `case` is `conflict` or `red`; `outcome` is `pushed`, `check_failed`, `no_change`, `refused` (paths it may not change), `timed_out`, `unresolved`, `superseded` (the pull request's head moved while the repair ran; nothing was pushed), `usage_limit`, `unauthenticated`, `not_started` (failed before the model ran) or `failed` |
| `lineworker_repair_tokens_total` | counter | `repository`, `model`, `kind` | tokens of model repairs as they reported them; `kind` is `input`, `output`, `cache_read` or `cache_write` |
| `lineworker_repair_cost_usd_total` | counter | `repository`, `model` | the list-price equivalent of model repairs in US dollars, as Claude Code reported it |
| `lineworker_repair_duration_seconds` | histogram | | how long a model repair attempt took, Job and checks included (10 s to 1 h) |
| `lineworker_rate_limit_remaining` | gauge | `forge`, `owner` | requests left, as the forge last said (`owner` is `-` when the request is not for an owner) |
| `lineworker_rate_limit_waits_total` | counter | `forge`, `outcome` | waits for a rate limit: `waited`, or `gave_up` |

A model run is also one row of the stats page's recent actions (`repair the conflict with a model`, with its outcome) and of its repairs section; its usage line is in the pull request's comment, and the totals are the metrics above. With `[model] store_file`, every attempt is also logged beside the store, in `<store_file>.repairs.jsonl` (one JSON object a line, the latest 500), so the stats page keeps them across restarts.

The classes of `lineworker_pull_requests` are `healthy`, `skipped`, `conflict`, `removed`, `red`,
`not-queued`, `threads` and `not-reviewed`, and every class is present (with `0`) for a repository
that was read. The `action` values are `queue`, `rerun`, `label`, `notice`, `comment`,
`record_<kind>` and `notify_main_red`; `leave_alone` is a pull request left alone. The `outcome` of
an action is `planned` in every pass, then `done`, `failed` or `refused` when applying (and `skipped`
for `leave_alone`). `conditional` is `hit` for a read sent with an ETag that the forge answered
with `304`, `miss` when it answered in full, and `none` for a read sent without one: with
`cache_file` set, `hit` over all conditional reads is the cache's hit rate, and a `304` is cheap
in rate limit.

### Alerts worth having

```yaml
- alert: LineworkerStopped
  expr: time() - lineworker_last_pass_success_timestamp_seconds > 3 * 300
  for: 5m
- alert: LineworkerNeverSucceeded
  expr: absent(lineworker_last_pass_success_timestamp_seconds) and on() lineworker_build_info{mode="serve"}
  for: 30m
- alert: LineworkerRepositoryFailing
  expr: lineworker_repositories_failed > 0
  for: 15m
- alert: LineworkerRateLimitLow
  expr: lineworker_rate_limit_remaining < 500
  for: 10m
- alert: LineworkerRedPullRequests
  expr: sum by (repo) (lineworker_pull_requests{class="red"}) > 0
  for: 1h
```

Use your own interval in the first one, and add `absent(lineworker_build_info)` when the target
may vanish.

## The stats page

`/` is server-rendered HTML with no script (it refreshes itself every 30 seconds) and shows:

- **Summary cards** at the top: how many pull requests are stuck now (and by class), how long ago
  the last pass ran and whether repositories failed in it, what lineworker did and failed in the last
  24 hours (and how many it handed to a person), counted from the last 200 actions kept, and how many problems are open.
- **`/digest`**: the same state as plain text for one reader (what is stuck, grouped by repository,
  what was done and failed in the last 24 hours, open problems), so a timer or an agent can fetch
  one message a day instead of reading a comment per event. `[webhook] digest_secs` posts it to a
  URL; `[chappe] digest_secs` sends the owner a one-line summary (counts of stuck pull requests and
  open problems, and the last 24 hours) as a chappe notice with the reason `digest`.
- **Needs attention now**: every open pull request that is stuck (red, in conflict, not queued,
  ...) as of the last read of its repository, stuck longest first: its title, class, how long it
  has been in that class, the last thing lineworker did about it (with the reason when it
  failed) and who was told, as the notifier answered: `session <handle>`, `owner: nobody on the
  branch`, `owner: session <handle> is gone`, `nobody: no one to deliver to` or `nobody now: told
  before` (on a dry run or a failed notice, the planned addressee).
- **Problems**: each distinct error of the passes once, with when it was first and last seen and
  in how many passes (the count of `N write(s) or notice(s) failed` does not make a new problem). The same HTTP error
  of many repositories (a rejected token) is one line with their count; a server error (5xx) shows
  only after it was seen in three passes.
  It keeps the 100 seen most recently.
- **Recent passes**: when each of the last 50 started, how long it took, how many repositories
  were read and failed, and only the errors the pass before did not have.
- **Repositories**: one row each, with its pull requests by class, its last action and its last
  error.
- **Recent actions**: the last 200 things lineworker would do or did (`would` on a dry run, `did`,
  `failed`, `skipped`), with a link to the pull request, who was told and, for a failure, the
  error the forge or the notifier gave.
- **Repairs with a model**: the last 20 attempts (when, repository, a link to the pull request,
  case, model, outcome, tokens by kind, cost and how long it took), and the totals of the last 24
  hours and 7 days (attempts, how many started the model against `[model] repairs_per_day`,
  pushed, tokens, cost), the spend against `[model] tokens_per_day` and `cost_usd_per_day` when set,
  and each repository the circuit breaker (`disable_after_failures`) switched off. With `store_file` it starts from the attempts logged before the process.
- **API requests** and **rate limits**: the same numbers as the metrics, and the forbidden and
  not-found requests by endpoint, which name the request behind a count of `403`s.
- **Configuration**: the effective settings. A token, a key or a webhook URL is shown as the name
  of the file it is read from; the contents are never read for the page.

It keeps its memory in the process: a restart empties it (except the repairs logged beside
`store_file`), and the metrics and the repositories' own comments remain the record.

## Grafana

[`docs/grafana/lineworker.json`](https://github.com/ansromanov/lineworker/blob/main/docs/grafana/lineworker.json)
is a dashboard for these metrics: pass health and duration, pull requests by class and repository,
actions by outcome, API requests and the cache hit rate, rate limits, and notices. Import it in
Grafana and pick the Prometheus data source that scrapes `lineworker serve`.

A scrape job:

```yaml
scrape_configs:
  - job_name: lineworker
    static_configs:
      - targets: ["lineworker.internal:9464"]
```
