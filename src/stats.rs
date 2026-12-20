//! What the stats page shows (ADR 0002, issue #140): the pull requests stuck now, each distinct
//! problem once, the recent passes with only their new errors, a row per repository, the recent
//! actions with the reason of a failure, API use (forbidden and not-found requests by endpoint)
//! and rate limits, and the effective configuration without secrets. [`Stats`]
//! is plain data with ring buffers; the process has one behind a `Mutex`, filled by `pass.rs` and
//! `main.rs`, and [`render`] turns it into HTML. The page is read-only, has no script (an
//! auto-refresh `<meta>` at most) and escapes everything it did not write itself.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write;
use std::sync::{Mutex, MutexGuard};

use crate::config::File;
use crate::model::Time;
use crate::stats_view::{self as view, Problem};
use crate::time::{human, utc};

const MAX_PASSES: usize = 50;
const MAX_ACTIONS: usize = 200;
const MAX_ERRORS: usize = 20;
const MAX_PROBLEMS: usize = 100;
/// The model repairs kept for the page's totals (a week's worth at most is summed) and table.
const MAX_REPAIRS: usize = crate::store::MAX_REPAIRS;
const SHOWN_REPAIRS: usize = 20;

#[derive(Clone, Debug, PartialEq)]
pub struct PassRecord {
    pub at: Time,
    pub seconds: f64,
    pub repositories: usize,
    pub failed: usize,
    pub errors: Vec<String>,
}

/// A stuck pull request, as of the last read of its repository.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PullRow {
    pub number: u64,
    pub title: String,
    pub url: String,
    /// The class label, as in the metrics (`red`, `conflict`, ...).
    pub class: String,
    /// Since when it is in that class, when the classifier says.
    pub since: Option<Time>,
}

/// A pull request currently handed to a person, as of the last pass over its repository.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OwnerRow {
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    pub class: String,
    pub reason: String,
    pub since: Time,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepoStatus {
    /// Pull requests by class, as of the last read.
    pub classes: BTreeMap<String, usize>,
    /// The stuck pull requests, as of the last read.
    pub pulls: Vec<PullRow>,
    /// Pull requests currently handed to a person, as of the last read.
    pub owners: Vec<OwnerRow>,
    pub read_at: Time,
    pub last_action: Option<(Time, String)>,
    pub last_error: Option<(Time, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActionRecord {
    pub at: Time,
    pub repo: String,
    pub number: u64,
    pub url: String,
    pub what: String,
    /// `would` (a dry run), `did` or `failed`.
    pub outcome: String,
    /// Who was told: `session <handle>`, or `owner: nobody on the branch`.
    pub to: Option<String>,
    /// Why it failed, as the forge or the notifier said.
    pub reason: Option<String>,
}

#[derive(Default)]
pub struct Stats {
    pub started: Time,
    passes: VecDeque<PassRecord>,
    repos: BTreeMap<String, RepoStatus>,
    actions: VecDeque<ActionRecord>,
    problems: BTreeMap<String, Problem>,
    config: Vec<(String, String)>,
    repairs: VecDeque<crate::repair_log::RepairRecord>,
    /// Whether the repairs of the store were read (once per process).
    repairs_loaded: bool,
    /// `[model] repairs_per_day`, for the page.
    repair_limit: Option<usize>,
    /// `[model] tokens_per_day` and `cost_usd_per_day`, for the page.
    spend_limits: (Option<u64>, Option<crate::model_access::Usd>),
    /// Repositories whose model repair the circuit breaker switched off, as of their last pass.
    breakers: std::collections::BTreeSet<String>,
}

fn push<T>(q: &mut VecDeque<T>, item: T, max: usize) {
    q.push_back(item);
    while q.len() > max {
        q.pop_front();
    }
}

impl Stats {
    pub const fn new() -> Stats {
        Stats {
            started: 0,
            passes: VecDeque::new(),
            repos: BTreeMap::new(),
            actions: VecDeque::new(),
            problems: BTreeMap::new(),
            config: Vec::new(),
            repairs: VecDeque::new(),
            repairs_loaded: false,
            repair_limit: None,
            spend_limits: (None, None),
            breakers: std::collections::BTreeSet::new(),
        }
    }

    pub fn pass(&mut self, mut record: PassRecord) {
        view::track(&mut self.problems, &record, MAX_PROBLEMS);
        record.errors.truncate(MAX_ERRORS);
        record.errors = record.errors.iter().map(|e| short(e, 300)).collect();
        push(&mut self.passes, record, MAX_PASSES);
    }

    pub fn repo_read(
        &mut self,
        repo: &str,
        classes: &BTreeMap<&str, usize>,
        pulls: Vec<PullRow>,
        owners: Vec<OwnerRow>,
        now: Time,
    ) {
        let r = self.repos.entry(repo.to_string()).or_default();
        r.classes = classes.iter().map(|(k, v)| (k.to_string(), *v)).collect();
        r.pulls = pulls;
        r.owners = owners;
        r.read_at = now;
        r.last_error = None;
    }

    pub fn repo_failed(&mut self, repo: &str, error: &str, now: Time) {
        let r = self.repos.entry(repo.to_string()).or_default();
        // The metrics drop a failed repository; the page does not keep its old counts either.
        r.classes.clear();
        r.pulls.clear();
        r.owners.clear();
        r.last_error = Some((now, short(error, 300)));
    }

    pub fn action(&mut self, record: ActionRecord) {
        let r = self.repos.entry(record.repo.clone()).or_default();
        r.last_action = Some((record.at, format!("{} ({})", record.what, record.outcome)));
        push(&mut self.actions, record, MAX_ACTIONS);
    }

    /// Drops the repositories neither read nor failed since `since` (the start of the pass that
    /// just finished): they left the configuration or were skipped.
    pub fn finish_pass(&mut self, since: Time) {
        self.repos.retain(|_, r| {
            r.read_at >= since || r.last_error.as_ref().is_some_and(|(t, _)| *t >= since)
        });
    }

    pub fn set_config(&mut self, rows: Vec<(String, String)>) {
        self.config = rows;
    }

    /// A model repair attempt that just returned.
    pub fn repair(&mut self, record: crate::repair_log::RepairRecord) {
        push(&mut self.repairs, record, MAX_REPAIRS);
    }

    /// Whether the attempts the store logged before this process were read.
    pub fn repairs_loaded(&self) -> bool {
        self.repairs_loaded
    }

    /// `[model] repairs_per_day`, for the page.
    pub fn set_repair_limit(&mut self, limit: Option<usize>) {
        self.repair_limit = limit;
    }

    /// `[model] tokens_per_day` and `cost_usd_per_day`, for the page.
    pub fn set_spend_limits(
        &mut self,
        tokens: Option<u64>,
        cost: Option<crate::model_access::Usd>,
    ) {
        self.spend_limits = (tokens, cost);
    }

    /// Whether the circuit breaker has model repair switched off for `repo`.
    pub fn set_breaker(&mut self, repo: &str, off: bool) {
        if off {
            self.breakers.insert(repo.to_string());
        } else {
            self.breakers.remove(repo);
        }
    }

    /// The attempts the store logged before this process, taken once, before those of this
    /// process.
    pub fn load_repairs(&mut self, logged: Vec<crate::repair_log::RepairRecord>) {
        if std::mem::replace(&mut self.repairs_loaded, true) {
            return;
        }
        let new = std::mem::take(&mut self.repairs);
        for r in logged.into_iter().chain(new) {
            push(&mut self.repairs, r, MAX_REPAIRS);
        }
    }

    pub fn repairs(&self) -> Vec<crate::repair_log::RepairRecord> {
        self.repairs.iter().cloned().collect()
    }

    pub fn passes(&self) -> &VecDeque<PassRecord> {
        &self.passes
    }

    pub fn actions(&self) -> &VecDeque<ActionRecord> {
        &self.actions
    }

    pub fn repo(&self, name: &str) -> Option<&RepoStatus> {
        self.repos.get(name)
    }

    pub fn problems(&self) -> &BTreeMap<String, Problem> {
        &self.problems
    }
}

static GLOBAL: Mutex<Stats> = Mutex::new(Stats::new());

pub fn global() -> MutexGuard<'static, Stats> {
    GLOBAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// The effective configuration for the page: every setting that is not a secret. A token, a key
/// or a webhook URL is only ever a file name here, and its contents are not read.
pub fn config_rows(file: &File) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    let mut add = |k: &str, v: String| rows.push((k.to_string(), v));
    let or = |v: &Option<String>, d: &str| v.clone().unwrap_or_else(|| d.to_string());
    add("label", or(&file.label, "(default)"));
    add("merge_method", or(&file.merge_method, "(default)"));
    add("state", or(&file.state, "comments"));
    add("cache_file", or(&file.cache_file, "off"));
    add(
        "fail_on_repository_error",
        file.fail_on_repository_error.unwrap_or(true).to_string(),
    );
    if let Some(b) = &file.review_bots {
        add("review_bots", b.join(", "));
    }
    if let Some(app) = file.github.as_ref().and_then(|g| g.app.as_ref()) {
        add(
            "github.app",
            format!("id {}, key file {}", app.app_id, app.private_key_file),
        );
    }
    for f in &file.forges {
        let mut parts = vec![format!("{:?}", f.kind)];
        parts.extend(f.url.iter().cloned());
        if let Some(t) = &f.token_file {
            parts.push(format!("token file {t}"));
        }
        if let Some(a) = &f.app {
            parts.push(format!(
                "app id {}, key file {}",
                a.app_id, a.private_key_file
            ));
        }
        if !f.owners.is_empty() {
            parts.push(format!("owners {}", f.owners.join(", ")));
        }
        if f.discover.is_some() {
            parts.push("discovers installations".into());
        }
        add(&format!("forge {}", f.name), parts.join("; "));
    }
    if let Some(c) = &file.chappe {
        add("chappe", format!("{}; token file {}", c.url, c.token_file));
    }
    if let Some(w) = &file.webhook {
        add("webhook", format!("URL in file {}", w.url_file));
    }
    if let Some(m) = &file.model {
        add("model", format!("{:?}", m.auth));
    }
    add("repositories", file.repositories.len().to_string());
    rows
}

/// A link only if it is http(s), since the address came from a forge.
pub(crate) fn safe_link(url: &str) -> Option<&str> {
    (url.starts_with("https://") || url.starts_with("http://")).then_some(url)
}

/// At most `max` characters of `text`, with an ellipsis when it was cut.
pub(crate) fn short(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max).collect();
    format!("{cut}…")
}

pub(crate) fn esc(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The data of the API table: `(forge, status, conditional, count)`, the rate limits
/// `(forge, owner, remaining)`, and the forbidden and not-found requests
/// `(forge, status, endpoint, count)`.
pub struct Api {
    pub requests: Vec<(String, String, String, f64)>,
    pub limits: Vec<(String, String, f64)>,
    pub refused: Vec<(String, String, String, f64)>,
}

/// The API numbers of this process, from the metrics.
pub fn api_now() -> Api {
    let label = |l: &[(String, String)], k: &str| {
        l.iter()
            .find(|(lk, _)| lk == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    Api {
        requests: crate::metrics::global_series(crate::metrics::FORGE_REQUESTS)
            .into_iter()
            .map(|(l, n)| {
                (
                    label(&l, "forge"),
                    label(&l, "status"),
                    label(&l, "conditional"),
                    n,
                )
            })
            .collect(),
        limits: crate::metrics::global_series("lineworker_rate_limit_remaining")
            .into_iter()
            .map(|(l, n)| (label(&l, "forge"), label(&l, "owner"), n))
            .collect(),
        refused: crate::metrics::global_series(crate::metrics::FORGE_REFUSED)
            .into_iter()
            .map(|(l, n)| {
                (
                    label(&l, "forge"),
                    label(&l, "status"),
                    label(&l, "endpoint"),
                    n,
                )
            })
            .collect(),
    }
}

/// The plain-text digest of this process, for `/digest`.
pub fn digest(now: Time) -> String {
    let stats = global();
    let attention = view::needs_attention(&stats.repos, &stats.actions);
    view::digest_text(&attention, &stats.actions, &stats.problems, now)
}

/// The page of this process.
pub fn page(mode: &str, now: Time) -> String {
    render(&global(), &api_now(), mode, now)
}

fn table(out: &mut String, title: &str, head: &[&str], rows: &[Vec<String>]) {
    let _ = write!(out, "<h2>{}</h2>", esc(title));
    if rows.is_empty() {
        out.push_str("<p class=\"none\">nothing yet</p>");
        return;
    }
    out.push_str("<table><thead><tr>");
    for h in head {
        let _ = write!(out, "<th>{}</th>", esc(h));
    }
    out.push_str("</tr></thead><tbody>");
    for row in rows {
        out.push_str("<tr>");
        for cell in row {
            // Cells are already HTML: every value was escaped (or written here) by the caller.
            let _ = write!(out, "<td>{cell}</td>");
        }
        out.push_str("</tr>");
    }
    out.push_str("</tbody></table>");
}

/// The page, at time `now`, for `mode` (`run` or `serve`).
pub fn render(stats: &Stats, api: &Api, mode: &str, now: Time) -> String {
    let mut out = String::from(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta http-equiv=\"refresh\" content=\"30\">\
         <title>lineworker</title><style>\
         body{font:14px system-ui,sans-serif;margin:2rem;max-width:80rem}\
         table{border-collapse:collapse;margin-bottom:1rem}\
         th,td{border:1px solid #ccc;padding:.25rem .6rem;text-align:left;vertical-align:top}\
         th{background:#f3f3f3}.bad{color:#b00}\
         .cards{display:flex;gap:1rem;flex-wrap:wrap;margin:1rem 0}\
         .card{border:1px solid #ccc;border-radius:.4rem;padding:.5rem 1rem;min-width:11rem}\
         .card .k{color:#555;font-size:.85em}.card .v{font-size:1.5em;font-weight:600}\
         .card .n{color:#555;font-size:.85em}.none{color:#777}code{background:#f3f3f3;padding:0 .2rem}\
         </style></head><body>",
    );
    let _ = write!(
        out,
        "<h1>lineworker {}</h1><p>{} mode, up {} (since {}). Read-only; the same numbers are on \
         <a href=\"/metrics\">/metrics</a>. Refreshes every 30 s.</p>",
        esc(crate::version()),
        esc(mode),
        human(now - stats.started),
        utc(stats.started)
    );

    let attention = view::needs_attention(&stats.repos, &stats.actions);
    out.push_str(&view::summary(
        &attention,
        &stats.actions,
        &stats.passes,
        &stats.problems,
        now,
    ));
    table(
        &mut out,
        "Needs attention now",
        &[
            "pull request",
            "title",
            "class",
            "stuck for",
            "last action",
            "told",
        ],
        &view::attention_rows(&attention, now),
    );
    let owners: Vec<OwnerRow> = stats
        .repos
        .values()
        .flat_map(|r| r.owners.iter().cloned())
        .collect();
    out.push_str(&view::owner_section(&owners, now));
    table(
        &mut out,
        "Problems (each once)",
        &["problem", "first seen", "last seen", "passes"],
        &view::problem_rows(&stats.problems, stats.passes.back().map(|p| p.at)),
    );
    table(
        &mut out,
        "Recent passes",
        &["started", "took", "repositories", "failed", "new errors"],
        &view::pass_rows(&stats.passes),
    );

    let rows: Vec<Vec<String>> = stats
        .repos
        .iter()
        .map(|(name, r)| {
            let classes: Vec<String> = r
                .classes
                .iter()
                .filter(|(c, n)| **n > 0 && *c != "healthy")
                .map(|(c, n)| format!("{} {}", esc(c), n))
                .collect();
            let healthy = r.classes.get("healthy").copied().unwrap_or(0);
            let mut state = classes.join(", ");
            if healthy > 0 {
                if !state.is_empty() {
                    state.push_str(", ");
                }
                let _ = write!(state, "healthy {healthy}");
            }
            if state.is_empty() {
                state = "no open pull requests".into();
            }
            vec![
                format!("<code>{}</code>", esc(name)),
                state,
                r.last_action
                    .as_ref()
                    .map(|(t, a)| format!("{}: {}", esc(&utc(*t)), esc(&short(a, 120))))
                    .unwrap_or_default(),
                r.last_error
                    .as_ref()
                    .map(|(t, e)| {
                        format!("<span class=\"bad\">{}: {}</span>", esc(&utc(*t)), esc(e))
                    })
                    .unwrap_or_default(),
            ]
        })
        .collect();
    table(
        &mut out,
        "Repositories",
        &["repository", "pull requests", "last action", "last error"],
        &rows,
    );

    let rows: Vec<Vec<String>> = stats
        .actions
        .iter()
        .rev()
        .map(|a| {
            let pull = match (a.number, safe_link(&a.url)) {
                (0, _) => String::new(),
                (n, Some(url)) => format!("<a href=\"{}\">#{n}</a>", esc(url)),
                (n, None) => format!("#{n}"),
            };
            vec![
                esc(&utc(a.at)),
                format!("<code>{}</code>", esc(&a.repo)),
                pull,
                esc(&short(&a.what, 200)),
                esc(&a.outcome),
                a.to.as_deref().map(esc).unwrap_or_default(),
                a.reason
                    .as_deref()
                    .map(|r| format!("<span class=\"bad\">{}</span>", esc(&short(r, 300))))
                    .unwrap_or_default(),
            ]
        })
        .collect();
    table(
        &mut out,
        "Recent actions",
        &[
            "when",
            "repository",
            "pull request",
            "what",
            "outcome",
            "told",
            "why it failed",
        ],
        &rows,
    );

    let repairs: Vec<_> = stats.repairs.iter().cloned().collect();
    table(
        &mut out,
        "Repairs with a model",
        &[
            "when",
            "repository",
            "pull request",
            "case",
            "model",
            "outcome",
            "tokens",
            "cost",
            "took",
        ],
        &crate::repair_log::rows(&repairs, SHOWN_REPAIRS),
    );
    let totals = crate::repair_log::totals(&repairs, now);
    let _ = write!(
        out,
        "<p>{}</p>",
        esc(&crate::repair_log::summary(&totals, stats.repair_limit))
    );
    for line in crate::repair_log::limit_lines(
        &totals.day,
        stats.spend_limits,
        &stats.breakers,
        &repairs,
        now,
    ) {
        let _ = write!(out, "<p>{}</p>", esc(&line));
    }

    let rows: Vec<Vec<String>> = api
        .requests
        .iter()
        .map(|(f, s, c, n)| vec![esc(f), esc(s), esc(c), format!("{n}")])
        .collect();
    table(
        &mut out,
        "API requests",
        &["forge", "status", "conditional", "count"],
        &rows,
    );
    let rows: Vec<Vec<String>> = api
        .refused
        .iter()
        .map(|(f, s, e, n)| {
            vec![
                esc(f),
                esc(s),
                format!("<code>{}</code>", esc(e)),
                format!("{n}"),
            ]
        })
        .collect();
    table(
        &mut out,
        "Forbidden and not found, by endpoint",
        &["forge", "status", "endpoint", "count"],
        &rows,
    );
    let rows: Vec<Vec<String>> = api
        .limits
        .iter()
        .map(|(f, o, n)| vec![esc(f), esc(o), format!("{n}")])
        .collect();
    table(
        &mut out,
        "Rate limits (remaining, as the forge last said)",
        &["forge", "owner", "remaining"],
        &rows,
    );

    let rows: Vec<Vec<String>> = stats
        .config
        .iter()
        .map(|(k, v)| vec![format!("<code>{}</code>", esc(k)), esc(v)])
        .collect();
    table(
        &mut out,
        "Configuration (no secrets: files are named, never read here)",
        &["setting", "value"],
        &rows,
    );
    out.push_str("</body></html>");
    out
}

#[cfg(test)]
#[path = "stats_test.rs"]
mod tests;
