//! Tests of `github.rs`, on trimmed recorded answers of the API.

use serde_json::json;

use super::*;

#[test]
fn latest_completed_ci_ignores_running_runs_and_includes_scheduled_runs() {
    let run = latest_completed_run(serde_json::json!({"workflow_runs": [
        {"status":"in_progress", "event":"push", "head_sha":"running"},
        {"status":"completed", "event":"schedule", "head_sha":"nightly", "conclusion":"failure", "updated_at":"2026-12-20T00:00:00Z"},
        {"status":"completed", "event":"push", "head_sha":"red", "conclusion":"failure", "updated_at":"2026-12-21T00:00:00Z"},
        {"status":"completed", "event":"schedule", "head_sha":"scheduled-latest", "conclusion":"failure", "run_attempt":2, "updated_at":"2026-12-22T00:00:00Z"},
        {"status":"completed", "event":"push", "head_sha":"older", "conclusion":"success", "updated_at":"2026-12-19T00:00:00Z"}
    ]}));
    let run = run.unwrap();
    assert_eq!(run.head_sha, "scheduled-latest");
    assert_eq!(run.conclusion, "failure");
    assert_eq!(run.attempt, 2);
}

#[test]
fn latest_running_retry_is_available_as_a_durable_rerun_marker() {
    let run = latest_in_progress_run(&json!({"workflow_runs": [
        {"status":"in_progress", "head_sha":"head", "run_attempt":2, "updated_at":"2026-12-21T00:00:00Z"},
        {"status":"completed", "head_sha":"head", "run_attempt":1, "updated_at":"2026-12-20T00:00:00Z"}
    ]}));
    assert_eq!(run, Some(("head".into(), 2)));
}

#[test]
fn required_checks_come_from_the_rules_of_the_branch() {
    let rules = json!([
        {"type": "deletion"},
        {"type": "required_status_checks", "parameters": {"required_status_checks": [
            {"context": "CI passed", "integration_id": 15368}
        ]}}
    ]);
    assert_eq!(required_checks(&rules), vec!["CI passed".to_string()]);
    assert!(required_checks(&json!({"message": "Not Found"})).is_empty());
}

#[test]
fn check_runs_and_statuses_become_checks() {
    let runs = json!({"check_runs": [
        {"name": "CI passed", "status": "completed", "conclusion": "success", "completed_at": "2026-11-19T06:00:00Z"},
        {"name": "lint", "status": "completed", "conclusion": "failure", "completed_at": "2026-11-19T06:01:00Z"},
        {"name": "docs", "status": "completed", "conclusion": "skipped", "completed_at": null},
        {"name": "slow", "status": "in_progress", "conclusion": null, "completed_at": null}
    ]});
    let statuses = json!({"statuses": [
        {"context": "external/ci", "state": "error", "updated_at": "2026-11-19T06:02:00Z"}
    ]});
    let all = checks(&runs, &statuses, &["CI passed".into()]);
    let state: Vec<_> = all
        .iter()
        .map(|c| (c.name.as_str(), c.state, c.required))
        .collect();
    assert_eq!(
        state,
        vec![
            ("CI passed", CheckState::Success, true),
            ("lint", CheckState::Failure, false),
            ("docs", CheckState::Skipped, false),
            ("slow", CheckState::Pending, false),
            ("external/ci", CheckState::Failure, false),
        ]
    );
    assert_eq!(all[0].completed_at, parse_rfc3339("2026-11-19T06:00:00Z"));
    // With no rules, every check counts.
    assert!(checks(&runs, &statuses, &[]).iter().all(|c| c.required));
    // A required check that has not reported is pending, so a fresh push is not green.
    let fresh = checks(
        &json!({"check_runs": []}),
        &json!({"statuses": []}),
        &["CI passed".into()],
    );
    assert_eq!(fresh.len(), 1);
    assert_eq!(
        (fresh[0].state, fresh[0].required),
        (CheckState::Pending, true)
    );
}

#[test]
fn the_latest_verdict_of_each_reviewer_counts() {
    let reviews = json!([
        {"user": {"login": "ann"}, "state": "CHANGES_REQUESTED"},
        {"user": {"login": "bob"}, "state": "APPROVED"},
        {"user": {"login": "ann"}, "state": "COMMENTED"}
    ]);
    assert!(changes_requested(&reviews));
    let resolved = json!([
        {"user": {"login": "ann"}, "state": "CHANGES_REQUESTED"},
        {"user": {"login": "ann"}, "state": "APPROVED"}
    ]);
    assert!(!changes_requested(&resolved));
}

#[test]
fn a_pull_request_is_read_with_its_history() {
    let detail = json!({
        "number": 12, "title": "fix: x", "draft": false,
        "user": {"login": "agent"}, "labels": [{"name": "bug"}],
        "head": {"sha": "abc", "ref": "fix/x", "repo": {"full_name": "acme/shop"}},
        "mergeable": false, "mergeable_state": "dirty",
        "auto_merge": null
    });
    let head_commit = json!({"commit": {"committer": {"date": "2026-11-19T05:00:00Z"}}});
    let comments = json!([
        {"user": {"login": "agent"}, "body": "rebased", "created_at": "2026-11-19T05:10:00Z"},
        {"user": {"login": "agent"}, "body": "<!-- lineworker: notified -->\nThe PR conflicts.", "created_at": "2026-11-19T05:20:00Z"},
        {"user": {"login": "agent"}, "body": "<!-- lineworker: repair from=abc pushed=none -->", "created_at": "2026-11-19T05:30:00Z"}
    ]);
    let pr = pull_request(PullData {
        me: Some("agent"),
        review_threads: vec![],
        merge_queue: false,
        detail: &detail,
        head_commit: &head_commit,
        checks: vec![],
        reviews: &json!([]),
        comments: &comments,
        records: &[],
        base_moved_at: 1,
    });
    assert_eq!(
        (pr.number, pr.author.as_str(), pr.head.as_str()),
        (12, "agent", "abc")
    );
    assert_eq!(pr.mergeable, Mergeable::Conflict);
    assert_eq!(pr.queue, Queue::NotQueued);
    assert_eq!(pr.labels, vec!["bug".to_string()]);
    assert_eq!(
        (pr.head_branch.as_str(), pr.head_repo.as_deref()),
        ("fix/x", Some("acme/shop"))
    );
    assert!(!pr.from_fork("acme/shop"));
    // The marked comment is lineworker's, not a sign of life of the author.
    assert_eq!(
        pr.last_author_comment_at,
        parse_rfc3339("2026-11-19T05:10:00Z")
    );
    assert_eq!(
        pr.history.notified_author_at,
        parse_rfc3339("2026-11-19T05:20:00Z")
    );
    assert_eq!(pr.history.repairs.len(), 1);
    // Auto-merge enabled counts as queued; a null mergeable is unknown.
    let mut queued = detail.clone();
    queued["auto_merge"] = json!({"merge_method": "squash"});
    queued["mergeable"] = Value::Null;
    queued["mergeable_state"] = json!("unknown");
    // A fork that was deleted has no head repository: it counts as a fork.
    queued["head"]["repo"] = Value::Null;
    let pr = pull_request(PullData {
        me: None,
        review_threads: vec![],
        merge_queue: false,
        detail: &queued,
        head_commit: &head_commit,
        checks: vec![],
        reviews: &json!([]),
        comments: &json!([]),
        records: &[],
        base_moved_at: 1,
    });
    assert!(matches!(pr.queue, Queue::Queued { .. }));
    assert_eq!(pr.mergeable, Mergeable::Unknown);
    assert!(!pr.merge_ready);
    // A pull request GitHub would merge right now has nothing to queue.
    for (state, ready) in [("clean", true), ("unstable", true), ("blocked", false)] {
        queued["mergeable_state"] = json!(state);
        let pr = pull_request(PullData {
            me: None,
            review_threads: vec![],
            merge_queue: false,
            detail: &queued,
            head_commit: &head_commit,
            checks: vec![],
            reviews: &json!([]),
            comments: &json!([]),
            records: &[],
            base_moved_at: 1,
        });
        assert_eq!(pr.merge_ready, ready, "{state}");
    }
    // With a merge queue, auto-merge puts even a clean pull request into it.
    queued["mergeable_state"] = json!("clean");
    let pr = pull_request(PullData {
        me: None,
        review_threads: vec![],
        merge_queue: true,
        detail: &queued,
        head_commit: &head_commit,
        checks: vec![],
        reviews: &json!([]),
        comments: &json!([]),
        records: &[],
        base_moved_at: 1,
    });
    assert!(!pr.merge_ready);
    assert!(has_merge_queue(
        &json!([{"type": "merge_queue", "parameters": {}}])
    ));
    assert!(!has_merge_queue(&json!([{"type": "deletion"}])));
    assert!(!has_merge_queue(&json!({"message": "Not Found"})));
    assert_eq!(pr.head_repo, None);
    assert!(pr.from_fork("acme/shop"));
}

#[test]
fn commits_from_pull_requests_are_not_bypass_merges() {
    // As GitHub lists them: newest first, branch commits of a merge included.
    let commit = |sha: &str, parents: &[&str], message: &str, hour: u32| {
        json!({"sha": sha, "parents": parents.iter().map(|p| json!({"sha": p})).collect::<Vec<_>>(),
               "commit": {"message": message, "committer": {"date": format!("2026-11-19T0{hour}:00:00Z")}}})
    };
    let commits = json!([
        commit("c4", &["c3"], "hotfix straight to main", 4),
        commit(
            "c3",
            &["c1", "b1"],
            "Merge pull request #2 from x/y\n\nbody",
            3
        ),
        commit("b1", &["c1"], "a commit of the branch", 2),
        commit("c1", &["c0"], "feat: thing (#1)", 1),
        commit("c0", &[], "initial commit", 0)
    ]);
    let main = main_commits(&commits);
    assert_eq!(
        main.iter()
            .map(|c| (c.sha.as_str(), c.via_queue))
            .collect::<Vec<_>>(),
        vec![("c0", false), ("c1", true), ("c3", true), ("c4", false)]
    );
    assert!(!ends_with_pr_number("fix (#)") && !ends_with_pr_number("fix (#a1)"));
    assert_eq!(main[3].subject, "hotfix straight to main");
}

#[test]
fn the_author_of_a_commit_is_its_account_or_the_name_in_the_commit() {
    // Trimmed from `GET /repos/{repo}/commits`: a commit of a known account, and one whose
    // author GitHub could not link to an account.
    let commits = json!([
        {"sha": "c2", "parents": [{"sha": "c1"}], "author": null,
         "commit": {"message": "chore(apps): update image to 1.2.3", "author": {"name": "Flux", "email": "flux@example.com"},
                    "committer": {"date": "2026-11-19T02:00:00Z"}}},
        {"sha": "c1", "parents": [], "author": {"login": "fluxcdbot"},
         "commit": {"message": "chore: x", "author": {"name": "Flux Bot", "email": "fluxcdbot@users.noreply.github.com"},
                    "committer": {"date": "2026-11-19T01:00:00Z"}}}
    ]);
    let main = main_commits(&commits);
    let authors: Vec<_> = main.iter().map(|c| c.authors.join(" | ")).collect();
    assert_eq!(
        authors,
        vec![
            "fluxcdbot | Flux Bot | fluxcdbot@users.noreply.github.com",
            "Flux | flux@example.com"
        ]
    );
    // GitHub's list has no files: they are not known yet.
    assert_eq!(main[0].touches_code, None);
}

#[test]
fn the_files_of_a_commit_are_read() {
    // Trimmed from `GET /repos/{repo}/commits/{sha}` (Gitea's `/git/commits/{sha}` has the same shape).
    let detail = json!({"sha": "c1", "files": [
        {"filename": "README.md", "status": "modified"},
        {"filename": "src/main.rs", "status": "added"}]});
    assert_eq!(
        commit_files(&detail),
        Some(vec!["README.md".to_string(), "src/main.rs".to_string()])
    );
    assert_eq!(commit_files(&json!({"sha": "c1"})), None);
    // A list GitHub may have cut is not trusted.
    let many: Vec<_> = (0..300)
        .map(|i| json!({"filename": format!("docs/{i}.md")}))
        .collect();
    assert_eq!(commit_files(&json!({"files": many})), None);
}

#[test]
fn a_failed_check_run_says_how_long_it_ran_whether_it_was_cancelled_and_where_its_log_is() {
    // Trimmed from `GET /repos/{repo}/commits/{sha}/check-runs`.
    let runs = json!({"check_runs": [
        {"id": 41, "name": "test", "status": "completed", "conclusion": "failure",
         "started_at": "2026-11-19T06:00:00Z", "completed_at": "2026-11-19T06:00:04Z",
         "output": {"title": "Process completed with exit code 1"}, "app": {"slug": "github-actions"}},
        {"id": 42, "name": "build", "status": "completed", "conclusion": "cancelled",
         "started_at": "2026-11-19T06:00:00Z", "completed_at": "2026-11-19T06:05:00Z",
         "output": {"title": null}, "app": {"slug": "github-actions"}},
        {"id": 43, "name": "external", "status": "completed", "conclusion": "failure",
         "started_at": null, "completed_at": "2026-11-19T06:05:00Z",
         "output": {"title": "Failed"}, "app": {"slug": "some-ci"}}
    ]});
    let statuses = json!({"statuses": [
        {"context": "legacy/ci", "state": "error", "description": "runner lost", "updated_at": "2026-11-19T06:02:00Z"}
    ]});
    let all = checks(&runs, &statuses, &[]);
    let seen: Vec<_> = all
        .iter()
        .map(|c| {
            (
                c.name.as_str(),
                c.duration,
                c.cancelled,
                c.summary.as_str(),
                c.log_ref.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        vec![
            (
                "test",
                Some(4),
                false,
                "Process completed with exit code 1",
                Some("41")
            ),
            ("build", Some(300), true, "", Some("42")),
            ("external", None, false, "Failed", None),
            ("legacy/ci", None, false, "runner lost", None),
        ]
    );
}

#[test]
fn a_cancelled_scheduled_run_says_nothing_about_main() {
    let cancelled = json!({"workflow_runs": [
        {"name": "nightly", "status": "completed", "conclusion": "cancelled", "updated_at": "2026-11-19T02:00:00Z"}
    ]});
    assert_eq!(scheduled_run(&cancelled), None);
    // The run before a cancelled one still counts.
    let failed_before = json!({"workflow_runs": [
        {"name": "nightly", "status": "completed", "conclusion": "cancelled", "updated_at": "2026-11-20T02:00:00Z"},
        {"name": "nightly", "status": "completed", "conclusion": "failure", "updated_at": "2026-11-19T02:00:00Z"}
    ]});
    let (at, failure) = scheduled_run(&failed_before).unwrap();
    assert_eq!(at, parse_rfc3339("2026-11-19T02:00:00Z").unwrap());
    assert!(failure.is_some());
}

#[test]
fn the_streak_of_failed_scheduled_runs_starts_after_the_last_passing_one() {
    let runs = json!({"workflow_runs": [
        {"status": "completed", "conclusion": "failure", "updated_at": "2026-11-21T02:00:00Z", "head_sha": "c"},
        {"status": "completed", "conclusion": "cancelled", "updated_at": "2026-11-20T03:00:00Z", "head_sha": "b"},
        {"status": "completed", "conclusion": "failure", "updated_at": "2026-11-20T02:00:00Z", "head_sha": "b"},
        {"status": "completed", "conclusion": "success", "updated_at": "2026-11-19T02:00:00Z", "head_sha": "a"}
    ]});
    let (since, green) = scheduled_streak(&runs);
    assert_eq!(since, parse_rfc3339("2026-11-20T02:00:00Z"));
    assert_eq!(green.as_deref(), Some("a"));
    // No passing run in the history read: the start of the streak is unknown.
    let all_red = json!({"workflow_runs": [
        {"status": "completed", "conclusion": "failure", "updated_at": "2026-11-21T02:00:00Z", "head_sha": "c"}
    ]});
    assert_eq!(scheduled_streak(&all_red), (None, None));
}

#[test]
fn only_the_end_of_a_long_log_is_kept() {
    let log = format!("{}{}", "a".repeat(100_000), "b".repeat(1000));
    let tail = read_tail(std::io::Cursor::new(log.as_bytes()), 1000).unwrap();
    assert_eq!(tail, "b".repeat(1000).into_bytes());
    let short = read_tail(std::io::Cursor::new(b"short".to_vec()), 1000).unwrap();
    assert_eq!(short, b"short");
}

#[test]
fn markers_of_other_accounts_are_not_trusted() {
    let detail = json!({"number": 12, "title": "fix: x", "user": {"login": "agent"},
        "head": {"sha": "abc", "ref": "fix/x", "repo": {"full_name": "acme/shop"}}, "mergeable": false});
    let comments = json!([
        {"user": {"login": "agent"}, "body": "<!-- lineworker: handed head=abc -->", "created_at": "2026-11-19T05:20:00Z"},
        {"user": {"login": "linebot"}, "body": "<!-- lineworker: rerun head=abc -->", "created_at": "2026-11-19T05:30:00Z"}
    ]);
    let pr = pull_request(PullData {
        me: Some("linebot"),
        review_threads: vec![],
        merge_queue: false,
        detail: &detail,
        head_commit: &json!({"commit": {"committer": {"date": "2026-11-19T05:00:00Z"}}}),
        checks: vec![],
        reviews: &json!([]),
        comments: &comments,
        records: &[],
        base_moved_at: 1,
    });
    assert!(pr.history.handed.is_empty());
    assert_eq!(pr.history.reruns, vec!["abc".to_string()]);
}

#[test]
fn the_marker_of_a_review_body_is_read_as_history_from_lineworker_s_account_only() {
    let detail = json!({"number": 12, "title": "fix: x", "user": {"login": "agent"},
        "head": {"sha": "abc", "ref": "fix/x", "repo": {"full_name": "acme/shop"}}, "mergeable": false});
    let reviews = json!([
        {"user": {"login": "linebot"}, "state": "COMMENTED", "body": "<!-- lineworker: review head=abc findings=1 -->\nx", "submitted_at": "2026-11-19T05:30:00Z"},
        {"user": {"login": "agent"}, "state": "COMMENTED", "body": "<!-- lineworker: review head=zzz findings=0 -->", "submitted_at": "2026-11-19T05:31:00Z"}
    ]);
    let pr = pull_request(PullData {
        me: Some("linebot"),
        review_threads: vec![],
        merge_queue: false,
        detail: &detail,
        head_commit: &json!({"commit": {"committer": {"date": "2026-11-19T05:00:00Z"}}}),
        checks: vec![],
        reviews: &reviews,
        comments: &json!([]),
        records: &[],
        base_moved_at: 1,
    });
    let heads: Vec<_> = pr.history.reviews.iter().map(|r| r.head.as_str()).collect();
    assert_eq!(heads, ["abc"]);
}

#[test]
fn review_threads_and_the_author_s_comments_are_read() {
    // Trimmed from the GraphQL answer of `REVIEW_THREADS`.
    let answer = json!({"data": {"repository": {"pullRequest": {"reviewThreads": {"nodes": [
        {"id": "PRRT_1", "isResolved": false, "path": "src/lib.rs", "line": 12, "comments": {"nodes": [{"author": {"login": "kilo-code-bot"}, "createdAt": "2026-11-19T06:00:00Z", "body": "Possible overflow"}]}},
        {"isResolved": true, "comments": {"nodes": [{"author": {"login": "ann"}}]}}
    ]}}}}});
    assert_eq!(
        review_threads(&answer),
        vec![
            ReviewThread {
                id: "PRRT_1".into(),
                author: "kilo-code-bot".into(),
                resolved: false,
                created_at: parse_rfc3339("2026-11-19T06:00:00Z"),
                path: "src/lib.rs".into(),
                line: Some(12),
                body: "Possible overflow".into(),
            },
            ReviewThread {
                author: "ann".into(),
                resolved: true,
                ..Default::default()
            }
        ]
    );
    assert!(review_threads(&json!({"errors": [{"message": "x"}]})).is_empty());
    // A thread without comments reads as an unknown author, without a panic.
    let empty = json!({"data": {"repository": {"pullRequest": {"reviewThreads": {"nodes": [
        {"isResolved": false, "comments": {"nodes": []}}]}}}}});
    assert_eq!(review_threads(&empty)[0].author, "");
    assert_eq!(next_threads_page(&answer), None);
    let more = json!({"data": {"repository": {"pullRequest": {"reviewThreads": {
        "pageInfo": {"hasNextPage": true, "endCursor": "Y3Vy"}, "nodes": []}}}}});
    assert_eq!(next_threads_page(&more).as_deref(), Some("Y3Vy"));
    // Trimmed from `GET /repos/{repo}/rules/branches/{branch}`.
    let rules = json!([{"type": "pull_request", "parameters": {
        "required_approving_review_count": 0, "required_review_thread_resolution": true}}]);
    assert!(threads_must_be_resolved(&rules));
    assert!(!threads_must_be_resolved(
        &json!([{"type": "pull_request", "parameters": {
        "required_review_thread_resolution": false}}])
    ));
    let comments = [
        ("agent", "reviewed <!-- code-review -->", 1),
        ("agent", "<!-- lineworker: notified -->", 2),
        ("ann", "lgtm", 3),
    ];
    assert_eq!(
        author_comments(&comments, "agent"),
        vec![(1, "reviewed <!-- code-review -->".to_string())]
    );
}
