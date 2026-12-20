//! Metrics in Prometheus text format (ADR 0002). A small hand-written registry: counters and
//! gauges with bounded labels, rendered deterministically. Names carry the `lineworker_` prefix
//! and Prometheus' suffixes; labels are never a pull request number, user or branch.
//!
//! The process has one registry behind a `Mutex` ([`add`], [`set`], [`render`]); the type
//! [`Registry`] is pure and is what the tests use.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::{Mutex, MutexGuard};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Counter,
    Gauge,
    Histogram,
}

/// The buckets of a duration histogram, in seconds.
pub const DURATION_BUCKETS: [f64; 10] = [0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0, 600.0];

#[derive(Clone, Default)]
struct Hist {
    /// Cumulative counts per bucket, the last being `+Inf`.
    counts: Vec<u64>,
    sum: f64,
}

type Labels = Vec<(String, String)>;

struct Family {
    kind: Kind,
    help: &'static str,
    series: BTreeMap<Labels, f64>,
    hists: BTreeMap<Labels, Hist>,
    buckets: &'static [f64],
}

#[derive(Default)]
pub struct Registry {
    families: BTreeMap<&'static str, Family>,
}

fn labels(pairs: &[(&str, &str)]) -> Labels {
    let mut l: Labels = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    l.sort();
    l
}

/// A label value as the text format wants it: backslash, quote and newline escaped.
fn escape(v: &str) -> String {
    v.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

impl Registry {
    pub const fn new() -> Registry {
        Registry {
            families: BTreeMap::new(),
        }
    }

    fn family(&mut self, name: &'static str, kind: Kind, help: &'static str) -> &mut Family {
        let family = self.families.entry(name).or_insert_with(|| Family {
            kind,
            help,
            series: BTreeMap::new(),
            hists: BTreeMap::new(),
            buckets: &[],
        });
        debug_assert_eq!(family.kind, kind, "{name} is used as two kinds of metric");
        family
    }

    /// Adds `by` to a counter.
    pub fn add(&mut self, name: &'static str, help: &'static str, l: &[(&str, &str)], by: f64) {
        *self
            .family(name, Kind::Counter, help)
            .series
            .entry(labels(l))
            .or_insert(0.0) += by;
    }

    /// Sets a gauge.
    pub fn set(&mut self, name: &'static str, help: &'static str, l: &[(&str, &str)], v: f64) {
        self.family(name, Kind::Gauge, help)
            .series
            .insert(labels(l), v);
    }

    /// Records `v` in a histogram with `buckets` (ascending upper bounds, `+Inf` implied).
    pub fn observe(
        &mut self,
        name: &'static str,
        help: &'static str,
        buckets: &'static [f64],
        l: &[(&str, &str)],
        v: f64,
    ) {
        let family = self.family(name, Kind::Histogram, help);
        family.buckets = buckets;
        let h = family.hists.entry(labels(l)).or_default();
        if h.counts.is_empty() {
            h.counts = vec![0; buckets.len() + 1];
        }
        for (i, le) in buckets.iter().enumerate() {
            if v <= *le {
                h.counts[i] += 1;
            }
        }
        *h.counts.last_mut().expect("the +Inf bucket") += 1;
        h.sum += v;
    }

    /// The series of a counter or gauge: its labels and value, in order.
    pub fn series(&self, name: &str) -> Vec<(Vec<(String, String)>, f64)> {
        self.families
            .get(name)
            .map(|f| f.series.iter().map(|(l, v)| (l.clone(), *v)).collect())
            .unwrap_or_default()
    }

    /// Drops every series of `name`.
    pub fn clear(&mut self, name: &str) {
        if let Some(f) = self.families.get_mut(name) {
            f.series.clear();
        }
    }

    /// The sum of the series of `name` whose labels include all of `want`.
    pub fn sum(&self, name: &str, want: &[(&str, &str)]) -> f64 {
        self.families.get(name).map_or(0.0, |f| {
            f.series
                .iter()
                .filter(|(l, _)| {
                    want.iter()
                        .all(|(k, v)| l.iter().any(|(lk, lv)| lk == k && lv == v))
                })
                .map(|(_, v)| *v)
                .sum()
        })
    }

    /// The text exposition format, families and series in sorted order.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for (name, f) in &self.families {
            let kind = match f.kind {
                Kind::Counter => "counter",
                Kind::Gauge => "gauge",
                Kind::Histogram => "histogram",
            };
            let _ = writeln!(out, "# HELP {name} {}", f.help);
            let _ = writeln!(out, "# TYPE {name} {kind}");
            for (l, h) in &f.hists {
                let pairs: Vec<String> = l
                    .iter()
                    .map(|(k, v)| format!("{k}=\"{}\"", escape(v)))
                    .collect();
                let with_le = |le: &str| {
                    let mut inner = pairs.clone();
                    inner.push(format!("le=\"{le}\""));
                    inner.join(",")
                };
                for (i, le) in f.buckets.iter().enumerate() {
                    let le = with_le(&le.to_string());
                    let _ = writeln!(out, "{name}_bucket{{{le}}} {}", h.counts[i]);
                }
                let total = h.counts.last().copied().unwrap_or(0);
                let _ = writeln!(out, "{name}_bucket{{{}}} {total}", with_le("+Inf"));
                let plain = if pairs.is_empty() {
                    String::new()
                } else {
                    format!("{{{}}}", pairs.join(","))
                };
                let _ = writeln!(out, "{name}_sum{plain} {}", h.sum);
                let _ = writeln!(out, "{name}_count{plain} {total}");
            }
            for (l, v) in &f.series {
                if l.is_empty() {
                    let _ = writeln!(out, "{name} {v}");
                } else {
                    let inner: Vec<String> = l
                        .iter()
                        .map(|(k, v)| format!("{k}=\"{}\"", escape(v)))
                        .collect();
                    let _ = writeln!(out, "{name}{{{}}} {v}", inner.join(","));
                }
            }
        }
        out
    }
}

pub const FORGE_REQUESTS: &str = "lineworker_forge_requests_total";
const FORGE_REQUESTS_HELP: &str = "API requests to a forge, by HTTP status and whether the read was conditional (hit = 304 Not Modified, miss = sent with an ETag and answered in full, none = no ETag sent)";

/// What the cache did with a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conditional {
    None,
    Hit,
    Miss,
}

impl Conditional {
    /// From whether an ETag was sent and the status that came back.
    pub fn of(sent_etag: bool, status: u16) -> Conditional {
        match (sent_etag, status) {
            (false, _) => Conditional::None,
            (true, 304) => Conditional::Hit,
            (true, _) => Conditional::Miss,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Conditional::None => "none",
            Conditional::Hit => "hit",
            Conditional::Miss => "miss",
        }
    }
}

static GLOBAL: Mutex<Registry> = Mutex::new(Registry::new());

fn global() -> MutexGuard<'static, Registry> {
    GLOBAL.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn add(name: &'static str, help: &'static str, l: &[(&str, &str)], by: f64) {
    global().add(name, help, l, by);
}

pub fn set(name: &'static str, help: &'static str, l: &[(&str, &str)], v: f64) {
    global().set(name, help, l, v);
}

/// What a finished pass over every repository adds to the metrics: `ok` is a pass that ran to
/// the end with no repository failed.
pub fn pass_finished(ok: bool, seconds: f64, repositories_failed: usize, now: i64) {
    let mut g = global();
    g.add(
        "lineworker_passes_total",
        "Passes over every repository, by outcome (ok: none failed)",
        &[("outcome", if ok { "ok" } else { "failed" })],
        1.0,
    );
    g.observe(
        "lineworker_pass_duration_seconds",
        "How long a pass over every repository took",
        &DURATION_BUCKETS,
        &[],
        seconds,
    );
    g.set(
        "lineworker_repositories_failed",
        "Repositories that failed in the last pass",
        &[],
        repositories_failed as f64,
    );
    if ok {
        g.set(
            "lineworker_last_pass_success_timestamp_seconds",
            "Unix time the last successful pass finished",
            &[],
            now as f64,
        );
    }
}

/// A pass that could not start (the configuration is unusable): counted as failed, and the
/// gauges of the last pass stay as they were.
pub fn pass_setup_failed(seconds: f64) {
    let mut g = global();
    g.add(
        "lineworker_passes_total",
        "Passes over every repository, by outcome (ok: none failed)",
        &[("outcome", "failed")],
        1.0,
    );
    g.observe(
        "lineworker_pass_duration_seconds",
        "How long a pass over every repository took",
        &DURATION_BUCKETS,
        &[],
        seconds,
    );
}

/// `lineworker_build_info`: the version and the mode (`run` or `serve`).
pub fn build_info(version: &str, mode: &str) {
    set(
        "lineworker_build_info",
        "The version and mode of this lineworker (always 1)",
        &[("version", version), ("mode", mode)],
        1.0,
    );
}

/// The sum of the series of `name` in this process whose labels include all of `want`.
pub fn global_sum(name: &str, want: &[(&str, &str)]) -> f64 {
    global().sum(name, want)
}

/// The series of `name` in this process.
pub fn global_series(name: &str) -> Vec<(Vec<(String, String)>, f64)> {
    global().series(name)
}

/// The metrics of this process in text format.
pub fn render() -> String {
    global().render()
}

/// Records one API request to `forge` (`github` or `gitea`).
pub fn request(forge: &str, status: u16, conditional: Conditional) {
    add(
        FORGE_REQUESTS,
        FORGE_REQUESTS_HELP,
        &[
            ("forge", forge),
            ("status", &status.to_string()),
            ("conditional", conditional.label()),
        ],
        1.0,
    );
}

pub const FORGE_REFUSED: &str = "lineworker_forge_requests_refused_total";
const FORGE_REFUSED_HELP: &str = "API requests a forge answered 403 Forbidden or 404 Not Found, by endpoint (a path template: no owner, repository, number, commit or branch)";

/// Records an answer of 403 or 404 by endpoint; any other status is not counted here.
pub fn refused(forge: &str, method: &str, path: &str, status: u16) {
    if status == 403 || status == 404 {
        add(
            FORGE_REFUSED,
            FORGE_REFUSED_HELP,
            &[
                ("forge", forge),
                ("status", &status.to_string()),
                ("endpoint", &endpoint(method, path)),
            ],
            1.0,
        );
    }
}

/// `method` and the template of `path` (a path or a full URL), so the label stays bounded: the
/// query is dropped, `owner/repo` is `{r}`, a number `{n}`, a commit `{sha}`, a branch `{branch}`
/// (and what follows it), an owner `{owner}`, and any other segment that is not a plain word `{x}`.
pub fn endpoint(method: &str, path: &str) -> String {
    let path = match path.split_once("://") {
        Some((_, rest)) => rest.find('/').map_or("/", |i| &rest[i..]),
        None => path,
    };
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let path = path
        .strip_prefix("/api/v3")
        .or_else(|| path.strip_prefix("/api/v1"))
        .unwrap_or(path);
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let mut out: Vec<&str> = Vec::new();
    let mut i = 0;
    if segments.first() == Some(&"repos") && segments.len() >= 3 {
        out.extend(["repos", "{r}"]);
        i = 3;
    }
    while i < segments.len() {
        let seg = segments[i];
        let word = !seg.is_empty()
            && seg
                .chars()
                .all(|c| c.is_ascii_lowercase() || c == '_' || c == '-');
        let after = out.last().copied().unwrap_or_default();
        if matches!(after, "branch_protections" | "branches") {
            out.push("{branch}");
            break;
        }
        out.push(match after {
            "commits" | "statuses" => "{sha}",
            "users" | "orgs" => "{owner}",
            _ if seg.chars().all(|c| c.is_ascii_digit()) => "{n}",
            _ if word => seg,
            _ => "{x}",
        });
        i += 1;
    }
    format!("{method} /{}", out.join("/"))
}

/// The values of the `class` label of `lineworker_pull_requests`.
pub const CLASSES: [&str; 9] = [
    "healthy",
    "skipped",
    "conflict",
    "removed",
    "red",
    "not-queued",
    "threads",
    "not-reviewed",
    "awaiting-review",
];

const PULL_REQUESTS: &str = "lineworker_pull_requests";

/// The class counts of the repositories read in the pass in progress. They replace the published
/// gauges when the pass finishes, so a repository that failed, or was removed from the
/// configuration, has no series instead of its last values, and a scrape never sees half a pass.
#[derive(Default)]
pub struct Staging {
    repos: BTreeMap<String, BTreeMap<&'static str, usize>>,
}

impl Staging {
    pub const fn new() -> Staging {
        Staging {
            repos: BTreeMap::new(),
        }
    }

    pub fn stage(&mut self, repo: &str, counts: &BTreeMap<&'static str, usize>) {
        self.repos.insert(repo.to_string(), counts.clone());
    }

    /// The staged count of `class` in `repo`.
    pub fn get(&self, repo: &str, class: &str) -> Option<usize> {
        self.repos
            .get(repo)
            .map(|c| c.get(class).copied().unwrap_or(0))
    }

    /// Replaces the published `lineworker_pull_requests` with what was staged (every class of
    /// every staged repository, zeros included) and empties the staging.
    pub fn publish(&mut self, r: &mut Registry) {
        r.clear(PULL_REQUESTS);
        for (repo, counts) in std::mem::take(&mut self.repos) {
            for class in CLASSES {
                r.set(
                    PULL_REQUESTS,
                    "Open pull requests by class, as of the last pass that read the repository",
                    &[("repo", &repo), ("class", class)],
                    counts.get(class).copied().unwrap_or(0) as f64,
                );
            }
        }
    }
}

static STAGING: Mutex<Staging> = Mutex::new(Staging::new());

fn staging() -> MutexGuard<'static, Staging> {
    STAGING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Stages the class counts of `repo` for the pass in progress ([`publish_pull_requests`]).
pub fn pull_requests(repo: &str, counts: &BTreeMap<&'static str, usize>) {
    staging().stage(repo, counts);
}

/// The staged count of `class` in `repo` (for tests).
pub fn staged_pull_requests(repo: &str, class: &str) -> Option<usize> {
    staging().get(repo, class)
}

/// Publishes what the pass in progress staged; called when a pass finishes.
pub fn publish_pull_requests() {
    let mut staged = std::mem::take(&mut *staging());
    staged.publish(&mut global());
}

/// Counts an action of lineworker: `outcome` is planned, done, failed, refused or skipped.
pub fn action(action: &str, outcome: &str, n: usize) {
    if n > 0 {
        add(
            "lineworker_actions_total",
            "Actions of lineworker by kind and outcome (planned: decided in a pass, also in a dry run)",
            &[("action", action), ("outcome", outcome)],
            n as f64,
        );
    }
}

/// Counts a model run of `step` (`repair`) with its `outcome` (pushed, unresolved,
/// usage_limit, failed) and, when the run reported them, its tokens and its cost.
pub fn model_run(step: &str, outcome: &str, report: Option<&crate::model_usage::ModelReport>) {
    add(
        "lineworker_model_runs_total",
        "Model runs by step and outcome",
        &[("step", step), ("outcome", outcome)],
        1.0,
    );
    let Some(r) = report else { return };
    let u = &r.usage;
    for (kind, n) in [
        ("input", u.input),
        ("output", u.output),
        ("cache_read", u.cache_read),
        ("cache_write", u.cache_write),
    ] {
        add(
            "lineworker_model_tokens_total",
            "Tokens of model runs by step and kind, as the runs reported them",
            &[("step", step), ("kind", kind)],
            n as f64,
        );
    }
    add(
        "lineworker_model_cost_usd_total",
        "The list-price equivalent of model runs in US dollars, as the runs reported it",
        &[("step", step)],
        r.cost_usd,
    );
}

/// The buckets of a model repair's duration, in seconds (a run of the model takes minutes).
pub const REPAIR_BUCKETS: [f64; 9] = [10.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0, 3600.0];

/// Counts a model repair attempt: by repository, case, outcome and model; its tokens by kind;
/// its reported cost; its duration.
pub fn repair(r: &crate::repair_log::RepairRecord) {
    let model = if r.model.is_empty() {
        "unknown"
    } else {
        &r.model
    };
    let (repo, case, outcome) = (r.repo.as_str(), r.case.as_str(), r.outcome.as_str());
    let mut g = global();
    g.add(
        "lineworker_repairs_total",
        "Model repair attempts by repository, case, outcome and model",
        &[
            ("repository", repo),
            ("case", case),
            ("outcome", outcome),
            ("model", model),
        ],
        1.0,
    );
    let u = &r.usage;
    for (kind, n) in [
        ("input", u.input),
        ("output", u.output),
        ("cache_read", u.cache_read),
        ("cache_write", u.cache_write),
    ] {
        g.add(
            "lineworker_repair_tokens_total",
            "Tokens of model repairs by repository, model and kind, as the runs reported them",
            &[("repository", repo), ("model", model), ("kind", kind)],
            n as f64,
        );
    }
    g.add(
        "lineworker_repair_cost_usd_total",
        "The list-price equivalent of model repairs in US dollars, as the runs reported it",
        &[("repository", repo), ("model", model)],
        r.cost_usd.unwrap_or(0.0),
    );
    g.observe(
        "lineworker_repair_duration_seconds",
        "How long a model repair attempt took, Job and checks included",
        &REPAIR_BUCKETS,
        &[],
        r.seconds as f64,
    );
}

/// Counts a notice delivery to `notifier` (chappe or webhook) with its outcome.
pub fn notification(notifier: &str, outcome: &str) {
    add(
        "lineworker_notifications_total",
        "Notices sent through a notifier, by outcome",
        &[("notifier", notifier), ("outcome", outcome)],
        1.0,
    );
}

/// The requests a forge says remain in the current rate-limit window, for `owner`'s installation.
pub fn rate_limit_remaining(forge: &str, owner: &str, remaining: f64) {
    set(
        "lineworker_rate_limit_remaining",
        "Requests left in the current rate-limit window, as the forge last said",
        &[("forge", forge), ("owner", owner)],
        remaining,
    );
}

/// A read that waited for a rate limit (`waited`) or gave up on it (`gave_up`).
pub fn rate_limit_wait(forge: &str, outcome: &str) {
    add(
        "lineworker_rate_limit_waits_total",
        "Reads that waited for a rate limit or gave up on it",
        &[("forge", forge), ("outcome", outcome)],
        1.0,
    );
}

/// Records a request that got no answer at all (refused, reset, timed out): `status="error"`.
pub fn failed_request(forge: &str) {
    add(
        FORGE_REQUESTS,
        FORGE_REQUESTS_HELP,
        &[
            ("forge", forge),
            ("status", "error"),
            ("conditional", "none"),
        ],
        1.0,
    );
}

/// The line a run ends with about requests and the cache: how many of the conditional reads were
/// `304`, and how many requests were used. `cache_on` is whether `cache_file` is set.
pub fn summary(r: &Registry, cache_on: bool) -> String {
    let used = r.sum(FORGE_REQUESTS, &[]);
    let used = format!("requests used: {used}");
    if !cache_on {
        return format!("cache: off; {used}");
    }
    let hits = r.sum(FORGE_REQUESTS, &[("conditional", "hit")]);
    let sent = hits + r.sum(FORGE_REQUESTS, &[("conditional", "miss")]);
    format!("cache: {hits} of {sent} conditional reads were 304; {used}")
}

/// [`summary`] of this process.
pub fn process_summary(cache_on: bool) -> String {
    summary(&global(), cache_on)
}

#[cfg(test)]
#[path = "metrics_test.rs"]
mod tests;
