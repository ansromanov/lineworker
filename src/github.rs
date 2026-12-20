//! GitHub: reads a repository through the REST API into the forge-neutral model.
//!
//! What it reads, per open pull request: the pull request (mergeability, auto-merge,
//! labels), the check runs and commit statuses of its head, the reviews, the comments (the
//! author's last sign of life and lineworker's own markers), and the time of the head
//! commit. Per repository: the required checks of the default branch (from its rules), the
//! latest scheduled run of the default branch and its recent commits.
//!
//! Limits of this first version: GitHub's merge queue is not read yet (a pull request with
//! auto-merge enabled counts as queued). For telling an infrastructure failure, a check run
//! gives its duration, whether it was cancelled and its title; the log of an Actions job is read
//! on request (`check_log`).

use std::time::Duration;

use serde_json::Value;

use crate::forge::{Forge, Snapshot};
use crate::mainline::{MainCommit, MainInput, touches_code};
use crate::markers;
use crate::model::{Check, CheckState, Failure, Mergeable, PullRequest, Queue, ReviewThread, Time};
use crate::time::parse_rfc3339;

const API: &str = "https://api.github.com";
const PAGE: usize = 100;

pub struct GitHub {
    pub(crate) api: String,
    pub(crate) token: Option<String>,
    /// The account of the token when `/user` cannot say (a GitHub App's installation token).
    login: Option<String>,
    /// The account named in the configuration, for a token that cannot read `/user`.
    account: Option<String>,
    agent: ureq::Agent,
}

impl GitHub {
    /// A client for `api` (normally `https://api.github.com`). Without a token only public
    /// repositories can be read, at 60 requests an hour.
    pub fn new(api: Option<&str>, token: Option<String>) -> GitHub {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build()
            .into();
        GitHub {
            api: api.unwrap_or(API).trim_end_matches('/').to_string(),
            token: token.filter(|t| !t.trim().is_empty()),
            login: None,
            account: None,
            agent,
        }
    }

    /// The slug of the GitHub App lineworker acts as (its bot login without `[bot]`), when it
    /// acts as one.
    pub(crate) fn app_slug(&self) -> Option<String> {
        let login = self.login.as_deref()?;
        Some(login.strip_suffix("[bot]").unwrap_or(login).to_string())
    }

    /// Names the account the token acts as, for a token that cannot read `/user`: lineworker
    /// trusts only the markers of its own account.
    pub fn with_login(mut self, login: String) -> GitHub {
        self.login = Some(login);
        self
    }

    /// The account named in the configuration (`[github] account`), used when the token cannot
    /// read `/user`.
    pub fn with_account(mut self, account: Option<String>) -> GitHub {
        self.account = account;
        self
    }

    pub(crate) fn get(&self, path: &str) -> Result<Value, String> {
        let body = self.get_text(path)?;
        serde_json::from_str(&body).map_err(|e| format!("GET {path}: {e}"))
    }

    /// Every review thread of a pull request (GraphQL, which needs a token).
    fn review_threads_of(&self, repo: &str, number: u64) -> Result<Vec<ReviewThread>, String> {
        if self.token.is_none() {
            return Err("reading review threads needs a token".into());
        }
        let (owner, name) = repo.split_once('/').unwrap_or_default();
        let mut threads = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let query = serde_json::json!({
                "query": REVIEW_THREADS,
                "variables": {"owner": owner, "name": name, "number": number, "after": after},
            });
            let answer = self.send("POST", &crate::github_write::graphql_url(&self.api), &query)?;
            if let Some(e) = crate::github_write::graphql_errors(&answer) {
                return Err(e);
            }
            threads.extend(review_threads(&answer));
            after = next_threads_page(&answer);
            if after.is_none() {
                return Ok(threads);
            }
        }
    }

    /// Every page of a list; `path` ends with `?` or a query string.
    pub(crate) fn get_all(&self, path: &str) -> Result<Vec<Value>, String> {
        let sep = if path.ends_with('?') { "" } else { "&" };
        let mut out = Vec::new();
        for page in 1.. {
            let items = self.get(&format!("{path}{sep}per_page={PAGE}&page={page}"))?;
            let items = items.as_array().cloned().unwrap_or_default();
            let last = items.len() < PAGE;
            out.extend(items);
            if last {
                break;
            }
        }
        Ok(out)
    }

    /// Sends `body` with `method` to `url` (a full URL); the answer as JSON (`null` when empty).
    pub(crate) fn send(&self, method: &str, url: &str, body: &Value) -> Result<Value, String> {
        let mut req = ureq::http::Request::builder()
            .method(method)
            .uri(url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .header("User-Agent", "lineworker")
            .header("Content-Type", "application/json");
        if let Some(t) = &self.token {
            req = req.header("Authorization", format!("Bearer {t}"));
        }
        let req = req
            .body(body.to_string())
            .map_err(|e| format!("{method} {url}: {e}"))?;
        let mut res = self
            .agent
            .run(req)
            .map_err(|e| format!("{method} {url}: {e}"))?;
        let status = res.status().as_u16();
        crate::metrics::request("github", status, crate::metrics::Conditional::None);
        crate::metrics::refused("github", method, url, status);
        let text = res.body_mut().read_to_string().unwrap_or_default();
        let answer = serde_json::from_str(&text).unwrap_or(Value::Null);
        if !(200..300).contains(&status) {
            let message = answer["message"].as_str().unwrap_or_default();
            return Err(format!("{method} {url}: HTTP {status} {message}")
                .trim()
                .to_string());
        }
        Ok(answer)
    }

    fn request(&self, path: &str) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
        let req = self
            .agent
            .get(format!("{}{path}", self.api))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .header("User-Agent", "lineworker");
        match &self.token {
            Some(t) => req.header("Authorization", format!("Bearer {t}")),
            None => req,
        }
    }

    fn get_text(&self, path: &str) -> Result<String, String> {
        let send = |etag: Option<&str>| -> Result<crate::cache::Reply, String> {
            let mut res = crate::retry::get("github", etag.is_some(), path, || {
                let mut req = self.request(path);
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
                let key = crate::cache::key(
                    self.login.as_deref(),
                    self.token.as_deref(),
                    &format!("{}{path}", self.api),
                );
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
        Ok(body)
    }
}

impl Forge for GitHub {
    fn snapshot(&self, repo: &str) -> Result<Snapshot, String> {
        let r = format!("/repos/{repo}");
        let info = self.get(&r)?;
        let default_branch = info["default_branch"]
            .as_str()
            .ok_or("the repository has no default branch")?
            .to_string();
        // Rules may not be readable (or not exist): then every check counts as required.
        let rules = self
            .get(&format!("{r}/rules/branches/{default_branch}"))
            .unwrap_or_default();
        let required = required_checks(&rules);
        let merge_queue = has_merge_queue(&rules);
        let threads_required = threads_must_be_resolved(&rules);
        let mut warnings = Vec::new();
        let commits = self.get(&format!("{r}/commits?sha={default_branch}&per_page=30"))?;
        let base_moved_at = commits[0]["commit"]["committer"]["date"]
            .as_str()
            .and_then(parse_rfc3339)
            .unwrap_or(0);
        let runs = self
            .get(&format!(
                "{r}/actions/runs?branch={default_branch}&event=schedule&per_page=20"
            ))
            .ok();
        let scheduled = runs.as_ref().and_then(scheduled_run);
        let (scheduled_streak_since, scheduled_green_sha) =
            runs.as_ref().map(scheduled_streak).unwrap_or_default();

        // lineworker's own account: only its markers are trusted.
        let me = markers::own_account(
            self.login.as_deref(),
            self.account.as_deref(),
            || {
                self.token
                    .as_ref()
                    .and_then(|_| self.get("/user").ok())
                    .and_then(|u| u["login"].as_str().map(str::to_string))
            },
            "[github] account",
        )
        .map_err(|e| format!("{repo}: {e}"))?;
        // The checks of the newest commit of the default branch, to report a red one.
        let head_checks = match commits[0]["sha"].as_str() {
            Some(sha) => {
                let runs = self.get(&format!("{r}/commits/{sha}/check-runs?per_page=100"));
                let statuses = self.get(&format!("{r}/commits/{sha}/status"));
                match (runs, statuses) {
                    (Ok(runs), Ok(statuses)) => checks(&runs, &statuses, &required),
                    (Err(e), _) | (_, Err(e)) => {
                        warnings.push(format!("checks of the newest commit not read: {e}"));
                        vec![]
                    }
                }
            }
            None => vec![],
        };
        let mut pulls = Vec::new();
        for item in self
            .get(&format!("{r}/pulls?state=open&per_page=100"))?
            .as_array()
            .cloned()
            .unwrap_or_default()
        {
            let Some(number) = item["number"].as_u64() else {
                continue;
            };
            let detail = self.get(&format!("{r}/pulls/{number}"))?;
            let head = detail["head"]["sha"].as_str().unwrap_or_default();
            let head_commit = self.get(&format!("{r}/commits/{head}"))?;
            let runs = self.get(&format!("{r}/commits/{head}/check-runs?per_page=100"))?;
            let statuses = self.get(&format!("{r}/commits/{head}/status"))?;
            // State kept in check runs (`state = "checks"`): read from the runs of this head.
            let records: Vec<(String, Time)> = match self.app_slug() {
                Some(slug) if crate::github_checks::enabled() => {
                    let ours = self.get(&format!(
                        "{r}/commits/{head}/check-runs?check_name={}&per_page=100",
                        crate::github_checks::NAME
                    ))?;
                    crate::github_checks::records(&ours, &slug)
                }
                _ => vec![],
            };
            // Every page: lineworker's markers may be anywhere in a long discussion.
            let reviews = Value::Array(self.get_all(&format!("{r}/pulls/{number}/reviews?"))?);
            let comments = Value::Array(self.get_all(&format!("{r}/issues/{number}/comments?"))?);
            // Threads only block where the rules require them resolved.
            let review_threads = if threads_required {
                self.review_threads_of(repo, number).unwrap_or_else(|e| {
                    warnings.push(format!("#{number}: review threads not read: {e}"));
                    vec![]
                })
            } else {
                vec![]
            };
            pulls.push(pull_request(PullData {
                review_threads,
                me: Some(me.as_str()),
                merge_queue,
                detail: &detail,
                head_commit: &head_commit,
                checks: checks(&runs, &statuses, &required),
                reviews: &reviews,
                comments: &comments,
                records: &records,
                base_moved_at,
            }));
        }

        Ok(Snapshot {
            repo: repo.to_string(),
            default_branch,
            // GitHub refuses auto-merge on a pull request that is ready to merge (unless a merge
            // queue takes it), so enabling it never merges at once; it needs auto-merge allowed.
            can_queue: info["allow_auto_merge"] == true,
            warnings,
            pulls,
            main: MainInput {
                head_checks,
                runs: vec![],
                scheduled,
                scheduled_streak_since,
                scheduled_green_sha,
                commits: main_commits(&commits),
                red_issue_closed_at: None,
            },
        })
    }

    fn commit_files(&self, repo: &str, sha: &str) -> Option<Vec<String>> {
        commit_files(&self.get(&format!("/repos/{repo}/commits/{sha}")).ok()?)
    }

    fn check_log(&self, repo: &str, check: &Check) -> Option<String> {
        let id = check.log_ref.as_deref()?;
        let path = format!("/repos/{repo}/actions/jobs/{id}/logs");
        let mut res = self.request(&path).call().ok()?;
        crate::metrics::request(
            "github",
            res.status().as_u16(),
            crate::metrics::Conditional::None,
        );
        crate::metrics::refused("github", "GET", &path, res.status().as_u16());
        if !res.status().is_success() {
            return None;
        }
        let tail = read_tail(res.body_mut().as_reader(), LOG_TAIL).ok()?;
        Some(String::from_utf8_lossy(&tail).into_owned())
    }
}

/// The required checks of a branch, from `GET /repos/{repo}/rules/branches/{branch}`.
pub fn required_checks(rules: &Value) -> Vec<String> {
    rules
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["type"] == "required_status_checks")
        .flat_map(|r| {
            r["parameters"]["required_status_checks"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter_map(|c| c["context"].as_str().map(str::to_string))
        .collect()
}

/// Whether the rules of a branch put pull requests through GitHub's merge queue.
pub fn has_merge_queue(rules: &Value) -> bool {
    rules
        .as_array()
        .into_iter()
        .flatten()
        .any(|r| r["type"] == "merge_queue")
}

/// The checks of a head: its check runs and its commit statuses, and a pending check for every
/// required one that has not reported yet. With no required checks known, every check counts
/// as required.
pub fn checks(runs: &Value, statuses: &Value, required: &[String]) -> Vec<Check> {
    let is_required = |name: &str| required.is_empty() || required.iter().any(|r| r == name);
    let mut out: Vec<Check> = runs["check_runs"]
        .as_array()
        .into_iter()
        .flatten()
        // lineworker's own record is not a check of the change.
        .filter(|run| {
            !(run["name"] == crate::github_checks::NAME && run["app"]["slug"] != "github-actions")
        })
        .map(|run| {
            let name = run["name"].as_str().unwrap_or_default().to_string();
            let state = match (run["status"].as_str(), run["conclusion"].as_str()) {
                (Some("completed"), Some("success" | "neutral")) => CheckState::Success,
                (Some("completed"), Some("skipped")) => CheckState::Skipped,
                (Some("completed"), Some(_)) => CheckState::Failure,
                _ => CheckState::Pending,
            };
            let at = |key: &str| run[key].as_str().and_then(parse_rfc3339);
            Check {
                required: is_required(&name),
                name,
                state,
                completed_at: at("completed_at"),
                duration: at("started_at")
                    .zip(at("completed_at"))
                    .map(|(start, end)| end - start),
                cancelled: run["conclusion"] == "cancelled",
                summary: run["output"]["title"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                // The check run of an Actions job has the job's id, which reads its log.
                log_ref: (run["app"]["slug"] == "github-actions")
                    .then(|| run["id"].as_u64().map(|id| id.to_string()))
                    .flatten(),
                infrastructure: false,
            }
        })
        .collect();
    for status in statuses["statuses"].as_array().into_iter().flatten() {
        let name = status["context"].as_str().unwrap_or_default().to_string();
        let state = match status["state"].as_str() {
            Some("success") => CheckState::Success,
            Some("failure" | "error") => CheckState::Failure,
            _ => CheckState::Pending,
        };
        let done = state != CheckState::Pending;
        out.push(Check {
            required: is_required(&name),
            name,
            state,
            completed_at: done
                .then(|| status["updated_at"].as_str().and_then(parse_rfc3339))
                .flatten(),
            summary: status["description"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            ..Check::default()
        });
    }
    // A required check that has not reported yet is still to come, not missing.
    for name in required {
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

/// Whether a reviewer's latest review asks for changes.
pub fn changes_requested(reviews: &Value) -> bool {
    let mut latest: Vec<(&str, &str)> = Vec::new();
    for review in reviews.as_array().into_iter().flatten() {
        let (Some(user), Some(state)) =
            (review["user"]["login"].as_str(), review["state"].as_str())
        else {
            continue;
        };
        // Comments do not change a reviewer's verdict.
        if !matches!(state, "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED") {
            continue;
        }
        match latest.iter_mut().find(|(u, _)| *u == user) {
            Some(entry) => entry.1 = state,
            None => latest.push((user, state)),
        }
    }
    latest.iter().any(|(_, s)| *s == "CHANGES_REQUESTED")
}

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

/// How much of the end of a log is searched for an infrastructure failure.
const LOG_TAIL: usize = 64 * 1024;

/// The last `n` bytes of what `reader` gives, without holding more than about twice that.
pub fn read_tail(mut reader: impl std::io::Read, n: usize) -> std::io::Result<Vec<u8>> {
    let mut tail = Vec::with_capacity(2 * n);
    let mut chunk = [0u8; 8192];
    loop {
        let read = reader.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        tail.extend_from_slice(&chunk[..read]);
        if tail.len() > 2 * n {
            tail.drain(..tail.len() - n);
        }
    }
    if tail.len() > n {
        tail.drain(..tail.len() - n);
    }
    Ok(tail)
}

/// GitHub lists at most this many files of a commit; a longer list is cut.
const MAX_FILES: usize = 300;

/// The paths a commit changed, from its detail (`files[].filename`); `None` when the answer
/// does not list them or may have cut the list.
pub fn commit_files(detail: &Value) -> Option<Vec<String>> {
    let files = detail["files"].as_array()?;
    if files.len() >= MAX_FILES {
        return None;
    }
    Some(
        files
            .iter()
            .filter_map(|f| f["filename"].as_str().map(str::to_string))
            .collect(),
    )
}

/// The author's own comments (when, body), lineworker's markers left out; `comments` are
/// `(author, body, created_at)`.
pub fn author_comments(comments: &[(&str, &str, Time)], author: &str) -> Vec<(Time, String)> {
    comments
        .iter()
        .filter(|(user, body, _)| *user == author && !markers::is_marked(body))
        .map(|(_, body, at)| (*at, body.to_string()))
        .collect()
}

/// The review threads of a pull request, from the GraphQL answer of [`REVIEW_THREADS`].
pub fn review_threads(answer: &Value) -> Vec<ReviewThread> {
    answer["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| ReviewThread {
            id: t["id"].as_str().unwrap_or_default().to_string(),
            path: t["path"].as_str().unwrap_or_default().to_string(),
            line: t["line"].as_u64(),
            body: t["comments"]["nodes"][0]["body"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            author: t["comments"]["nodes"][0]["author"]["login"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            resolved: t["isResolved"].as_bool().unwrap_or(false),
            created_at: t["comments"]["nodes"][0]["createdAt"]
                .as_str()
                .and_then(parse_rfc3339),
        })
        .collect()
}

/// The cursor of the next page of review threads, if there is one.
pub fn next_threads_page(answer: &Value) -> Option<String> {
    let info = &answer["data"]["repository"]["pullRequest"]["reviewThreads"]["pageInfo"];
    (info["hasNextPage"] == true)
        .then(|| info["endCursor"].as_str().map(str::to_string))
        .flatten()
}

/// Whether the rules of a branch require review threads to be resolved before a merge.
pub fn threads_must_be_resolved(rules: &Value) -> bool {
    rules.as_array().into_iter().flatten().any(|r| {
        r["type"] == "pull_request" && r["parameters"]["required_review_thread_resolution"] == true
    })
}

/// The GraphQL query of a page of review threads of a pull request: who opened each and when.
pub const REVIEW_THREADS: &str = "query($owner: String!, $name: String!, $number: Int!, $after: String) { \
    repository(owner: $owner, name: $name) { pullRequest(number: $number) { \
    reviewThreads(first: 100, after: $after) { pageInfo { hasNextPage endCursor } \
    nodes { id isResolved path line comments(first: 1) { nodes { author { login } createdAt body } } } } } } }";

pub(crate) fn ends_with_pr_number(subject: &str) -> bool {
    subject
        .trim_end()
        .strip_suffix(')')
        .and_then(|s| s.rsplit_once("(#"))
        .is_some_and(|(_, n)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// What one pull request is made of.
pub struct PullData<'a> {
    /// From GraphQL `reviewThreads` (see [`review_threads`]); empty without a token.
    pub review_threads: Vec<ReviewThread>,
    /// The account of the token, whose markers are trusted (see [`markers::trusted`]).
    pub me: Option<&'a str>,
    /// The default branch has a merge queue.
    pub merge_queue: bool,
    pub detail: &'a Value,
    pub head_commit: &'a Value,
    pub checks: Vec<Check>,
    pub reviews: &'a Value,
    pub comments: &'a Value,
    /// Records kept in check runs, read like marked comments.
    pub records: &'a [(String, Time)],
    pub base_moved_at: Time,
}

pub fn pull_request(d: PullData<'_>) -> PullRequest {
    let pr = d.detail;
    let author = pr["user"]["login"].as_str().unwrap_or_default().to_string();
    let head_pushed_at = d.head_commit["commit"]["committer"]["date"]
        .as_str()
        .and_then(parse_rfc3339)
        .unwrap_or(0);
    let mergeable = match (pr["mergeable"].as_bool(), pr["mergeable_state"].as_str()) {
        (Some(false), _) | (_, Some("dirty")) => Mergeable::Conflict,
        (Some(true), _) => Mergeable::Clean,
        _ => Mergeable::Unknown,
    };
    let queue = if pr["auto_merge"].is_object() {
        Queue::Queued {
            since: head_pushed_at,
        }
    } else {
        Queue::NotQueued
    };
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
    // A review's body can hold lineworker's marker (the review step), read like a comment.
    let review_bodies: Vec<(&str, &str, Time)> = d
        .reviews
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            Some((
                r["user"]["login"].as_str().unwrap_or_default(),
                r["body"].as_str().unwrap_or_default(),
                r["submitted_at"].as_str().and_then(parse_rfc3339)?,
            ))
        })
        .collect();
    let last_author_comment_at = comments
        .iter()
        .filter(|(user, body, _)| *user == author && !markers::is_marked(body))
        .map(|(_, _, at)| *at)
        .max();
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
        head_pushed_at,
        base_moved_at: d.base_moved_at,
        mergeable,
        // Without a merge queue GitHub would merge a clean pull request at once, and refuses
        // auto-merge for it.
        merge_ready: !d.merge_queue
            && matches!(
                pr["mergeable_state"].as_str(),
                Some("clean" | "unstable" | "has_hooks")
            ),
        checks: d.checks,
        queue,
        last_author_comment_at,
        author_comments: author_comments(&comments, &author),
        review_threads: d.review_threads,
        author_session: None,
        history: markers::history(
            markers::trusted(&comments, d.me)
                .chain(markers::trusted(&review_bodies, d.me))
                .chain(d.records.iter().map(|(b, at)| (b.as_str(), *at))),
        ),
        author,
    }
}

#[cfg(test)]
#[path = "github_test.rs"]
mod tests;
