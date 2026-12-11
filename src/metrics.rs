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

/// The values of the `class` label of `lineworker_pull_requests`.
pub const CLASSES: [&str; 8] = [
    "healthy",
    "skipped",
    "conflict",
    "removed",
    "red",
    "not-queued",
    "threads",
    "not-reviewed",
];

/// Sets `lineworker_pull_requests{repo,class}` for every class (zero for the absent ones, so a
/// class that emptied does not keep its old value).
pub fn pull_requests(repo: &str, counts: &BTreeMap<&str, usize>) {
    for class in CLASSES {
        set(
            "lineworker_pull_requests",
            "Open pull requests by class, as of the last pass of the repository",
            &[("repo", repo), ("class", class)],
            counts.get(class).copied().unwrap_or(0) as f64,
        );
    }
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
