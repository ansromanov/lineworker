//! What a model run spent, read from the final JSON of `claude -p --output-format json`, and
//! the one usage line a comment ends with. Pure: tested with plain strings.
//!
//! The cost is the one Claude Code reports (`total_cost_usd`, its list-price equivalent, also
//! for a subscription). The price table below is used only for the estimate of a dry run.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::Time;

/// Tokens of a run, summed over every model it used.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Usage {
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }
}

/// The final result of a run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelReport {
    /// The model that did the work: of the models the run used, the one that wrote the most
    /// (Claude Code may use a small model for background work). Empty when not reported.
    pub model: String,
    pub is_error: bool,
    /// `success`, `error_max_turns`, `error_during_execution`, …
    pub subtype: String,
    /// The model's last answer.
    pub result: String,
    pub turns: u32,
    pub duration_ms: u64,
    /// Time spent waiting on the API (`duration_api_ms`): 0 when no request reached a model.
    pub api_ms: u64,
    /// The list-price equivalent Claude Code reports.
    pub cost_usd: f64,
    pub usage: Usage,
}

/// A usage limit the run hit: until when, when the answer says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    Until(Time),
    Unknown,
}

/// How long nothing starts after a usage limit whose reset time cannot be read.
pub const LIMIT_BACKOFF: Time = 3600;

fn u64_of(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// Reads the final result from the output of `claude -p --output-format json`: the last line
/// that is a JSON object of `"type": "result"` (or the whole output, when it is one).
pub fn parse_report(stdout: &str) -> Result<ModelReport, String> {
    let v = stdout
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .chain(serde_json::from_str::<Value>(stdout.trim()).ok())
        .find(|v| v.get("type").and_then(Value::as_str) == Some("result"))
        .ok_or("the model's output holds no final result")?;
    let text = |key: &str| {
        v.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let mut report = ModelReport {
        model: String::new(),
        is_error: v.get("is_error").and_then(Value::as_bool).unwrap_or(true),
        subtype: text("subtype"),
        result: text("result"),
        turns: u64_of(&v, "num_turns").try_into().unwrap_or(u32::MAX),
        duration_ms: u64_of(&v, "duration_ms"),
        api_ms: u64_of(&v, "duration_api_ms"),
        cost_usd: v
            .get("total_cost_usd")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        usage: Usage::default(),
    };
    match v.get("modelUsage").and_then(Value::as_object) {
        Some(models) if !models.is_empty() => {
            let mut most = 0;
            for (name, m) in models {
                let out = u64_of(m, "outputTokens");
                if report.model.is_empty() || out > most {
                    most = out;
                    report.model = name.clone();
                }
                report.usage.input += u64_of(m, "inputTokens");
                report.usage.output += out;
                report.usage.cache_read += u64_of(m, "cacheReadInputTokens");
                report.usage.cache_write += u64_of(m, "cacheCreationInputTokens");
            }
        }
        _ => {
            let u = v.get("usage").cloned().unwrap_or(Value::Null);
            report.usage = Usage {
                input: u64_of(&u, "input_tokens"),
                output: u64_of(&u, "output_tokens"),
                cache_read: u64_of(&u, "cache_read_input_tokens"),
                cache_write: u64_of(&u, "cache_creation_input_tokens"),
            };
        }
    }
    Ok(report)
}

/// What an answer that failed on its login says (lower case): Claude Code 2.1.322 answers an
/// expired login with "Failed to authenticate: OAuth session expired …" (the fixture
/// `src/testdata/claude_result_auth_error.json`), no login at all with "Not logged in · Please
/// run /login" (`claude_result_not_logged_in.json`); a bad key with "Invalid API key"; the API
/// with a 401 `authentication_error`.
pub const AUTH_FAILURES: [&str; 7] = [
    "failed to authenticate",
    "invalid api key",
    "authentication_error",
    "api error: 401",
    "oauth token has expired",
    "oauth session expired",
    "please run /login",
];

/// Whether the run failed because its credential was refused: a problem of the configuration,
/// not of the pull request. The answer's text may echo the pull request, so a phrase alone is
/// not enough: the run must also have reached no model. A refused login in Claude Code 2.1.322
/// reports `duration_api_ms` 0, an empty `modelUsage` and no tokens (its `num_turns` is 1 and
/// `api_error_status` null, so neither tells).
pub fn auth_failure(report: &ModelReport) -> bool {
    let reached_no_model =
        report.api_ms == 0 && report.usage.total() == 0 && report.model.is_empty();
    let text = report.result.to_lowercase();
    report.is_error && reached_no_model && AUTH_FAILURES.iter().any(|p| text.contains(p))
}

/// The usage limit a failed run reports, if it is one. Claude Code says either
/// `… usage limit reached|<unix time>` or, in newer versions, a sentence with the local time of
/// the reset (`… resets 3pm`), which is not read: then the reset is unknown. An API key's rate
/// limit (`429`, `rate_limit_error`) counts as a limit with an unknown reset.
pub fn limit_of(report: &ModelReport) -> Option<Limit> {
    if !report.is_error {
        return None;
    }
    let text = report.result.to_lowercase();
    const SIGNS: &[&str] = &[
        "usage limit",
        "hit your limit",
        "limit reached",
        "rate_limit_error",
        "rate limit",
    ];
    if !SIGNS.iter().any(|s| text.contains(s)) {
        return None;
    }
    let epoch = text.rsplit_once('|').and_then(|(_, t)| {
        let digits: String = t.trim().chars().take_while(char::is_ascii_digit).collect();
        (digits.len() >= 9)
            .then(|| digits.parse::<Time>().ok())
            .flatten()
    });
    Some(epoch.map_or(Limit::Unknown, Limit::Until))
}

/// Whether the model a run used is the configured one. An alias without a `-` (`haiku`,
/// `sonnet`) matches its family; a full name matches itself and its dated snapshots.
pub fn model_matches(configured: &str, actual: &str) -> bool {
    let (c, a) = (configured.trim(), actual.trim());
    if c.is_empty() || a.is_empty() {
        return false;
    }
    if c.contains('-') {
        a == c || a.starts_with(&format!("{c}-"))
    } else {
        a.to_lowercase().contains(&c.to_lowercase())
    }
}

/// `410k`, `1.2M`, `950`.
pub fn short_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1000 {
        format!("{}k", (n as f64 / 1000.0).round() as u64)
    } else {
        n.to_string()
    }
}

/// `haiku · 14 turns · 410k tokens (395k from cache) · $0.21 at list price`.
pub fn usage_line(r: &ModelReport) -> String {
    format!(
        "{} · {} turn{} · {} tokens ({} from cache) · ${:.2} at list price",
        if r.model.is_empty() { "?" } else { &r.model },
        r.turns,
        if r.turns == 1 { "" } else { "s" },
        short_tokens(r.usage.total()),
        short_tokens(r.usage.cache_read),
        r.cost_usd
    )
}

/// List prices in US dollars per million tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
}

/// When [`PRICES`] was last checked against Anthropic's published prices.
pub const PRICES_UPDATED: &str = "2026-11-03";

/// The list prices of the current model of each family (Haiku 5.5, Sonnet 5.5, Opus 5.5,
/// Fable 5.2), last updated [`PRICES_UPDATED`]. Used only for a dry run's estimate; the usage
/// line shows the cost Claude Code reports. Haiku 5.5's cache-read price was not in the source;
/// a tenth of its input price reproduces the cost of real runs exactly (with cache writes at
/// twice the input price), see `the_haiku_prices_reproduce_the_real_costs`.
pub const PRICES: &[(&str, Price)] = &[
    (
        "haiku",
        Price {
            input: 0.10,
            output: 0.50,
            cache_read: 0.01,
        },
    ),
    (
        "sonnet",
        Price {
            input: 2.0,
            output: 10.0,
            cache_read: 0.10,
        },
    ),
    (
        "opus",
        Price {
            input: 4.0,
            output: 20.0,
            cache_read: 0.20,
        },
    ),
    (
        "fable",
        Price {
            input: 8.0,
            output: 40.0,
            cache_read: 0.20,
        },
    ),
];

/// What one turn is assumed to read and write for the estimate: Claude Code's system prompt
/// and tool descriptions alone are about 30 thousand tokens.
pub const CONTEXT_PER_TURN: f64 = 40_000.0;
pub const OUTPUT_PER_TURN: f64 = 2_000.0;

/// The list price of `model`'s family, if known.
pub fn price(model: &str) -> Option<Price> {
    let m = model.to_lowercase();
    PRICES
        .iter()
        .find(|(family, _)| m.contains(family))
        .map(|(_, p)| *p)
}

/// An estimate of a run of `max_turns` turns in dollars at list price: every turn's context
/// read from the cache, and none of it. `None` for a model of an unknown family.
pub fn estimate(model: &str, max_turns: u32) -> Option<(f64, f64)> {
    let p = price(model)?;
    let turns = f64::from(max_turns);
    let out = turns * OUTPUT_PER_TURN * p.output / 1e6;
    let cached = turns * CONTEXT_PER_TURN * p.cache_read / 1e6;
    let uncached = turns * CONTEXT_PER_TURN * p.input / 1e6;
    Some((cached + out, uncached + out))
}

#[cfg(test)]
#[path = "model_usage_test.rs"]
mod tests;
