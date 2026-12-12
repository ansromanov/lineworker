//! Tests of `gitea.rs`, on trimmed recorded answers of the API.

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
        me: Some("agent"),
        detail: &detail(),
        head_commit: &head_commit,
        checks: vec![],
        reviews: &reviews,
        comments: &comments,
        base_moved_at: 1,
        queue: Queue::NotQueued,
        gitea_mq: false,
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
        me: None,
        detail: &clean,
        head_commit: &head_commit,
        checks: vec![],
        reviews: &reviews,
        comments: &json!([]),
        base_moved_at: 1,
        queue: Queue::NotQueued,
        gitea_mq: false,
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
        true,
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

#[test]
fn a_gitea_actions_status_says_how_long_it_ran_and_whether_it_was_cancelled() {
    // Descriptions as Gitea Actions writes them into commit statuses.
    let combined = json!({"statuses": [
        {"context": "CI / test (push)", "status": "failure", "description": "Failing after 1s", "updated_at": "2026-11-19T06:00:00Z"},
        {"context": "CI / build (push)", "status": "failure", "description": "Has been cancelled", "updated_at": "2026-11-19T06:00:00Z"},
        {"context": "CI / lint (push)", "status": "success", "description": "Successful in 1m2s", "updated_at": "2026-11-19T06:00:00Z"}
    ]});
    let seen: Vec<_> = checks(&combined, &[])
        .iter()
        .map(|c| (c.duration, c.cancelled, c.summary.clone()))
        .collect();
    assert_eq!(
        seen,
        vec![
            (Some(1), false, "Failing after 1s".to_string()),
            (None, true, "Has been cancelled".to_string()),
            (Some(62), false, "Successful in 1m2s".to_string()),
        ]
    );
    assert_eq!(go_duration("1h2m3s"), Some(3723));
    assert_eq!(go_duration("0s"), Some(0));
    assert_eq!(go_duration("1.5s"), Some(1));
    assert_eq!(go_duration(""), None);
    assert_eq!(go_duration("soon"), None);
}

#[test]
fn the_queue_s_own_statuses_do_not_keep_a_pull_request_from_being_green() {
    // `gitea-mq` is required so that a scheduled merge waits for the queue; before the pull
    // request is queued it has not reported, and that must not read as "checks still running".
    let combined = json!({"statuses": [
        {"context": "CI / check (pull_request)", "status": "success", "updated_at": "2026-11-19T06:00:00Z"},
        {"context": "gitea-mq/CI / check (push)", "status": "failure", "updated_at": "2026-11-19T06:00:00Z"}
    ]});
    let required = vec![
        "CI / check (pull_request)".to_string(),
        "gitea-mq".to_string(),
    ];
    let seen: Vec<_> = checks(&combined, &required)
        .iter()
        .map(|c| (c.name.clone(), c.required))
        .collect();
    assert_eq!(
        seen,
        vec![
            ("CI / check (pull_request)".to_string(), true),
            ("gitea-mq/CI / check (push)".to_string(), false),
        ]
    );
    assert!(queue_guarded(&required));
    assert!(queue_guarded(&["gitea-mq/merge".to_string()]));
    assert!(!queue_guarded(&["CI / check (pull_request)".to_string()]));
    assert!(!queue_guarded(&[]));
}

#[test]
fn a_head_the_queue_already_passed_is_ready_to_merge() {
    let head_commit = json!({"commit": {"committer": {"date": "2026-11-19T05:00:00Z"}}});
    let read = |state: &str, configured: bool| {
        let combined = json!({"statuses": [
            {"context": "gitea-mq", "status": state, "updated_at": "2026-11-19T06:00:00Z"}]});
        pull_request(PullData {
            me: None,
            detail: &detail(),
            head_commit: &head_commit,
            checks: checks(&combined, &["gitea-mq".to_string()]),
            reviews: &json!([]),
            comments: &json!([]),
            base_moved_at: 1,
            queue: Queue::NotQueued,
            gitea_mq: configured,
        })
        .merge_ready
    };
    assert!(read("success", true));
    assert!(!read("failure", true));
    // Without `merge_queue = "gitea-mq"` the status is an ordinary check.
    assert!(!read("success", false));
}

#[test]
fn gitea_mq_statuses_and_comments_are_read_only_where_it_is_configured() {
    let pending = json!({"statuses": [
        {"context": "gitea-mq", "status": "pending", "updated_at": "2026-11-19T05:30:00Z"}]});
    let removed = json!([{"body": "Removed from merge queue: new commits",
        "created_at": "2026-11-19T05:40:00Z"}]);
    let read = |statuses: &serde_json::Value, comments: &serde_json::Value, mq: bool| {
        queue_state(
            statuses,
            comments,
            &json!([]),
            "abc",
            parse_rfc3339(HEAD_AT).unwrap(),
            mq,
        )
    };
    assert!(matches!(
        read(&pending, &json!([]), true),
        Queue::Queued { .. }
    ));
    assert_eq!(read(&pending, &json!([]), false), Queue::NotQueued);
    assert!(matches!(
        read(&json!({}), &removed, true),
        Queue::Removed { .. }
    ));
    assert_eq!(read(&json!({}), &removed, false), Queue::NotQueued);
    // A scheduled merge is Gitea's own, whatever the queue.
    let scheduled = json!([{"type": "pull_scheduled_merge", "created_at": "2026-11-19T05:01:00Z"}]);
    assert!(matches!(
        queue_state(&json!({}), &json!([]), &scheduled, "abc", 0, false),
        Queue::Queued { .. }
    ));
}
