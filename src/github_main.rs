//! GitHub facts about the default branch: workflow runs, commits, and merged pull requests.

use serde_json::Value;

use crate::github::{commit_files, ends_with_pr_number};
use crate::mainline::touches_code;
use crate::mainline::{MainCommit, MergedPull};
use crate::model::{Failure, Time};
use crate::time::parse_rfc3339;

/// The latest scheduled run of the default branch: its time and its failure.
pub fn scheduled_run(runs: &Value) -> Option<(Time, Option<Failure>)> {
    // A cancelled run says nothing about the default branch: the one before it counts.
    let run = runs["workflow_runs"]
        .as_array()?
        .iter()
        .find(|r| r["conclusion"] != "cancelled")?;
    if run["status"] != "completed" {
        return None;
    }
    let at = run["updated_at"].as_str().and_then(parse_rfc3339)?;
    let failed = !matches!(
        run["conclusion"].as_str(),
        Some("success" | "skipped" | "neutral")
    );
    let failure = failed.then(|| Failure {
        job: run["name"].as_str().unwrap_or("scheduled run").to_string(),
        first_error: format!(
            "the scheduled run {}",
            run["conclusion"].as_str().unwrap_or("failed")
        ),
    });
    Some((at, failure))
}

/// Newest completed workflow run on the default branch.
pub fn latest_completed_run(runs: Value) -> Option<crate::mainline::CompletedRun> {
    runs["workflow_runs"]
        .as_array()?
        .iter()
        .filter(|run| run["status"] == "completed")
        .filter_map(|run| {
            Some(crate::mainline::CompletedRun {
                head_sha: run["head_sha"].as_str()?.to_string(),
                conclusion: run["conclusion"].as_str()?.to_string(),
                completed_at: run["updated_at"].as_str().and_then(parse_rfc3339)?,
                attempt: run["run_attempt"].as_u64().unwrap_or(1),
            })
        })
        .max_by_key(|run| run.completed_at)
}

/// Newest in-progress run, for suppressing a duplicate rerun while its attempt is running.
pub fn latest_in_progress_run(runs: &Value) -> Option<(String, u64)> {
    runs["workflow_runs"]
        .as_array()?
        .iter()
        .filter(|run| run["status"] == "in_progress")
        .filter_map(|run| {
            Some((
                run["head_sha"].as_str()?.to_string(),
                run["run_attempt"].as_u64().unwrap_or(1),
                run["updated_at"].as_str().and_then(parse_rfc3339)?,
            ))
        })
        .max_by_key(|run| run.2)
        .map(|(head, attempt, _)| (head, attempt))
}

/// How the current streak of failed scheduled runs began: when its first failed run finished and
/// the commit the last passing run ran on. Both are `None` when no passing run is in `runs`
/// (the streak is longer than the history read). Cancelled and unfinished runs say nothing.
pub fn scheduled_streak(runs: &Value) -> (Option<Time>, Option<String>) {
    let mut first_failed = None;
    for run in runs["workflow_runs"].as_array().into_iter().flatten() {
        if run["conclusion"] == "cancelled" || run["status"] != "completed" {
            continue;
        }
        match run["conclusion"].as_str() {
            Some("success" | "skipped" | "neutral") => {
                let green = run["head_sha"].as_str().map(str::to_string);
                return (first_failed, green);
            }
            _ => first_failed = run["updated_at"].as_str().and_then(parse_rfc3339),
        }
    }
    (None, None)
}

/// The recent commits of the default branch, oldest first, along the first parents only: the
/// commits of a branch that a merge commit brought in are not commits of the default branch.
/// A commit that came from a pull request (a squash `... (#12)` or a merge `Merge pull request
/// #12`) counts as via the queue.
pub fn main_commits(commits: &Value) -> Vec<MainCommit> {
    main_commits_with(commits, |subject| {
        subject.starts_with("Merge pull request #") || ends_with_pr_number(subject)
    })
}

/// Recently closed pull requests that the forge says were merged.
pub fn merged_pulls(pulls: &Value) -> Vec<MergedPull> {
    pulls
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|pull| {
            Some(MergedPull {
                number: pull["number"].as_u64()?,
                merge_commit: pull["merge_commit_sha"].as_str()?.to_string(),
                head_branch: pull["head"]["ref"].as_str()?.to_string(),
                merged_at: pull["merged_at"].as_str().and_then(parse_rfc3339)?,
            })
        })
        .collect()
}

/// [`main_commits`] with the forge's own idea of a commit that came from a pull request.
pub fn main_commits_with(commits: &Value, from_pull: fn(&str) -> bool) -> Vec<MainCommit> {
    let list: Vec<&Value> = commits.as_array().into_iter().flatten().collect();
    let by_sha = |sha: &str| list.iter().copied().find(|c| c["sha"] == sha);
    let mut out = Vec::new();
    let mut next = list.first().copied();
    while let Some(c) = next {
        let message = c["commit"]["message"].as_str().unwrap_or_default();
        let subject = message.lines().next().unwrap_or_default();
        if let (Some(sha), Some(at)) = (
            c["sha"].as_str(),
            c["commit"]["committer"]["date"]
                .as_str()
                .and_then(parse_rfc3339),
        ) {
            let authors = [
                &c["author"]["login"],
                &c["commit"]["author"]["name"],
                &c["commit"]["author"]["email"],
            ]
            .iter()
            .filter_map(|v| v.as_str())
            .filter(|a| !a.is_empty())
            .map(str::to_string)
            .collect();
            out.push(MainCommit {
                sha: sha.to_string(),
                at,
                subject: subject.to_string(),
                authors,
                via_queue: from_pull(subject),
                // Gitea's list has the files; GitHub's does not, they are read later if needed.
                touches_code: commit_files(c).map(|f| touches_code(&f)),
            });
        }
        next = c["parents"][0]["sha"].as_str().and_then(by_sha);
    }
    out.reverse();
    out
}
