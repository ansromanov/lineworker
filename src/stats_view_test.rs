use super::*;
use crate::act::{Write, describe};
use crate::notify::Sent;
use crate::notify::{Notice, Reason, To};
use crate::stats::{ActionRecord, PassRecord, PullRow, RepoStatus};
use std::collections::{BTreeMap, VecDeque};

fn pass(at: Time, errors: &[&str]) -> PassRecord {
    PassRecord {
        at,
        seconds: 1.0,
        repositories: 3,
        failed: errors.len(),
        errors: errors.iter().map(|e| e.to_string()).collect(),
    }
}

#[test]
fn a_problem_is_keyed_by_its_text_without_the_count_of_failed_writes() {
    for (error, key) in [
        (
            "acme/x: GET /repos/acme/x: HTTP 404 Not Found",
            "GET /repos/*: HTTP 404 Not Found",
        ),
        (
            "acme/x:   HTTP 404\n Not Found ",
            "acme/x: HTTP 404 Not Found",
        ),
        (
            "acme/x: 3 write(s) or notice(s) failed",
            "acme/x: write(s) or notice(s) failed",
        ),
        (
            "acme/x: 1 write(s) or notice(s) failed",
            "acme/x: write(s) or notice(s) failed",
        ),
        ("acme/x: HTTP 403", "acme/x: HTTP 403"),
    ] {
        assert_eq!(problem_key(error), key, "{error}");
    }
}

#[test]
fn each_problem_is_counted_once_per_pass_with_first_and_last_seen() {
    // (passes, key, expected (first, last, passes))
    type Seen = Option<(Time, Time, usize)>;
    let cases: Vec<(Vec<PassRecord>, &str, Seen)> = vec![
        (vec![pass(10, &[]), pass(20, &[])], "a: 404", None),
        (
            vec![
                pass(10, &["a: 404"]),
                pass(20, &["a: 404"]),
                pass(30, &["a: 404"]),
            ],
            "a: 404",
            Some((10, 30, 3)),
        ),
        // Twice in one pass is one pass.
        (
            vec![pass(10, &["a: 404", "a:  404"])],
            "a: 404",
            Some((10, 10, 1)),
        ),
        // Gone in the last pass: last seen stays.
        (
            vec![pass(10, &["a: 404"]), pass(20, &["a: 404"]), pass(30, &[])],
            "a: 404",
            Some((10, 20, 2)),
        ),
        // The count of failed writes changes; it is still one problem.
        (
            vec![
                pass(10, &["b: 2 write(s) or notice(s) failed"]),
                pass(20, &["b: 4 write(s) or notice(s) failed"]),
            ],
            "b: write(s) or notice(s) failed",
            Some((10, 20, 2)),
        ),
    ];
    for (passes, key, want) in cases {
        let mut problems = BTreeMap::new();
        for p in &passes {
            track(&mut problems, p, 100);
        }
        let got = problems
            .get(key)
            .map(|p: &Problem| (p.first, p.last, p.passes));
        assert_eq!(got, want, "{key}");
    }
}

#[test]
fn the_problems_keep_the_most_recently_seen_when_full() {
    let mut problems = BTreeMap::new();
    track(&mut problems, &pass(10, &["old"]), 2);
    track(&mut problems, &pass(20, &["mid"]), 2);
    track(&mut problems, &pass(30, &["new"]), 2);
    assert_eq!(
        problems.keys().cloned().collect::<Vec<_>>(),
        vec!["mid".to_string(), "new".to_string()]
    );
}

#[test]
fn a_pass_shows_only_the_errors_the_previous_pass_did_not_have() {
    let cases = [
        (None, vec!["a: 404"], vec!["a: 404"]),
        (Some(vec!["a: 404"]), vec!["a: 404"], vec![]),
        (
            Some(vec!["a: 404"]),
            vec!["a: 404", "b: 500"],
            vec!["b: 500"],
        ),
        (
            Some(vec!["a: 2 write(s) or notice(s) failed"]),
            vec!["a: 5 write(s) or notice(s) failed"],
            vec![],
        ),
        (Some(vec!["b: 500"]), vec![], vec![]),
    ];
    for (previous, current, want) in cases {
        let previous = previous.map(|e| pass(0, &e));
        let current = pass(1, &current);
        assert_eq!(new_errors(previous.as_ref(), &current), want);
    }
}

fn row(number: u64, class: &str, since: Option<Time>) -> PullRow {
    PullRow {
        number,
        title: format!("pull {number}"),
        url: format!("https://forge.example/acme/a/pulls/{number}"),
        class: class.into(),
        since,
    }
}

fn action(at: Time, repo: &str, number: u64, outcome: &str) -> ActionRecord {
    ActionRecord {
        at,
        repo: repo.into(),
        number,
        what: format!("x at {at}"),
        outcome: outcome.into(),
        ..ActionRecord::default()
    }
}

#[test]
fn the_stuck_pull_requests_come_oldest_first_with_their_last_action() {
    let mut repos = BTreeMap::new();
    repos.insert(
        "acme/a".to_string(),
        RepoStatus {
            pulls: vec![
                row(1, "red", Some(500)),
                row(2, "conflict", Some(100)),
                row(3, "red", None),
            ],
            ..RepoStatus::default()
        },
    );
    repos.insert(
        "acme/b".to_string(),
        RepoStatus {
            pulls: vec![row(1, "not-queued", Some(300))],
            ..RepoStatus::default()
        },
    );
    let actions: VecDeque<ActionRecord> = [
        action(10, "acme/a", 2, "did"),
        action(20, "acme/a", 2, "failed"),
        action(30, "acme/b", 2, "did"),
        action(40, "acme/a", 0, "did"),
    ]
    .into_iter()
    .collect();
    let got: Vec<(&str, u64, Option<Time>)> = needs_attention(&repos, &actions)
        .iter()
        .map(|a| (a.repo, a.pull.number, a.last.map(|l| l.at)))
        .collect();
    assert_eq!(
        got,
        vec![
            ("acme/a", 2, Some(20)),
            ("acme/b", 1, None),
            ("acme/a", 1, None),
            ("acme/a", 3, None),
        ]
    );
}

fn notice(to: To) -> Write {
    Write::Notice {
        number: 7,
        notice: Notice {
            project: "p".into(),
            to,
            pull: "acme/a#7".into(),
            head: "h".into(),
            reason: Reason::ChecksRed,
            what: String::new(),
            why: String::new(),
            link: None,
        },
        required: false,
    }
}

#[test]
fn the_addressee_is_the_session_or_the_owner_when_nobody_works_on_the_branch() {
    let label = Write::Label {
        number: 7,
        label: "x".into(),
    };
    let session = || notice(To::Session("s-1".into()));
    let branch = || notice(To::Branch("fix/x".into()));
    // (writes, the planner's session, what the notifier said, the addressee)
    type Case<'a> = (Vec<Write>, Option<&'a str>, Option<Sent>, Option<&'a str>);
    let cases: Vec<Case> = vec![
        (vec![label.clone()], None, None, None),
        (vec![label.clone()], Some("s-1"), Some(Sent::Session), None),
        // Planned only (a dry run, or the notice failed).
        (vec![session()], None, None, Some("session s-1")),
        (
            vec![label.clone(), branch()],
            None,
            None,
            Some("owner: nobody on the branch"),
        ),
        (vec![branch()], Some("s-2"), None, Some("session s-2")),
        // What the notifier said wins.
        (
            vec![session()],
            None,
            Some(Sent::Session),
            Some("session s-1"),
        ),
        (
            vec![branch()],
            Some("s-2"),
            Some(Sent::Session),
            Some("session s-2"),
        ),
        (
            vec![branch()],
            None,
            Some(Sent::Session),
            Some("a session on the branch"),
        ),
        (
            vec![branch()],
            Some("s-2"),
            Some(Sent::Owner),
            Some("owner: nobody on the branch"),
        ),
        (
            vec![branch()],
            None,
            Some(Sent::Developers),
            Some("developers: offered, nobody on the branch"),
        ),
        (
            vec![session()],
            None,
            Some(Sent::Owner),
            Some("owner: session s-1 is gone"),
        ),
        (
            vec![session()],
            None,
            Some(Sent::Nobody),
            Some("nobody: no one to deliver to"),
        ),
        (
            vec![branch()],
            None,
            Some(Sent::AlreadyTold),
            Some("nobody now: told before"),
        ),
    ];
    for (writes, planned, sent, want) in cases {
        assert_eq!(
            addressee(&writes, planned, sent).as_deref(),
            want,
            "{writes:?} {sent:?}"
        );
    }
}

#[test]
fn what_the_notifier_said_is_read_from_the_line_of_the_notice() {
    let label = Write::Label {
        number: 7,
        label: "x".into(),
    };
    let n = notice(To::Branch("fix/x".into()));
    let line = |sent: Sent| format!("did {} ({})", describe(&n), sent.describe());
    let writes = vec![label.clone(), n.clone()];
    for sent in [
        Sent::Session,
        Sent::Owner,
        Sent::Developers,
        Sent::Nobody,
        Sent::AlreadyTold,
    ] {
        let result: Result<Done, Refused<'_>> =
            Ok((vec!["did add the label \"x\"".into(), line(sent)], 0));
        assert_eq!(sent_of(&writes, &result), Some(sent));
    }
    let failed: Result<Done, Refused<'_>> = Ok((
        vec![
            "did add the label \"x\"".into(),
            format!("failed to {}: HTTP 422", describe(&n)),
        ],
        1,
    ));
    assert_eq!(sent_of(&writes, &failed), None);
    let refused: Result<Done, Refused<'_>> = Err(Refused {
        done: (vec![], 0),
        write: &writes[0],
        error: "HTTP 403".into(),
    });
    assert_eq!(sent_of(&writes, &refused), None);
}

#[test]
fn the_reason_of_a_failed_batch_is_the_error_the_executor_gave() {
    let w = Write::Label {
        number: 7,
        label: "x".into(),
    };
    let ok = |lines: &[&str], failed| -> Result<Done, Refused<'_>> {
        Ok((lines.iter().map(|l| l.to_string()).collect(), failed))
    };
    let chappe =
        "failed to tell its author's session s-1: chappe: POST /v1/messages: HTTP 422 too long";
    let cases: Vec<(Result<Done, Refused<'_>>, Option<&str>)> = vec![
        (ok(&["did comment \"x\""], 0), None),
        // A label left out for a configuration problem reported before is not a failure.
        (
            ok(
                &[
                    "did comment \"x\"",
                    "left out the label \"x\" (a configuration problem reported before)",
                ],
                0,
            ),
            None,
        ),
        (ok(&["did comment \"x\"", chappe], 1), Some(chappe)),
        (
            Err(Refused {
                done: (vec![], 0),
                write: &w,
                error: "POST /repos/a/b/issues/7/labels: HTTP 403 Forbidden".into(),
            }),
            Some("POST /repos/a/b/issues/7/labels: HTTP 403 Forbidden"),
        ),
        // The parts that failed before the one that stopped the rest come first.
        (
            Err(Refused {
                done: (vec![chappe.into()], 1),
                write: &w,
                error: "HTTP 500".into(),
            }),
            Some(
                "failed to tell its author's session s-1: chappe: POST /v1/messages: HTTP 422 too long; HTTP 500",
            ),
        ),
    ];
    for (result, want) in cases {
        assert_eq!(reason_of(&result).as_deref(), want);
    }
}

#[test]
fn the_same_error_of_many_repositories_is_one_problem_with_their_count() {
    let errors: Vec<String> = (0..22)
        .map(|i| format!("acme/r{i}: GET /repos/acme/r{i}: HTTP 401 invalid token"))
        .collect();
    let refs: Vec<&str> = errors.iter().map(String::as_str).collect();
    let mut problems = BTreeMap::new();
    track(&mut problems, &pass(10, &refs), 100);
    track(&mut problems, &pass(20, &refs), 100);
    assert_eq!(problems.len(), 1);
    let p = problems.values().next().unwrap();
    assert_eq!(p.passes, 2);
    assert!(
        p.text.contains("HTTP 401 invalid token (22 repositories"),
        "{}",
        p.text
    );
}

#[test]
fn one_server_error_is_not_a_problem_until_it_repeats() {
    let e = "acme/x: GET /repos/acme/x: HTTP 503 No server is currently available";
    let mut problems = BTreeMap::new();
    track(&mut problems, &pass(10, &[e]), 100);
    assert!(problem_rows(&problems, Some(10)).is_empty());
    track(&mut problems, &pass(20, &[e]), 100);
    track(&mut problems, &pass(30, &[e]), 100);
    assert_eq!(problem_rows(&problems, Some(30)).len(), 1);
}

#[test]
fn the_summary_counts_what_is_stuck_what_was_done_and_what_is_open() {
    let mut actions = VecDeque::new();
    for (outcome, what) in [
        ("did", "add the label \"needs-owner\""),
        ("did", "queue it"),
        ("failed", "queue it"),
    ] {
        actions.push_back(ActionRecord {
            at: 90_000,
            repo: "a/b".into(),
            number: 1,
            url: String::new(),
            what: what.into(),
            outcome: outcome.into(),
            to: None,
            reason: None,
        });
    }
    let pull = PullRow {
        number: 1,
        title: "t".into(),
        url: String::new(),
        class: "red".into(),
        since: Some(1),
    };
    let attention = [Attention {
        repo: "a/b",
        pull: &pull,
        last: None,
    }];
    let passes: VecDeque<PassRecord> = [pass(99_000, &["a/b: boom"])].into();
    let mut problems = BTreeMap::new();
    track(&mut problems, &passes[0], 100);
    let html = summary(&attention, &actions, &passes, &problems, 100_000);
    assert!(html.contains("red 1"), "{html}");
    assert!(html.contains("2 done"), "{html}");
    assert!(html.contains("1 failed, 1 handed to a person"), "{html}");
    assert!(html.contains("1 of 3 failed"), "{html}");
    assert!(
        summary(&[], &VecDeque::new(), &VecDeque::new(), &BTreeMap::new(), 0)
            .contains("no pass yet")
    );
}

#[test]
fn the_digest_groups_what_is_stuck_by_repository_and_says_what_was_done() {
    let pull = |n: u64, class: &str| PullRow {
        number: n,
        title: format!("title {n}"),
        url: format!("https://x/{n}"),
        class: class.into(),
        since: Some(1),
    };
    let (a, b) = (pull(1, "red"), pull(2, "conflict"));
    let attention = [
        Attention {
            repo: "acme/b",
            pull: &b,
            last: None,
        },
        Attention {
            repo: "acme/a",
            pull: &a,
            last: None,
        },
    ];
    let mut actions = VecDeque::new();
    actions.push_back(ActionRecord {
        at: 90_000,
        repo: "acme/a".into(),
        number: 1,
        url: String::new(),
        what: "queue it".into(),
        outcome: "did".into(),
        to: None,
        reason: None,
    });
    let text = digest_text(&attention, &actions, &BTreeMap::new(), 100_000);
    assert!(text.contains("2 pull request(s) stuck"), "{text}");
    assert!(
        text.find("acme/a").unwrap() < text.find("acme/b").unwrap(),
        "{text}"
    );
    assert!(text.contains("#2 title 2 - conflict"), "{text}");
    assert!(text.contains("1 done, 0 failed"), "{text}");
    assert!(digest_text(&[], &VecDeque::new(), &BTreeMap::new(), 0).contains("Nothing is stuck."));
    // Open problems are listed; a lone server error is not one yet.
    let mut problems = BTreeMap::new();
    track(
        &mut problems,
        &pass(10, &["acme/x: GET /repos/acme/x: HTTP 404 Not Found"]),
        100,
    );
    track(
        &mut problems,
        &pass(10, &["acme/y: GET /repos/acme/y: HTTP 503 down"]),
        100,
    );
    let text = digest_text(&[], &VecDeque::new(), &problems, 20);
    assert!(
        text.contains("1 open problem(s)") && text.contains("404"),
        "{text}"
    );
    assert!(!text.contains("503"), "{text}");
}

#[test]
fn needs_owner_section_renders_current_owner_rows() {
    use crate::stats::OwnerRow;

    let empty = super::owner_section(&[], 10_000);
    assert!(empty.contains("<h2>Needs owner</h2>"));
    assert!(empty.contains("nothing needs you"));

    let one = vec![OwnerRow {
        repo: "acme/app".into(),
        number: 7,
        title: "fix: & <title>".into(),
        url: "https://github.com/acme/app/pull/7".into(),
        class: "red".into(),
        reason: "repair failed: <runner> & no branch session resolved it".into(),
        since: 9_700,
    }];
    let rendered = super::owner_section(&one, 10_000);
    assert!(rendered.contains("acme/app#7"));
    assert!(rendered.contains("fix: &amp; &lt;title&gt;"));
    assert!(rendered.contains("<td>red</td>"));
    assert!(rendered.contains("repair failed: &lt;runner&gt; &amp; no branch session resolved it"));
    assert!(rendered.contains("5 min"));
    assert!(rendered.contains("href=\"https://github.com/acme/app/pull/7\""));

    let several = vec![
        one[0].clone(),
        OwnerRow {
            repo: "acme/other".into(),
            number: 9,
            title: "thread review".into(),
            url: "https://github.com/acme/other/pull/9".into(),
            class: "threads".into(),
            reason: "no automatic fix".into(),
            since: 9_000,
        },
    ];
    let rendered = super::owner_section(&several, 10_000);
    assert!(rendered.contains("acme/app#7"));
    assert!(rendered.contains("acme/other#9"));
    assert!(rendered.contains("16 min"));
}
