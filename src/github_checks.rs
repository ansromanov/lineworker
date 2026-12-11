//! State in a check run instead of comments (`state = "checks"`, GitHub only).
//!
//! A record that is only state (a rerun was asked, the author's session was told) is written
//! into one check run named `lineworker` on the head commit, so nothing is added to the
//! conversation of a pull request that other people read; a hand-over to a person stays a
//! comment, because a person must see it. Records are read back from the check runs of the head
//! (already fetched for the checks) and only those created by lineworker's own app count.
//!
//! Creating a check run needs a GitHub App with the Checks permission set to write: a personal
//! token cannot.

use serde_json::{Value, json};

use crate::act::Write;
use crate::github::GitHub;
use crate::markers::record_of;
use crate::model::Time;
use crate::time::parse_rfc3339;

static ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Turns state in check runs on for this process (`state = "checks"`).
pub fn enable() {
    ENABLED.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(std::sync::atomic::Ordering::Relaxed)
}

/// The name of the check run.
pub const NAME: &str = "lineworker";
/// Between two records in the summary.
const SEP: &str = "\n\n---\n\n";
/// Below GitHub's 65535-character limit of a check run summary.
const MAX_SUMMARY: usize = 60_000;
const AT: &str = "<!-- lineworker-at:";

/// Appends a record, stamped with the time it was written, to the summary so far.
pub fn append(existing: Option<&str>, body: &str, at: Time) -> String {
    let record = format!("{}\n{AT} {at} -->", body.trim_end());
    let mut blocks: Vec<&str> = existing
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(|e| e.split(SEP).collect())
        .unwrap_or_default();
    blocks.push(&record);
    // GitHub refuses a longer summary: the oldest records go first.
    while blocks.len() > 1
        && blocks.iter().map(|b| b.len() + SEP.len()).sum::<usize>() > MAX_SUMMARY
    {
        blocks.remove(0);
    }
    blocks.join(SEP)
}

/// The records of a check-run listing written by the app `slug`: `(record, time)`.
pub fn records(runs: &Value, slug: &str) -> Vec<(String, Time)> {
    let mut out = Vec::new();
    for run in runs["check_runs"].as_array().into_iter().flatten() {
        let ours = run["name"] == NAME
            && run["app"]["slug"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(slug));
        if !ours {
            continue;
        }
        let made = run["completed_at"]
            .as_str()
            .or(run["started_at"].as_str())
            .and_then(parse_rfc3339)
            .unwrap_or(0);
        for block in run["output"]["summary"]
            .as_str()
            .unwrap_or_default()
            .split(SEP)
        {
            let at = block
                .lines()
                .find_map(|l| l.trim().strip_prefix(AT))
                .and_then(|l| l.trim().strip_suffix("-->"))
                .and_then(|t| t.trim().parse().ok())
                .unwrap_or(made);
            out.push((block.to_string(), at));
        }
    }
    out
}

/// The request body that creates the check run.
pub fn create_body(head: &str, summary: &str) -> Value {
    json!({
        "name": NAME,
        "head_sha": head,
        "status": "completed",
        "conclusion": "neutral",
        "output": {"title": "lineworker's record", "summary": summary},
    })
}

/// The request body that replaces the summary of an existing check run.
pub fn update_body(summary: &str) -> Value {
    json!({"output": {"title": "lineworker's record", "summary": summary}})
}

/// Whether `write` is a record that belongs in the check run, and the head it is about.
pub fn record_head(write: &Write) -> Option<String> {
    match write {
        Write::Comment { body, .. } => record_of(body).map(|(_, head)| head),
        _ => None,
    }
}

impl GitHub {
    /// Writes a record into the check run of `head`: creates it, or appends to the one that
    /// lineworker's app made.
    pub(crate) fn write_record(
        &self,
        repo: &str,
        head: &str,
        body: &str,
        at: Time,
    ) -> Result<(), String> {
        let slug = self
            .app_slug()
            .ok_or("state = \"checks\" needs lineworker to act as a GitHub App")?;
        let listing = self.get(&format!(
            "/repos/{repo}/commits/{head}/check-runs?check_name={NAME}&per_page=100"
        ))?;
        let ours = listing["check_runs"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| {
                r["name"] == NAME
                    && r["app"]["slug"]
                        .as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case(&slug))
            });
        match ours {
            Some(run) => {
                let id = run["id"].as_u64().ok_or("the check run has no id")?;
                let summary = append(run["output"]["summary"].as_str(), body, at);
                self.send(
                    "PATCH",
                    &format!("{}/repos/{repo}/check-runs/{id}", self.api),
                    &update_body(&summary),
                )?;
            }
            None => {
                self.send(
                    "POST",
                    &format!("{}/repos/{repo}/check-runs", self.api),
                    &create_body(head, &append(None, body, at)),
                )?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "github_checks_test.rs"]
mod tests;
