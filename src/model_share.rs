//! Keeping a share of a subscription's five-hour and weekly limits free (`[model]
//! subscription_max_share_5h`, `subscription_max_share_week`, #182). The decision is pure
//! ([`may_start`]); the reading comes from a [`crate::model_run::ModelRunner`] and is parsed here.
//!
//! Where the reading comes from. Claude Code in `--output-format stream-json --verbose` emits a
//! `rate_limit_event` whose `rate_limit_info.unifiedWindows` holds, per window (`five_hour`,
//! `seven_day`), the `utilization` (the fraction of the window used) and `resetsAt` (unix
//! seconds), read from the `anthropic-ratelimit-unified-*` response headers (checked against
//! Claude Code 2.1.337, see `src/testdata/claude_stream_rate_limit.jsonl`). `--output-format
//! json` carries none of it, so a run's own report cannot tell. The event is sent with a model
//! response, so the reading is one tiny model turn ([`PROBE_PROMPT`]) taken right before a run.

use serde_json::Value;

use crate::model::Time;
use crate::model_access::Share;
use crate::model_repair_decide::ModelRepairConfig;
use crate::model_run::ModelRunner;
use crate::repair::Report;

/// What the probe asks: one short answer, a few tokens of the subscription.
pub const PROBE_PROMPT: &str = "Reply with the word ok.";

/// One window of the subscription.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    /// The fraction of the window used; above 1 when usage ran past the cap.
    pub utilization: f64,
    pub resets_at: Time,
}

/// What Claude Code reported about the two windows; a window it did not report is `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Windows {
    pub five_hour: Option<Window>,
    pub week: Option<Window>,
}

/// Why a run does not start now.
#[derive(Clone, Debug, PartialEq)]
pub enum Wait {
    /// A window is at or above its share; its limit resets at `until`.
    Until { window: &'static str, until: Time },
    /// The usage could not be read, or lacks a configured window: fail closed.
    Unknown(String),
}

impl Wait {
    pub fn describe(&self) -> String {
        match self {
            Wait::Until { window, until } => format!(
                "the subscription's {window} usage is at or above the configured share until {}",
                crate::time::utc(*until)
            ),
            Wait::Unknown(why) => format!("the subscription's usage is unknown ({why})"),
        }
    }
}

/// Whether a run may start: every configured share must have room in its window. An unreadable
/// usage, or one without a configured window, holds the run.
pub fn may_start(
    usage: &Result<Windows, String>,
    shares: (Option<Share>, Option<Share>),
) -> Result<(), Wait> {
    type Pick = fn(&Windows) -> Option<Window>;
    let wanted: [(&'static str, Option<Share>, Pick); 2] = [
        ("five-hour", shares.0, |u| u.five_hour),
        ("weekly", shares.1, |u| u.week),
    ];
    if wanted.iter().all(|(_, share, _)| share.is_none()) {
        return Ok(());
    }
    let usage = usage.as_ref().map_err(|e| Wait::Unknown(e.clone()))?;
    let mut wait: Option<(&'static str, Time)> = None;
    for (name, share, pick) in wanted {
        let Some(share) = share else { continue };
        let w = pick(usage)
            .ok_or_else(|| Wait::Unknown(format!("the {name} window was not reported")))?;
        if w.utilization * 1e6 >= f64::from(share.0) && wait.is_none_or(|(_, t)| w.resets_at > t) {
            wait = Some((name, w.resets_at));
        }
    }
    wait.map_or(Ok(()), |(window, until)| Err(Wait::Until { window, until }))
}

/// Why the repair of `model` must not start now, if a share is configured and the usage `runner`
/// reads says so (or cannot be read): the report of a repair left out, which claims and writes
/// nothing and counts no attempt.
pub fn hold(runner: &dyn ModelRunner, model: Option<&ModelRepairConfig>) -> Option<Report> {
    let m = model?;
    let shares = m.access.shares();
    if shares == (None, None) {
        return None;
    }
    may_start(&runner.usage(&m.model), shares)
        .err()
        .map(|w| Report {
            pushed: None,
            line: format!("left out the repair with a model: {}", w.describe()),
            spent: false,
            record: None,
        })
}

/// The windows of the last `rate_limit_event` in the output of `claude -p --output-format
/// stream-json --verbose`.
pub fn parse_windows(stdout: &str) -> Result<Windows, String> {
    let window = |w: &Value| {
        Some(Window {
            utilization: w.get("utilization")?.as_f64()?,
            resets_at: w.get("resetsAt")?.as_i64()?,
        })
    };
    stdout
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .filter(|v| v.get("type").and_then(Value::as_str) == Some("rate_limit_event"))
        .find_map(|v| {
            let w = v.get("rate_limit_info")?.get("unifiedWindows")?;
            Some(Windows {
                five_hour: w.get("five_hour").and_then(window),
                week: w.get("seven_day").and_then(window),
            })
        })
        .ok_or_else(|| "the model's output holds no rate-limit event with its windows".into())
}

#[cfg(test)]
#[path = "model_share_test.rs"]
mod tests;
