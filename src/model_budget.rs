//! What the repair log of the last 24 hours and of a repository's latest attempts says about
//! whether a model run may start: the daily token and cost limits (`[model] tokens_per_day`,
//! `cost_usd_per_day`, #194) and the circuit breaker that switches model repair off for a
//! repository whose attempts keep pushing nothing (`[repository.repair.model]
//! disable_after_failures`, #209). The decisions are pure; [`portfolio_of`] reads the store.

use crate::model::Time;
use crate::model_access::Usd;
use crate::model_repair_decide::{Portfolio, portfolio};
use crate::pass::PORTFOLIO_KEY;
use crate::repair_decide::RepairConfig;
use crate::repair_log::{RepairRecord, Window, parse_lines, totals};
use crate::store::Store;

/// Whether the spend of the last 24 hours is at or above a limit that is set. A run's spend is
/// known only when it returns, so one run can overshoot; the next one does not start.
pub fn spent(tokens: Option<u64>, cost: Option<Usd>, day: &Window) -> bool {
    tokens.is_some_and(|t| day.tokens >= t)
        || cost.is_some_and(|c| (day.cost_usd * 1e6).round() >= c.0 as f64)
}

/// How many of the latest attempts of `repo` in a row pushed nothing. A push (or an answered
/// thread) ends the count; an attempt that says nothing about the model (it did not start, hit
/// the usage limit or a refused credential, or the head moved) is passed over.
///
/// A review (`case` `review`) is not a repair: it neither extends nor ends the count.
///
/// Only attempts within the last 24 hours count (`now`): the breaker closes by itself a day after
/// the last failed attempt, so a repository is never switched off for good by old failures.
pub fn failure_streak(records: &[RepairRecord], repo: &str, now: Time) -> usize {
    let mut n = 0;
    for r in records.iter().rev().filter(|r| {
        r.repo.eq_ignore_ascii_case(repo) && r.case != "review" && now - r.at < 24 * 3600
    }) {
        match r.outcome.as_str() {
            "pushed" | "answered" => break,
            "not_started" | "usage_limit" | "superseded" | "unauthenticated" => {}
            _ => n += 1,
        }
    }
    n
}

/// Whether `streak` attempts in a row without a push switch the repository off (`after` 0: never).
pub fn breaker_open(after: usize, streak: usize) -> bool {
    after > 0 && streak >= after
}

/// `[model] repairs_per_day`, as the repair of a repository carries it.
pub fn limit_of(repair: Option<&RepairConfig>) -> Option<usize> {
    repair
        .and_then(|r| r.model.as_ref())
        .and_then(|m| m.access.repairs_per_day)
}

/// What is left for the model repairs of `repo` in `store` at `now`: switched off by the breaker,
/// or the limit across repositories (the run counter, the token and the cost limit). A log that
/// cannot be read holds every run that depends on it.
pub fn portfolio_of(
    repair: Option<&RepairConfig>,
    store: &dyn Store,
    now: Time,
    repo: &str,
) -> Portfolio {
    let limit = limit_of(repair);
    let mc = repair.and_then(|r| r.model.as_ref());
    let (tokens, cost) = mc.map_or((None, None), |m| {
        (m.access.tokens_per_day, m.access.cost_usd_per_day)
    });
    let after = mc.map_or(0, |m| m.disable_after_failures);
    // The window of the markers' limits: within 24 hours, `now - at < DAY`.
    let used = match limit {
        Some(_) => store
            .ready()
            .and_then(|()| store.used(PORTFOLIO_KEY, now - 24 * 3600 + 1)),
        None => Ok(0),
    };
    let counted = portfolio(limit, used);
    if after == 0 && tokens.is_none() && cost.is_none() {
        return counted;
    }
    let Ok(lines) = store.repairs() else {
        return Portfolio::Unreadable;
    };
    let records = parse_lines(&lines);
    if breaker_open(after, failure_streak(&records, repo, now)) {
        Portfolio::Disabled
    } else if spent(tokens, cost, &totals(&records, now).day) {
        Portfolio::Left(0)
    } else {
        counted
    }
}

#[cfg(test)]
#[path = "model_budget_test.rs"]
mod tests;
