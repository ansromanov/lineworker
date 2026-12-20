//! Every model repair attempt, counted (issue #190): what it was for, how it ended, how long it
//! took and what the model spent (its tokens and the cost Claude Code reports). Both runners
//! hand the attempt back through [`crate::repair::Report::record`]; the pass adds when it
//! returned, how long it took and the pull request's address, then logs it in the state store
//! (a file beside `store_file`, so a restart keeps it), counts it in the metrics and shows it on
//! the stats page. The functions here are pure, except [`note`].

use std::fmt::Write;

use serde::{Deserialize, Serialize};

use crate::model::Time;
use crate::model_repair::{ModelAttempt, ModelOutcome};
use crate::model_repair_decide::Case;
use crate::model_usage::Usage;
use crate::repair::Task;
use crate::stats::{esc, safe_link};
use crate::store::Store;

/// One model repair attempt.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RepairRecord {
    /// When the attempt returned.
    pub at: Time,
    pub repo: String,
    pub number: u64,
    #[serde(default)]
    pub url: String,
    pub head: String,
    /// `conflict` or `red`.
    pub case: String,
    /// The model that did the work, as it reported; else the configured one.
    pub model: String,
    /// One of [`outcome`]'s labels.
    pub outcome: String,
    /// How long the attempt took, Job and checks included.
    pub seconds: u64,
    pub usage: Usage,
    /// The list-price equivalent the model reported; `None` when no model reported.
    pub cost_usd: Option<f64>,
}

/// The few labels an attempt ends with (bounded, for the metrics).
pub fn outcome(o: &ModelOutcome) -> &'static str {
    match o {
        ModelOutcome::Pushed { .. } => "pushed",
        ModelOutcome::Answered => "answered",
        ModelOutcome::Unresolved { .. } => "unresolved",
        ModelOutcome::UsageLimit { .. } => "usage_limit",
        ModelOutcome::Unauthenticated { .. } => "unauthenticated",
        ModelOutcome::Failed { stage, why } => match *stage {
            "superseded" => "superseded",
            "fetch" | "checkout" | "merge" => "not_started",
            "fast check" => "check_failed",
            "paths" if why.contains("changed nothing") => "no_change",
            "paths" => "refused",
            _ if why.contains("timed out") || why.contains("did not finish within") => "timed_out",
            _ => "failed",
        },
    }
}

/// What the release comment of a claim says the attempt came to: the commit pushed, or that
/// nothing was and why (one of [`outcome`]'s labels).
pub fn said(o: &ModelOutcome) -> String {
    match o {
        ModelOutcome::Pushed { commit } => format!("pushed {}", crate::repair::short(commit)),
        _ => format!("nothing was pushed: {}", outcome(o)),
    }
}

/// The record of attempt `a` of `task`, without the time, the duration and the address (the
/// pass knows them).
pub fn record_of(task: &Task, a: &ModelAttempt) -> RepairRecord {
    let configured = task.config.model.as_ref().map(|m| m.model.clone());
    let reported = a.report.as_ref().map(|r| r.model.clone());
    let mut outcome = outcome(&a.outcome);
    // In a Job lineworker checks out again after the model ran: that run did start.
    if outcome == "not_started" && crate::model_repair::spent(a) {
        outcome = "failed";
    }
    RepairRecord {
        repo: task.repo.clone(),
        number: task.number,
        head: task.head.clone(),
        case: match task.case {
            Case::Conflict => "conflict",
            Case::RedChecks => "red",
            Case::Threads => "threads",
        }
        .into(),
        model: reported
            .filter(|m| !m.is_empty())
            .or(configured)
            .unwrap_or_default(),
        outcome: outcome.into(),
        usage: a
            .report
            .as_ref()
            .map(|r| r.usage.clone())
            .unwrap_or_default(),
        cost_usd: a.report.as_ref().map(|r| r.cost_usd),
        ..RepairRecord::default()
    }
}

/// `r` as one line of JSON.
pub fn line_of(r: &RepairRecord) -> String {
    serde_json::to_string(r).unwrap_or_default()
}

/// The records of `lines`; a line that cannot be read (torn, edited) is left out.
pub fn parse_lines(lines: &[String]) -> Vec<RepairRecord> {
    lines
        .iter()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// The sums of a window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Window {
    pub runs: usize,
    /// Runs that started the model: what `[model] repairs_per_day` counts.
    pub spent: usize,
    pub pushed: usize,
    pub tokens: u64,
    pub cost_usd: f64,
}

/// The last 24 hours and the last 7 days.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Totals {
    pub day: Window,
    pub week: Window,
}

/// The totals of `records` at `now`.
pub fn totals(records: &[RepairRecord], now: Time) -> Totals {
    let sum = |secs: Time| {
        let mut w = Window::default();
        for r in records.iter().filter(|r| now - r.at < secs) {
            w.runs += 1;
            w.spent += usize::from(r.outcome != "not_started");
            w.pushed += usize::from(r.outcome == "pushed");
            w.tokens += r.usage.total();
            w.cost_usd += r.cost_usd.unwrap_or(0.0);
        }
        w
    };
    Totals {
        day: sum(24 * 3600),
        week: sum(7 * 24 * 3600),
    }
}

/// The rows of the page's table: the latest `max` attempts, latest first, already HTML.
pub fn rows(records: &[RepairRecord], max: usize) -> Vec<Vec<String>> {
    records
        .iter()
        .rev()
        .take(max)
        .map(|r| {
            let pull = match safe_link(&r.url) {
                Some(url) => format!("<a href=\"{}\">#{}</a>", esc(url), r.number),
                None => format!("#{}", r.number),
            };
            let u = &r.usage;
            let mut tokens = String::new();
            let _ = write!(
                tokens,
                "{} in, {} out, {} cache read, {} cache write",
                u.input, u.output, u.cache_read, u.cache_write
            );
            vec![
                esc(&crate::time::utc(r.at)),
                format!("<code>{}</code>", esc(&r.repo)),
                pull,
                esc(&r.case),
                if r.model.is_empty() {
                    "unknown".into()
                } else {
                    esc(&r.model)
                },
                esc(&r.outcome),
                tokens,
                r.cost_usd
                    .map_or_else(|| "unknown".into(), |c| format!("${c:.4}")),
                crate::time::human(r.seconds as Time),
            ]
        })
        .collect()
}

/// The line above the table: today's and the week's totals, against the daily limit.
pub fn summary(t: &Totals, limit: Option<usize>) -> String {
    let limit = limit.map_or_else(|| "no limit".into(), |l| format!("of {l}"));
    format!(
        "Last 24 hours: {} attempts ({} started the model, {limit}), {} pushed, {} tokens, \
         ${:.4}. Last 7 days: {} attempts, {} pushed, {} tokens, ${:.4}. The cost is the \
         list-price equivalent the model reports.",
        t.day.runs,
        t.day.spent,
        t.day.pushed,
        t.day.tokens,
        t.day.cost_usd,
        t.week.runs,
        t.week.pushed,
        t.week.tokens,
        t.week.cost_usd
    )
}

/// The lines under the summary: the spend of the last 24 hours against `[model] tokens_per_day`
/// and `cost_usd_per_day` (when set), and each repository the circuit breaker switched off.
pub fn limit_lines(
    day: &Window,
    (tokens, cost): (Option<u64>, Option<crate::model_access::Usd>),
    off: &std::collections::BTreeSet<String>,
    records: &[RepairRecord],
    now: crate::model::Time,
) -> Vec<String> {
    let mut lines = Vec::new();
    if tokens.is_some() || cost.is_some() {
        let t = tokens.map_or_else(
            || format!("{} tokens, no limit", day.tokens),
            |l| format!("{} of {l} tokens", day.tokens),
        );
        let c = cost.map_or_else(
            || format!("${:.4}, no limit", day.cost_usd),
            |l| format!("${:.4} of ${:.4}", day.cost_usd, l.0 as f64 / 1e6),
        );
        let held = if crate::model_budget::spent(tokens, cost, day) {
            " A limit is reached: no model run starts until the 24 hours move on."
        } else {
            ""
        };
        lines.push(format!(
            "Spend of the last 24 hours against the limits: {t}; {c}.{held}"
        ));
    }
    for repo in off {
        let n = crate::model_budget::failure_streak(records, repo, now);
        lines.push(format!(
            "Model repair is switched off for {repo}: its last {n} attempts pushed nothing. It \
             comes back 24 hours after the last of them (see disable_after_failures)."
        ));
    }
    lines
}

/// Logs `r` in `store`, counts it in the metrics and keeps it for the page. `Err` when the store
/// could not log it (the metrics and the page have it anyway).
pub fn note(store: &dyn Store, r: &RepairRecord) -> Result<(), String> {
    crate::metrics::repair(r);
    crate::stats::global().repair(r.clone());
    store.log_repair(&line_of(r))
}

#[cfg(test)]
#[path = "repair_log_test.rs"]
mod tests;
