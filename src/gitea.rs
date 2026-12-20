//! Gitea: reads a repository through the API of Gitea 1.2x into the forge-neutral model.
//!
//! Per open pull request: the pull request (mergeability, labels, head), the combined commit
//! status of its head, the reviews, the comments (the author's last sign of life and
//! lineworker's own markers) and the time of the head commit. Per repository: the required
//! checks of the default branch (from its protection) and its recent commits.
//!
//! The merge queue is `gitea-mq`, read only for a repository configured with
//! `merge_queue = "gitea-mq"` (elsewhere its statuses are ordinary checks): a pull request is
//! queued while its `gitea-mq` status is pending or a merge is scheduled, and removed when the queue says so in a comment. Limits
//! of this version: an infrastructure failure is told from the status description only
//! ("Failing after 1s", "Has been cancelled"), logs are not read; reading the protection needs
//! admin rights, without them every check counts as required.

use std::time::Duration;

use serde_json::Value;

use crate::forge::{Forge, Snapshot};
use crate::github::{commit_files, main_commits_with};
use crate::mainline::MainInput;
use crate::markers;
use crate::model::{
    Check, CheckState, Failure, Mergeable, PullRequest, Queue, RemovalReason, Time,
};
use crate::time::parse_rfc3339;

const PAGE: usize = 50;

pub struct Gitea {
    pub(crate) api: String,
    pub(crate) token: Option<String>,
    /// The account named in the configuration, for a token that cannot read `/user`.
    account: Option<String>,
    /// The repository is configured with `merge_queue = "gitea-mq"`: only then are its statuses
    /// and comments read as a queue; otherwise they are ordinary checks and comments.
    gitea_mq: bool,
    agent: ureq::Agent,
}

impl Gitea {
    /// A client for the Gitea at `url` (for example `https://gitea.example.com`).
    pub fn new(url: &str, token: Option<String>) -> Gitea {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build()
            .into();
        Gitea {
            api: format!("{}/api/v1", url.trim_end_matches('/')),
            token: token.filter(|t| !t.trim().is_empty()),
            account: None,
            gitea_mq: false,
            agent,
        }
    }

    /// The account named in the configuration (`[gitea] account`), used when the token cannot
    /// read `/user`.
    pub fn with_account(mut self, account: Option<String>) -> Gitea {
        self.account = account;
        self
    }

    /// Whether the repository read through this client queues through `gitea-mq`
    /// (`merge_queue = "gitea-mq"`).
    pub fn with_gitea_mq(mut self, on: bool) -> Gitea {
        self.gitea_mq = on;
        self
    }

    pub(crate) fn get(&self, path: &str) -> Result<Value, String> {
        let send = |etag: Option<&str>| -> Result<crate::cache::Reply, String> {
            let mut res = crate::retry::get("gitea", etag.is_some(), path, || {
                let mut req = self
                    .agent
                    .get(format!("{}{path}", self.api))
                    .header("Accept", "application/json")
                    .header("User-Agent", "lineworker");
                if let Some(t) = &self.token {
                    req = req.header("Authorization", format!("token {t}"));
                }
                if let Some(e) = etag {
                    req = req.header("If-None-Match", e);
                }
                req.call()
            })?;
            let status = res.status().as_u16();
            Ok(crate::cache::Reply {
                status,
                etag: crate::cache::etag_of(&res),
                body: res.body_mut().read_to_string().unwrap_or_default(),
            })
        };
        let reply = match crate::cache::global() {
            Some(cache) => {
                let key =
                    crate::cache::key(None, self.token.as_deref(), &format!("{}{path}", self.api));
                crate::cache::cached_get(cache, &key, send)?
            }
            None => send(None)?,
        };
        let (status, body) = (reply.status, reply.body);
        if !(200..300).contains(&status) {
            let message = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| v["message"].as_str().map(str::to_string))
                .unwrap_or_default();
            return Err(format!("GET {path}: HTTP {status} {message}")
                .trim()
                .to_string());
        }
        serde_json::from_str(&body).map_err(|e| format!("GET {path}: {e}"))
    }

    /// Posts `body` to `path` (under `/api/v1`); the answer as JSON (`null` when empty).
    pub(crate) fn post(&self, path: &str, body: &Value) -> Result<Value, String> {
        let mut req = self
            .agent
            .post(format!("{}{path}", self.api))
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .header("User-Agent", "lineworker");
        if let Some(t) = &self.token {
            req = req.header("Authorization", format!("token {t}"));
        }
        let mut res = req
            .send(body.to_string())
            .map_err(|e| format!("POST {path}: {e}"))?;
        let status = res.status().as_u16();
        crate::metrics::request("gitea", status, crate::metrics::Conditional::None);
        crate::metrics::refused("gitea", "POST", path, status);
        let text = res.body_mut().read_to_string().unwrap_or_default();
        let answer = serde_json::from_str(&text).unwrap_or(Value::Null);
        if !(200..300).contains(&status) {
            let message = answer["message"].as_str().unwrap_or_default();
            return Err(format!("POST {path}: HTTP {status} {message}")
                .trim()
                .to_string());
        }
        Ok(answer)
    }

    /// Sends `DELETE` to `path` (under `/api/v1`).
    pub(crate) fn delete(&self, path: &str) -> Result<(), String> {
        let mut req = self
            .agent
            .delete(format!("{}{path}", self.api))
            .header("User-Agent", "lineworker");
        if let Some(t) = &self.token {
            req = req.header("Authorization", format!("token {t}"));
        }
        let res = req.call().map_err(|e| format!("DELETE {path}: {e}"))?;
        let status = res.status().as_u16();
        crate::metrics::request("gitea", status, crate::metrics::Conditional::None);
        if !(200..300).contains(&status) {
            return Err(format!("DELETE {path}: HTTP {status}"));
        }
        Ok(())
    }

    /// Every page of a list; `path` already has a query string.
    pub(crate) fn get_all(&self, path: &str) -> Result<Vec<Value>, String> {
        let mut out = Vec::new();
        for page in 1.. {
            let items = self.get(&format!("{path}&limit={PAGE}&page={page}"))?;
            let items = items.as_array().cloned().unwrap_or_default();
            let last = items.len() < PAGE;
            out.extend(items);
            if last {
                break;
            }
        }
        Ok(out)
    }
}

impl Forge for Gitea {
    fn snapshot(&self, repo: &str) -> Result<Snapshot, String> {
        let r = format!("/repos/{repo}");
        let default_branch = self.get(&r)?["default_branch"]
            .as_str()
            .ok_or("the repository has no default branch")?
            .to_string();
        let required = self
            .get(&format!("{r}/branch_protections/{default_branch}"))
            .map(|v| required_checks(&v))
            .unwrap_or_default();
        let commits = self.get(&format!("{r}/commits?sha={default_branch}&limit=30"))?;
        let base_moved_at = commit_time(&commits[0]);

        // lineworker's own account: only its markers are trusted.
        let me = markers::own_account(
            None,
            self.account.as_deref(),
            || {
                self.token
                    .as_ref()
                    .and_then(|_| self.get("/user").ok())
                    .and_then(|u| u["login"].as_str().map(str::to_string))
            },
            "[gitea] account",
        )
        .map_err(|e| format!("{repo}: {e}"))?;
        // The checks of the newest commit of the default branch, to report a red one.
        let head_checks = commits[0]["sha"]
            .as_str()
            .and_then(|sha| self.get(&format!("{r}/commits/{sha}/status")).ok())
            .map(|status| checks(&status, &required))
            .unwrap_or_default();
        let mut pulls = Vec::new();
        for detail in self.get_all(&format!("{r}/pulls?state=open"))? {
            let Some(number) = detail["number"].as_u64() else {
                continue;
            };
            let head = detail["head"]["sha"].as_str().unwrap_or_default();
            let head_commit = self.get(&format!("{r}/git/commits/{head}"))?;
            let status = self.get(&format!("{r}/commits/{head}/status"))?;
            let reviews = self.get_all(&format!("{r}/pulls/{number}/reviews?"))?;
            let comments = Value::Array(self.get_all(&format!("{r}/issues/{number}/comments?"))?);
            let timeline = Value::Array(self.get_all(&format!("{r}/issues/{number}/timeline?"))?);
            let head_at = commit_time(&head_commit);
            pulls.push(pull_request(PullData {
                me: Some(me.as_str()),
                detail: &detail,
                head_commit: &head_commit,
                queue: queue_state(&status, &comments, &timeline, head, head_at, self.gitea_mq),
                checks: checks(&status, &required),
                reviews: &Value::Array(reviews),
                comments: &comments,
                base_moved_at,
                gitea_mq: self.gitea_mq,
            }));
        }
        Ok(Snapshot {
            repo: repo.to_string(),
            default_branch,
            can_queue: self.gitea_mq && queue_guarded(&required),
            warnings: vec![],
            pulls,
            main: MainInput {
                head_checks,
                runs: vec![],
                scheduled: None,
                scheduled_streak_since: None,
                scheduled_green_sha: None,
                merged_pulls: vec![],
                latest_ci: None,
                in_progress_ci: None,
                // The list has the files of each commit, so code is told from documentation.
                commits: main_commits_with(&commits, merged_from_pull),
                red_issue_closed_at: None,
            },
        })
    }

    fn commit_files(&self, repo: &str, sha: &str) -> Option<Vec<String>> {
        commit_files(&self.get(&format!("/repos/{repo}/git/commits/{sha}")).ok()?)
    }
}

fn commit_time(commit: &Value) -> Time {
    commit["commit"]["committer"]["date"]
        .as_str()
        .and_then(parse_rfc3339)
        .unwrap_or(0)
}

/// The required checks of the default branch, from `GET /repos/{repo}/branch_protections/{branch}`.
pub fn required_checks(rule: &Value) -> Vec<String> {
    if rule["enable_status_check"] != true {
        return vec![];
    }
    rule["status_check_contexts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c.as_str().map(str::to_string))
        .collect()
}

/// The checks of a head from its combined status, and a pending check for every required one
/// that has not reported yet. With no required checks known, every check counts as required.
pub fn checks(combined: &Value, required: &[String]) -> Vec<Check> {
    // The queue's own statuses report on the queue, not on the pull request.
    let is_required = |name: &str| {
        !is_queue_status(name) && (required.is_empty() || required.iter().any(|r| r == name))
    };
    let mut out: Vec<Check> = combined["statuses"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            let name = s["context"].as_str().unwrap_or_default().to_string();
            let state = match s["status"].as_str().or(s["state"].as_str()) {
                Some("success") => CheckState::Success,
                Some("failure" | "error") => CheckState::Failure,
                _ => CheckState::Pending,
            };
            let summary = s["description"].as_str().unwrap_or_default().to_string();
            Check {
                required: is_required(&name),
                name,
                state,
                completed_at: (state != CheckState::Pending)
                    .then(|| s["updated_at"].as_str().and_then(parse_rfc3339))
                    .flatten(),
                // Gitea Actions writes "Failing after 1s", "Successful in 1m2s", "Has been cancelled".
                duration: ["Failing after ", "Successful in "]
                    .iter()
                    .find_map(|p| summary.strip_prefix(p))
                    .and_then(go_duration),
                cancelled: summary == "Has been cancelled",
                summary,
                ..Check::default()
            }
        })
        .collect();
    for name in required.iter().filter(|n| !is_queue_status(n)) {
        if !out.iter().any(|c| &c.name == name) {
            out.push(Check {
                name: name.clone(),
                required: true,
                ..Check::default()
            });
        }
    }
    out
}

fn is_queue_status(name: &str) -> bool {
    name == "gitea-mq" || name.starts_with("gitea-mq/")
}

/// Whether scheduling a merge waits for `gitea-mq`: its check is required by the protection of
/// the default branch. Otherwise Gitea would merge a green pull request at once.
pub fn queue_guarded(required: &[String]) -> bool {
    required.iter().any(|r| is_queue_status(r))
}

/// A duration as Gitea writes it (`1h2m3s`, `1.5s`), in whole seconds.
pub fn go_duration(text: &str) -> Option<Time> {
    let mut total = 0.0;
    let mut number = String::new();
    for ch in text.trim().chars() {
        if ch.is_ascii_digit() || ch == '.' {
            number.push(ch);
            continue;
        }
        let unit = match ch {
            'h' => 3600.0,
            'm' => 60.0,
            's' => 1.0,
            _ => return None,
        };
        total += number.parse::<f64>().ok()? * unit;
        number.clear();
    }
    (number.is_empty() && !text.trim().is_empty()).then_some(total as Time)
}

/// Whether a reviewer's latest review that is not dismissed asks for changes.
fn changes_requested(reviews: &Value) -> bool {
    let mut latest: Vec<(&str, bool)> = Vec::new();
    for review in reviews.as_array().into_iter().flatten() {
        let (Some(user), Some(state)) =
            (review["user"]["login"].as_str(), review["state"].as_str())
        else {
            continue;
        };
        // Comments and pending reviews do not change a reviewer's verdict.
        if !matches!(state, "APPROVED" | "REQUEST_CHANGES") {
            continue;
        }
        let asks = state == "REQUEST_CHANGES" && review["dismissed"] != true;
        match latest.iter_mut().find(|(u, _)| *u == user) {
            Some(entry) => entry.1 = asks,
            None => latest.push((user, asks)),
        }
    }
    latest.iter().any(|(_, asks)| *asks)
}

/// Where the pull request is with respect to `gitea-mq`. `statuses` is the combined status of
/// the head, `comments` the comments and `timeline` the timeline of the pull request. Without
/// `gitea_mq` (the repository is not configured with it) the queue's status and its removal
/// comments are not read; a scheduled merge is Gitea's own and counts either way.
pub fn queue_state(
    statuses: &Value,
    comments: &Value,
    timeline: &Value,
    head: &str,
    head_pushed_at: Time,
    gitea_mq: bool,
) -> Queue {
    let all = || statuses["statuses"].as_array().into_iter().flatten();
    let state = |s: &Value| {
        s["status"]
            .as_str()
            .or(s["state"].as_str())
            .map(str::to_string)
    };
    let at = |v: &Value, key: &str| v[key].as_str().and_then(parse_rfc3339).unwrap_or(0);
    if gitea_mq
        && let Some(s) =
            all().find(|s| s["context"] == "gitea-mq" && state(s).as_deref() == Some("pending"))
    {
        return Queue::Queued {
            since: at(s, "updated_at"),
        };
    }
    let scheduling = |e: &&Value| {
        matches!(
            e["type"].as_str(),
            Some("pull_scheduled_merge" | "pull_cancel_scheduled_merge")
        )
    };
    if let Some(e) = timeline.as_array().into_iter().flatten().rfind(scheduling)
        && e["type"] == "pull_scheduled_merge"
    {
        return Queue::Queued {
            since: at(e, "created_at"),
        };
    }
    let removal = comments
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| {
            c["body"]
                .as_str()
                .is_some_and(|b| b.to_lowercase().contains("removed from merge queue"))
        })
        .max_by_key(|c| at(c, "created_at"))
        .filter(|c| at(c, "created_at") >= head_pushed_at);
    let Some(c) = removal.filter(|_| gitea_mq) else {
        return Queue::NotQueued;
    };
    let text = c["body"].as_str().unwrap_or_default().to_lowercase();
    let reason = if text.contains("check failed") {
        RemovalReason::FailedCheck
    } else if text.contains("conflict") {
        RemovalReason::Conflict
    } else if text.contains("new commits") {
        RemovalReason::NewCommits
    } else {
        RemovalReason::Other
    };
    // The cause is the failed job behind the queue's check, not the aggregate that sums it up.
    let failed: Vec<&Value> = all()
        .filter(|s| {
            s["context"]
                .as_str()
                .is_some_and(|c| c.starts_with("gitea-mq/"))
                && matches!(state(s).as_deref(), Some("failure" | "error"))
        })
        .collect();
    let aggregate = |s: &&&Value| {
        s["context"]
            .as_str()
            .is_some_and(|c| c.contains("/ check (") || c.contains("/ gate ("))
    };
    let cause = failed.iter().find(|s| !aggregate(s)).or(failed.first());
    Queue::Removed {
        at: at(c, "created_at"),
        head: head.to_string(),
        reason,
        failure: cause.map(|s| Failure {
            job: s["context"].as_str().unwrap_or_default().to_string(),
            first_error: s["description"].as_str().unwrap_or_default().to_string(),
        }),
    }
}

/// A commit that came from a pull request: Gitea's merge commit
/// `Merge pull request 'title' (#12) from branch into main`, or a squash `title (#12)`.
pub fn merged_from_pull(subject: &str) -> bool {
    (subject.starts_with("Merge pull request ") && subject.contains(" (#"))
        || crate::github::ends_with_pr_number(subject)
}

/// What one pull request is made of.
pub struct PullData<'a> {
    /// The account of the token, whose markers are trusted (see [`markers::trusted`]).
    pub me: Option<&'a str>,
    pub detail: &'a Value,
    pub head_commit: &'a Value,
    pub checks: Vec<Check>,
    pub reviews: &'a Value,
    pub comments: &'a Value,
    pub queue: Queue,
    pub base_moved_at: Time,
    /// The repository queues through `gitea-mq` (see [`Gitea::with_gitea_mq`]).
    pub gitea_mq: bool,
}

pub fn pull_request(d: PullData<'_>) -> PullRequest {
    let pr = d.detail;
    let author = pr["user"]["login"].as_str().unwrap_or_default().to_string();
    let comments: Vec<(&str, &str, Time)> = d
        .comments
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            Some((
                c["user"]["login"].as_str().unwrap_or_default(),
                c["body"].as_str().unwrap_or_default(),
                c["created_at"].as_str().and_then(parse_rfc3339)?,
            ))
        })
        .collect();
    PullRequest {
        number: pr["number"].as_u64().unwrap_or_default(),
        url: pr["html_url"].as_str().unwrap_or_default().to_string(),
        title: pr["title"].as_str().unwrap_or_default().to_string(),
        draft: pr["draft"].as_bool().unwrap_or(false),
        labels: pr["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l["name"].as_str().map(str::to_string))
            .collect(),
        changes_requested: changes_requested(d.reviews),
        head: pr["head"]["sha"].as_str().unwrap_or_default().to_string(),
        head_branch: pr["head"]["ref"].as_str().unwrap_or_default().to_string(),
        base_branch: pr["base"]["ref"].as_str().unwrap_or_default().to_string(),
        head_repo: pr["head"]["repo"]["full_name"].as_str().map(str::to_string),
        head_pushed_at: commit_time(d.head_commit),
        base_moved_at: d.base_moved_at,
        mergeable: match pr["mergeable"].as_bool() {
            Some(true) => Mergeable::Clean,
            Some(false) => Mergeable::Conflict,
            None => Mergeable::Unknown,
        },
        // A scheduled merge waits for `gitea-mq` (see `queue_guarded`), unless the queue
        // already passed this head: then Gitea would merge at once.
        merge_ready: d.gitea_mq
            && d.checks
                .iter()
                .any(|c| is_queue_status(&c.name) && c.state == CheckState::Success),
        checks: d.checks,
        queue: d.queue,
        last_author_comment_at: comments
            .iter()
            .filter(|(user, body, _)| *user == author && !markers::is_marked(body))
            .map(|(_, _, at)| *at)
            .max(),
        author_comments: crate::github::author_comments(&comments, &author),
        review_threads: vec![],
        author_session: None,
        history: markers::history(markers::trusted(&comments, d.me)),
        author,
    }
}

#[cfg(test)]
#[path = "gitea_test.rs"]
mod tests;
