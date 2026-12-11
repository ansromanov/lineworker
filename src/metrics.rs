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
}

type Labels = Vec<(String, String)>;

struct Family {
    kind: Kind,
    help: &'static str,
    series: BTreeMap<Labels, f64>,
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
            };
            let _ = writeln!(out, "# HELP {name} {}", f.help);
            let _ = writeln!(out, "# TYPE {name} {kind}");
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
