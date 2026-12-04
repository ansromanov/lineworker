//! Gitea: reads a repository through the API of Gitea 1.2x into the forge-neutral model.
//!
//! Per open pull request: the pull request (mergeability, labels, head), the combined commit
//! status of its head, the reviews, the comments (the author's last sign of life and
//! lineworker's own markers) and the time of the head commit. Per repository: the required
//! checks of the default branch (from its protection) and its recent commits.
//!
//! The merge queue is `gitea-mq`: a pull request is queued while its `gitea-mq` status is
//! pending or a merge is scheduled, and removed when the queue says so in a comment. Limits
//! of this version: no check is recognized as an infrastructure failure; reading the protection
//! needs admin rights, without them every check counts as required.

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
    api: String,
    token: Option<String>,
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
            agent,
        }
    }

    fn get(&self, path: &str) -> Result<Value, String> {
        let mut req = self
            .agent
            .get(format!("{}{path}", self.api))
            .header("Accept", "application/json")
            .header("User-Agent", "lineworker");
        if let Some(t) = &self.token {
            req = req.header("Authorization", format!("token {t}"));
        }
        let mut res = req.call().map_err(|e| format!("GET {path}: {e}"))?;
        let status = res.status().as_u16();
        let body = res.body_mut().read_to_string().unwrap_or_default();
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

    /// Every page of a list; `path` already has a query string.
    fn get_all(&self, path: &str) -> Result<Vec<Value>, String> {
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
                detail: &detail,
                head_commit: &head_commit,
                queue: queue_state(&status, &comments, &timeline, head, head_at),
                checks: checks(&status, &required),
                reviews: &Value::Array(reviews),
                comments: &comments,
                base_moved_at,
            }));
        }
        Ok(Snapshot {
            repo: repo.to_string(),
            default_branch,
            pulls,
            main: MainInput {
                runs: vec![],
                scheduled: None,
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
    let is_required = |name: &str| required.is_empty() || required.iter().any(|r| r == name);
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
            Check {
                required: is_required(&name),
                name,
                state,
                completed_at: (state != CheckState::Pending)
                    .then(|| s["updated_at"].as_str().and_then(parse_rfc3339))
                    .flatten(),
                infrastructure: false,
            }
        })
        .collect();
    for name in required {
        if !out.iter().any(|c| &c.name == name) {
            out.push(Check {
                name: name.clone(),
                required: true,
                state: CheckState::Pending,
                completed_at: None,
                infrastructure: false,
            });
        }
    }
    out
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
/// the head, `comments` the comments and `timeline` the timeline of the pull request.
pub fn queue_state(
    statuses: &Value,
    comments: &Value,
    timeline: &Value,
    head: &str,
    head_pushed_at: Time,
) -> Queue {
    let all = || statuses["statuses"].as_array().into_iter().flatten();
    let state = |s: &Value| {
        s["status"]
            .as_str()
            .or(s["state"].as_str())
            .map(str::to_string)
    };
    let at = |v: &Value, key: &str| v[key].as_str().and_then(parse_rfc3339).unwrap_or(0);
    if let Some(s) =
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
    let Some(c) = removal else {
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
    pub detail: &'a Value,
    pub head_commit: &'a Value,
    pub checks: Vec<Check>,
    pub reviews: &'a Value,
    pub comments: &'a Value,
    pub queue: Queue,
    pub base_moved_at: Time,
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
        head_repo: pr["head"]["repo"]["full_name"].as_str().map(str::to_string),
        head_pushed_at: commit_time(d.head_commit),
        base_moved_at: d.base_moved_at,
        mergeable: match pr["mergeable"].as_bool() {
            Some(true) => Mergeable::Clean,
            Some(false) => Mergeable::Conflict,
            None => Mergeable::Unknown,
        },
        checks: d.checks,
        queue: d.queue,
        last_author_comment_at: comments
            .iter()
            .filter(|(user, body, _)| *user == author && !markers::is_marked(body))
            .map(|(_, _, at)| *at)
            .max(),
        author_session_active: false,
        history: markers::history(comments.iter().map(|(_, body, at)| (*body, *at))),
        author,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::model::{CheckState, Failure, Mergeable, Queue, RemovalReason};
    use crate::time::parse_rfc3339;

    // Trimmed from the answers of Gitea 1.22 (`/pulls`, `/git/commits/{sha}`, `/comments`).
    fn detail() -> serde_json::Value {
        json!({
            "number": 12, "title": "fix: x", "draft": false, "mergeable": false,
            "user": {"login": "agent"}, "labels": [{"name": "bug"}],
            "head": {"sha": "abc", "ref": "fix/x", "repo": {"full_name": "someone/fork"}},
            "base": {"ref": "main", "repo": {"full_name": "acme/shop"}}
        })
    }

    #[test]
    fn a_pull_request_is_read_with_its_history() {
        let head_commit = json!({"commit": {"committer": {"date": "2026-11-19T05:00:00+00:00"}}});
        let comments = json!([
            {"user": {"login": "agent"}, "body": "rebased", "created_at": "2026-11-19T05:10:00Z"},
            {"user": {"login": "agent"}, "body": "<!-- lineworker: notified -->\nconflicts", "created_at": "2026-11-19T05:20:00Z"}
        ]);
        let reviews = json!([
            {"user": {"login": "ann"}, "state": "REQUEST_CHANGES", "dismissed": false},
            {"user": {"login": "bob"}, "state": "REQUEST_CHANGES", "dismissed": true},
            {"user": {"login": "cat"}, "state": "COMMENT", "dismissed": false}
        ]);
        let pr = pull_request(PullData {
            detail: &detail(),
            head_commit: &head_commit,
            checks: vec![],
            reviews: &reviews,
            comments: &comments,
            base_moved_at: 1,
            queue: Queue::NotQueued,
        });
        assert_eq!(
            (pr.number, pr.author.as_str(), pr.head.as_str()),
            (12, "agent", "abc")
        );
        assert_eq!(pr.mergeable, Mergeable::Conflict);
        assert_eq!(pr.queue, Queue::NotQueued);
        assert_eq!(pr.labels, vec!["bug".to_string()]);
        assert!(pr.changes_requested);
        assert_eq!(
            (pr.head_branch.as_str(), pr.head_repo.as_deref()),
            ("fix/x", Some("someone/fork"))
        );
        assert!(pr.from_fork("acme/shop") && !pr.from_fork("Someone/Fork"));
        assert_eq!(
            pr.head_pushed_at,
            parse_rfc3339("2026-11-19T05:00:00Z").unwrap()
        );
        assert_eq!(
            pr.last_author_comment_at,
            parse_rfc3339("2026-11-19T05:10:00Z")
        );
        assert_eq!(
            pr.history.notified_author_at,
            parse_rfc3339("2026-11-19T05:20:00Z")
        );
        let mut clean = detail();
        clean["mergeable"] = json!(true);
        let reviews =
            json!([{"user": {"login": "bob"}, "state": "REQUEST_CHANGES", "dismissed": true}]);
        let pr = pull_request(PullData {
            detail: &clean,
            head_commit: &head_commit,
            checks: vec![],
            reviews: &reviews,
            comments: &json!([]),
            base_moved_at: 1,
            queue: Queue::NotQueued,
        });
        assert_eq!(pr.mergeable, Mergeable::Clean);
        assert!(!pr.changes_requested);
    }

    #[test]
    fn statuses_become_checks_and_missing_required_ones_are_pending() {
        let combined = json!({"statuses": [
            {"context": "ci/build", "status": "success", "updated_at": "2026-11-19T06:00:00Z"},
            {"context": "ci/lint", "status": "failure", "updated_at": "2026-11-19T06:01:00Z"},
            {"context": "ci/slow", "status": "pending", "updated_at": "2026-11-19T06:02:00Z"}
        ]});
        let all = checks(&combined, &["ci/build".into(), "ci/queue".into()]);
        let state: Vec<_> = all
            .iter()
            .map(|c| (c.name.as_str(), c.state, c.required))
            .collect();
        assert_eq!(
            state,
            vec![
                ("ci/build", CheckState::Success, true),
                ("ci/lint", CheckState::Failure, false),
                ("ci/slow", CheckState::Pending, false),
                ("ci/queue", CheckState::Pending, true),
            ]
        );
        assert!(checks(&combined, &[]).iter().all(|c| c.required));
    }

    const HEAD_AT: &str = "2026-11-19T05:00:00Z";

    fn queue(
        statuses: serde_json::Value,
        comments: serde_json::Value,
        timeline: serde_json::Value,
    ) -> Queue {
        queue_state(
            &statuses,
            &comments,
            &timeline,
            "abc",
            parse_rfc3339(HEAD_AT).unwrap(),
        )
    }

    #[test]
    fn a_pending_gitea_mq_status_or_a_scheduled_merge_means_queued() {
        let pending = json!({"statuses": [
            {"context": "gitea-mq", "status": "pending", "updated_at": "2026-11-19T05:30:00Z"}]});
        assert_eq!(
            queue(pending, json!([]), json!([])),
            Queue::Queued {
                since: parse_rfc3339("2026-11-19T05:30:00Z").unwrap()
            }
        );
        let scheduled = json!([
            {"type": "comment", "created_at": "2026-11-19T05:01:00Z"},
            {"type": "pull_scheduled_merge", "created_at": "2026-11-19T05:02:00Z"}]);
        assert_eq!(
            queue(json!({"statuses": []}), json!([]), scheduled),
            Queue::Queued {
                since: parse_rfc3339("2026-11-19T05:02:00Z").unwrap()
            }
        );
        let cancelled = json!([
            {"type": "pull_scheduled_merge", "created_at": "2026-11-19T05:02:00Z"},
            {"type": "pull_cancel_scheduled_merge", "created_at": "2026-11-19T05:03:00Z"}]);
        assert_eq!(
            queue(json!({"statuses": []}), json!([]), cancelled),
            Queue::NotQueued
        );
    }

    #[test]
    fn the_queue_removing_the_current_head_is_read_with_its_reason_and_failure() {
        let statuses = json!({"statuses": [
            {"context": "gitea-mq", "status": "failure", "description": "removed"},
            {"context": "gitea-mq/CI / check (push)", "status": "failure", "description": "aggregate"},
            {"context": "gitea-mq/CI / qemu (push)", "status": "failure", "description": "scenario boot failed"}]});
        let comments = json!([
            {"body": "Removed from merge queue: new commits were pushed.", "created_at": "2026-11-19T04:00:00Z"},
            {"body": "❌ Removed from merge queue: Check failed: [x](/a/b)", "created_at": "2026-11-19T05:40:00Z"}]);
        let q = queue(statuses.clone(), comments, json!([]));
        assert_eq!(
            q,
            Queue::Removed {
                at: parse_rfc3339("2026-11-19T05:40:00Z").unwrap(),
                head: "abc".into(),
                reason: RemovalReason::FailedCheck,
                failure: Some(Failure {
                    job: "gitea-mq/CI / qemu (push)".into(),
                    first_error: "scenario boot failed".into()
                }),
            }
        );
        // A removal older than the head commit is about an older head.
        let old = json!([{"body": "Removed from merge queue: Check failed", "created_at": "2026-11-19T04:59:00Z"}]);
        assert_eq!(queue(statuses, old, json!([])), Queue::NotQueued);
        let reasons = |text: &str| match queue(
            json!({"statuses": []}),
            json!([{"body": text, "created_at": "2026-11-19T05:40:00Z"}]),
            json!([]),
        ) {
            Queue::Removed { reason, .. } => reason,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            reasons("Removed from merge queue: merge conflict with main"),
            RemovalReason::Conflict
        );
        assert_eq!(
            reasons("Removed from merge queue: new commits were pushed."),
            RemovalReason::NewCommits
        );
        assert_eq!(
            reasons("Removed from merge queue: whatever"),
            RemovalReason::Other
        );
    }

    #[test]
    fn required_checks_come_from_branch_protection() {
        let rule = json!({"enable_status_check": true, "status_check_contexts": ["ci/build"]});
        assert_eq!(required_checks(&rule), vec!["ci/build".to_string()]);
        let off = json!({"enable_status_check": false, "status_check_contexts": ["ci/build"]});
        assert!(required_checks(&off).is_empty());
        assert!(required_checks(&json!({"message": "not found"})).is_empty());
    }

    #[test]
    fn merge_commits_of_gitea_come_from_pull_requests() {
        assert!(merged_from_pull(
            "Merge pull request 'fix: x' (#12) from fix/x into main"
        ));
        assert!(merged_from_pull("fix: x (#12)"));
        assert!(!merged_from_pull("hotfix straight to main"));
    }

    #[test]
    fn the_commit_list_says_which_direct_pushes_change_only_documentation() {
        // Trimmed from `GET /repos/{repo}/commits`, which lists the files of each commit.
        let commits = json!([
            {"sha": "c2", "parents": [{"sha": "c1"}], "author": {"login": "flux"},
             "commit": {"message": "docs: typo", "author": {"name": "Flux", "email": "flux@example.com"},
                        "committer": {"date": "2026-11-19T02:00:00Z"}},
             "files": [{"filename": "docs/a.md", "status": "modified"}]},
            {"sha": "c1", "parents": [],
             "commit": {"message": "chore: update image to 1.2", "author": {"name": "Flux", "email": "flux@example.com"},
                        "committer": {"date": "2026-11-19T01:00:00Z"}},
             "files": [{"filename": "apps/web.yaml", "status": "modified"}]}
        ]);
        let main = main_commits_with(&commits, merged_from_pull);
        let seen: Vec<_> = main
            .iter()
            .map(|c| (c.sha.as_str(), c.authors.join(" | "), c.touches_code))
            .collect();
        assert_eq!(
            seen,
            vec![
                ("c1", "Flux | flux@example.com".to_string(), Some(true)),
                (
                    "c2",
                    "flux | Flux | flux@example.com".to_string(),
                    Some(false)
                )
            ]
        );
    }
}
