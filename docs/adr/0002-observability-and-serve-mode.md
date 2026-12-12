# ADR 0002: observability and a long-running mode

Status: accepted. Issue: #127.

## Context

lineworker is a one-shot tool: a pass prints its decisions to stderr and exits. Nothing is kept
about how it works. In particular there is no count of API requests, of rate-limit waits or of
`304 Not Modified` answers, so the saving of `cache_file` (issue #88) cannot be
measured in a deployment, and there is no history of what lineworker did, to which pull request
and why. A batch process is also a poor fit for Prometheus: it is gone before a scrape.

## Decision

**A long-running mode.** `lineworker serve --config FILE [--apply] [--interval 5m]
[--listen 127.0.0.1:9464] [--allow-remote]` runs the same pass on a timer and serves HTTP:

- `/metrics`: Prometheus text format;
- `/healthz`: 200 while the last pass started within three intervals (and before the first one);
- `/`: a read-only stats UI (below).

`lineworker run` is unchanged: one pass, exit. For batch users `run --metrics-file PATH` writes
the same metrics in text format after the pass, for node-exporter's textfile collector. `serve`
keeps the ETag cache and the history of passes in memory (the cache file is still written, so a
restart starts warm); it does not change the model "state lives in marked comments or check
runs".

**Metrics.** Prefix `lineworker_`; Prometheus naming (`_total`, `_seconds`, base units); *bounded
labels only*: `forge` and `repo` (both from the configuration), `class`, `action`, `outcome`,
`status`. Never a pull request number, user, branch or title. The set:

| Metric | Kind | Labels |
|---|---|---|
| `lineworker_build_info` | gauge (1) | `version`, `mode` |
| `lineworker_passes_total` | counter | `outcome` (ok, failed) |

A pass is `ok` when it ran to the end and no repository failed, `failed` otherwise (even when `fail_on_repository_error = false` lets the process exit with success); `last_pass_success_timestamp_seconds` moves only on `ok`, so a repository that fails on every pass raises an alert on staleness.

| Metric | Kind | Labels |
|---|---|---|
| `lineworker_pass_duration_seconds` | histogram | |
| `lineworker_last_pass_success_timestamp_seconds` | gauge | |
| `lineworker_repositories_failed` | gauge | |
| `lineworker_pull_requests` | gauge | `repo`, `class` |
| `lineworker_actions_total` | counter | `action`, `outcome` (planned, done, refused, failed, skipped_budget, skipped_quiet) |
| `lineworker_forge_requests_total` | counter | `forge`, `status`, `conditional` (hit, miss, none) |
| `lineworker_forge_requests_refused_total` | counter | `forge`, `status` (403, 404), `endpoint` (a path template, issue #140) |
| `lineworker_rate_limit_remaining` | gauge | `forge`, `owner` |
| `lineworker_rate_limit_waits_total` | counter | `forge`, `outcome` (waited, too_long) |
| `lineworker_notifications_total` | counter | `notifier` (chappe, webhook), `outcome` |

`owner` (the installation's owner, from the configuration) is on the rate-limit gauge because a GitHub App has one limit per installation; `repo` stays only on the per-repository gauge: its cardinality is the length of the
configuration, which the owner controls. A counter is process-wide state behind one `Mutex`
(like the ETag cache); the registry is a small hand-written module, not a dependency: eleven
metrics do not justify `prometheus` and its tree.

**The summary line.** Every `run` ends with `lineworker: cache: N of M reads were 304; requests
used: K`, from the same counters, so the cluster saving of `cache_file` can be read from a log
before any dashboard exists.

**The stats UI** (`/`): server-rendered HTML from the same in-memory state, no build step, no
JavaScript beyond an optional auto-refresh. It shows the recent passes (time, duration,
repositories failed, the errors), a row per repository (counts per class, the last action, the
last error), the recent actions (what, where, why, with a link to the pull request), API use and
rate-limit state per forge, and the effective configuration *without secrets* (token and key
file paths shown, never their contents). It is read-only. It listens on `127.0.0.1` by default;
the page has no authentication of its own, so a `--listen` address that is not loopback is refused unless
`--allow-remote` is given (a deployment puts it behind a proxy that authenticates).

**The HTTP server** is a few dozen lines over `std::net::TcpListener`: `GET` and `HEAD` only,
one request per connection, a read timeout, a size limit on the request line, one thread per
connection with a small cap. It is not a general server, and adding a dependency for it is
refused for now: lineworker holds forge tokens and each dependency is supply-chain surface.

**Forges.** Everything above is forge-neutral. GitHub first: `lineworker_forge_requests_total`
with the `conditional` label is exact there (the ETag cache). Gitea second: the same counters
work, but whether Gitea answers `304` was not verified, and the label will show it.

## Consequences

- The first PR adds the registry, the request counters and the summary line, so the saving is
  measurable as soon as it ships; each later PR is small and testable on its own (registry and
  text format are pure; the HTTP server is tested against a local socket; the UI renderer is a
  pure function from a snapshot of the state to a string).
- `serve` makes lineworker a service: one replica, `Recreate` (the cache file and the pass loop
  assume one writer); a deployment moves from a CronJob to a Deployment.
- `repo` as a label makes `/metrics` grow with the configuration; the 44 repositories of today
  are 44 × classes series, which is small.
- Not decided here: tracing, push-based metrics, and any write endpoint in the UI.
