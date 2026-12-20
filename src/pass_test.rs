//! Tests of `pass.rs` with a fake forge and a fake executor: the planner writes nothing, the
//! executor is handed what was planned, and the store sees what was done.

use std::cell::RefCell;

use super::*;
use crate::act::Write;
use crate::executor::{Done, Executor, Refused};
use crate::forge::Snapshot;
use crate::mainline::MainInput;
use crate::model::tests::pull;
use crate::model::{Mergeable, Queue};
use crate::notify::Sent;
use crate::store::MemoryStore;

const T: Time = 1_800_000_000;
const LATER: Time = T + 7200;

struct Repo(Snapshot);

impl Forge for Repo {
    fn snapshot(&self, _repo: &str) -> Result<Snapshot, String> {
        Ok(self.0.clone())
    }
}

fn repo(pulls: Vec<PullRequest>) -> Repo {
    Repo(Snapshot {
        repo: "acme/shop".into(),
        default_branch: "main".into(),
        pulls,
        main: MainInput::default(),
        can_queue: true,
        warnings: vec![],
    })
}

fn green() -> PullRequest {
    let mut pr = pull(T);
    pr.queue = Queue::NotQueued;
    pr
}

fn conflict(number: u64) -> PullRequest {
    let mut pr = pull(T);
    pr.number = number;
    pr.head = format!("h{number}");
    pr.head_branch = format!("fix/{number}");
    pr.url = format!("https://github.com/acme/shop/pull/{number}");
    pr.mergeable = Mergeable::Conflict;
    pr
}

struct SessionLookup {
    answer: Result<Option<String>, String>,
    asked: RefCell<Vec<(String, String)>>,
}

impl SessionLookup {
    fn with(answer: Result<Option<&str>, &str>) -> Self {
        Self {
            answer: answer
                .map(|session| session.map(str::to_string))
                .map_err(str::to_string),
            asked: RefCell::default(),
        }
    }
}

impl crate::notify::Notifier for SessionLookup {
    fn working_session(&self, project: &str, branch: &str) -> Result<Option<String>, String> {
        self.asked
            .borrow_mut()
            .push((project.into(), branch.into()));
        self.answer.clone()
    }

    fn notice(&self, _notice: &crate::notify::Notice) -> Result<Sent, String> {
        Ok(Sent::Nobody)
    }
}

/// An executor that records what it is given and can refuse.
#[derive(Default)]
struct Recording {
    got: RefCell<Vec<Vec<Write>>>,
    refuse: bool,
}

impl Executor for Recording {
    fn run<'a>(&self, _repo: &str, writes: &'a [Write]) -> Result<Done, Refused<'a>> {
        self.got.borrow_mut().push(writes.to_vec());
        if self.refuse {
            return Err(Refused {
                done: (vec![], 0),
                write: &writes[0],
                error: "HTTP 500".into(),
            });
        }
        Ok((vec!["did it".into()], 0))
    }
    fn can_rerun(&self) -> bool {
        true
    }
    fn notice(&self, _notice: &crate::notify::Notice) -> Result<Sent, String> {
        Ok(Sent::Nobody)
    }
}

#[test]
fn the_planner_finds_the_work_and_writes_nothing() {
    let planned = plan(
        &repo(vec![green()]),
        None,
        "acme/shop",
        LATER,
        &Config::default(),
        true,
    )
    .unwrap();
    assert_eq!(planned.items.len(), 1);
    assert!(
        matches!(&planned.items[0], Item::Pull { pr, writes } if pr.number == 7 && !writes.is_empty())
    );
}

#[test]
fn a_fake_forge_populates_live_owner_rows_with_digest_off_and_clears_resolved_pulls() {
    let repo_name = "acme/needs-owner-test";
    let mut handed = conflict(7);
    handed.head_repo = Some(repo_name.into());
    handed.history.handed.push(crate::model::Handed {
        head: handed.head.clone(),
        class: Some("conflict".into()),
    });
    let config = Config {
        notify: Some(crate::decide::NotifyTo {
            project: "shop".into(),
            repo: repo_name.into(),
        }),
        owner_digest: false,
        ..Config::default()
    };
    let notifier = SessionLookup::with(Ok(Some("dev-1")));
    plan_with(
        &Repo(Snapshot {
            repo: repo_name.into(),
            default_branch: "main".into(),
            pulls: vec![handed],
            main: MainInput::default(),
            can_queue: true,
            warnings: vec![],
        }),
        Some(&notifier),
        repo_name,
        LATER,
        &config,
        true,
        None,
        Portfolio::Off,
    )
    .unwrap();
    let owners = crate::stats::global()
        .repo(repo_name)
        .unwrap()
        .owners
        .clone();
    assert_eq!(owners.len(), 1);
    assert_eq!(owners[0].repo, repo_name);
    assert_eq!(owners[0].number, 7);
    assert!(owners[0].reason.contains("conflict"));
    assert!(owners[0].reason.contains("active branch session"));
    assert!(!owners[0].reason.contains("dev-1"));
    assert_eq!(
        notifier.asked.borrow().as_slice(),
        [("shop".into(), "fix/7".into())]
    );

    plan_with(
        &Repo(Snapshot {
            repo: repo_name.into(),
            default_branch: "main".into(),
            pulls: vec![green()],
            main: MainInput::default(),
            can_queue: true,
            warnings: vec![],
        }),
        None,
        repo_name,
        LATER + 1,
        &config,
        true,
        None,
        Portfolio::Off,
    )
    .unwrap();
    assert!(
        crate::stats::global()
            .repo(repo_name)
            .unwrap()
            .owners
            .is_empty()
    );
}

#[test]
fn owner_rows_show_no_session_and_lookup_errors_from_the_fake_notifier() {
    for (suffix, answer, expected) in [
        ("none", Ok(None), "no active branch session"),
        (
            "error",
            Err("session service down"),
            "branch-session lookup failed: session service down",
        ),
    ] {
        let repo_name = format!("acme/owner-session-{suffix}");
        let mut handed = conflict(7);
        handed.head_repo = Some(repo_name.clone());
        handed.history.handed.push(crate::model::Handed {
            head: handed.head.clone(),
            class: Some("conflict".into()),
        });
        let config = Config {
            notify: Some(crate::decide::NotifyTo {
                project: "shop".into(),
                repo: repo_name.clone(),
            }),
            ..Config::default()
        };
        let notifier = SessionLookup::with(answer);
        plan_with(
            &Repo(Snapshot {
                repo: repo_name.clone(),
                default_branch: "main".into(),
                pulls: vec![handed],
                main: MainInput::default(),
                can_queue: true,
                warnings: vec![],
            }),
            Some(&notifier),
            &repo_name,
            LATER,
            &config,
            true,
            None,
            Portfolio::Off,
        )
        .unwrap();
        let row = crate::stats::global().repo(&repo_name).unwrap().owners[0].clone();
        assert!(row.reason.contains(expected), "{}", row.reason);
        assert_eq!(notifier.asked.borrow().len(), 1);
    }
}

#[test]
fn owner_rows_explain_unconfigured_or_fork_session_lookup_without_querying() {
    for (suffix, configured, fork, expected) in [
        ("off", false, false, "session lookup not configured"),
        ("fork", true, true, "fork: session lookup skipped"),
    ] {
        let repo_name = format!("acme/owner-session-skip-{suffix}");
        let mut handed = conflict(7);
        handed.head_repo = Some(if fork {
            "outside/fork".into()
        } else {
            repo_name.clone()
        });
        handed.history.handed.push(crate::model::Handed {
            head: handed.head.clone(),
            class: Some("conflict".into()),
        });
        let config = Config {
            notify: configured.then(|| crate::decide::NotifyTo {
                project: "shop".into(),
                repo: repo_name.clone(),
            }),
            ..Config::default()
        };
        let notifier = SessionLookup::with(Ok(Some("dev-1")));
        plan_with(
            &Repo(Snapshot {
                repo: repo_name.clone(),
                default_branch: "main".into(),
                pulls: vec![handed],
                main: MainInput::default(),
                can_queue: true,
                warnings: vec![],
            }),
            Some(&notifier),
            &repo_name,
            LATER,
            &config,
            true,
            None,
            Portfolio::Off,
        )
        .unwrap();
        let row = crate::stats::global().repo(&repo_name).unwrap().owners[0].clone();
        assert!(row.reason.contains(expected), "{}", row.reason);
        assert!(notifier.asked.borrow().is_empty());
    }
}

#[test]
fn a_dry_run_never_reaches_the_executor_or_the_store() {
    let (exec, store) = (Recording::default(), MemoryStore::default());
    let out = run(
        &repo(vec![green()]),
        &exec,
        None,
        &store,
        false,
        "acme/shop",
        LATER,
        &Config::default(),
    )
    .unwrap();
    assert!(
        out.report.contains("would put it into the merge queue"),
        "{}",
        out.report
    );
    assert!(exec.got.borrow().is_empty());
    assert_eq!(store.used("acme/shop#7:writes", 0), Ok(0));
}

#[test]
fn an_applied_run_hands_the_plan_to_the_executor_and_records_it() {
    let (exec, store) = (Recording::default(), MemoryStore::default());
    let out = run(
        &repo(vec![green()]),
        &exec,
        None,
        &store,
        true,
        "acme/shop",
        LATER,
        &Config::default(),
    )
    .unwrap();
    assert_eq!(exec.got.borrow().len(), 1);
    assert!(
        out.report.contains("#7: did it\n") && out.failures == 0,
        "{}",
        out.report
    );
    assert_eq!(store.used("acme/shop#7:writes", LATER), Ok(1));
}

#[test]
fn a_refusal_is_a_failure_and_is_not_recorded() {
    let (exec, store) = (
        Recording {
            refuse: true,
            ..Default::default()
        },
        MemoryStore::default(),
    );
    let out = run(
        &repo(vec![green()]),
        &exec,
        None,
        &store,
        true,
        "acme/shop",
        LATER,
        &Config::default(),
    )
    .unwrap();
    assert!(out.failures >= 1);
    assert!(
        out.report
            .contains("#7: failed to put it into the merge queue: HTTP 500"),
        "{}",
        out.report
    );
    assert_eq!(store.used("acme/shop#7:writes", 0), Ok(0));
}

#[test]
fn a_write_is_named_by_its_kind_and_a_record_by_its_marker() {
    let comment = |body: &str| Write::Comment {
        number: 7,
        body: body.into(),
    };
    assert_eq!(
        action_of(&Write::Label {
            number: 7,
            label: "x".into()
        }),
        "label"
    );
    assert_eq!(
        action_of(&comment("<!-- lineworker: handed head=a class=red -->\nx")),
        "record_handed"
    );
    assert_eq!(
        action_of(&comment("<!-- lineworker: notified head=a -->")),
        "record_notified"
    );
    assert_eq!(action_of(&comment("hello")), "comment");
}

#[test]
fn a_pass_counts_pull_requests_by_class_and_the_actions_it_plans_and_does() {
    let snapshot = Repo(Snapshot {
        repo: "metrics-test/classes".into(),
        ..repo(vec![green(), pull(T)]).0
    });
    let before = |outcome: &str| {
        crate::metrics::global_sum(
            "lineworker_actions_total",
            &[("action", "queue"), ("outcome", outcome)],
        )
    };
    let (planned0, done0) = (before("planned"), before("done"));
    run(
        &snapshot,
        &Recording::default(),
        None,
        &MemoryStore::default(),
        true,
        "metrics-test/classes",
        LATER,
        &Config::default(),
    )
    .unwrap();
    // One green pull request is stuck as not-queued, the other is healthy; zeros are staged too.
    let staged = |class| crate::metrics::staged_pull_requests("metrics-test/classes", class);
    assert_eq!(staged("not-queued"), Some(1));
    assert_eq!(staged("conflict"), Some(0));
    assert!(before("planned") > planned0);
    assert!(before("done") > done0);
}

#[test]
fn a_pass_collects_multiple_owner_stage_pulls_without_per_pull_notices() {
    let exec = Recording::default();
    let store = MemoryStore::default();
    let mut pending = crate::owner_digest::Pending::default();
    let config = Config {
        notify: Some(crate::decide::NotifyTo {
            project: "shop".into(),
            repo: "acme/shop".into(),
        }),
        owner_digest: true,
        ..Config::default()
    };

    let out = run_with_pending(
        &repo(vec![conflict(7), conflict(8)]),
        &exec,
        None,
        &store,
        true,
        "acme/shop",
        LATER,
        &config,
        None,
        Some(&mut pending),
    )
    .unwrap();

    let entries = pending.snapshot();
    assert_eq!(entries.len(), 2, "{}", out.report);
    assert_eq!(entries.iter().map(|e| e.number).collect::<Vec<_>>(), [7, 8]);
    assert!(
        entries
            .iter()
            .all(|e| e.link.starts_with("https://github.com/"))
    );
    assert!(
        exec.got
            .borrow()
            .iter()
            .flatten()
            .all(|write| { !matches!(write, Write::Notice { .. } | Write::OwnerDigest(_)) })
    );
}

#[test]
fn a_failed_handover_does_not_add_its_pull_to_the_owner_digest() {
    let exec = Recording {
        refuse: true,
        ..Recording::default()
    };
    let store = MemoryStore::default();
    let mut pending = crate::owner_digest::Pending::default();
    let config = Config {
        notify: Some(crate::decide::NotifyTo {
            project: "shop".into(),
            repo: "acme/shop".into(),
        }),
        ..Config::default()
    };

    let out = run_with_pending(
        &repo(vec![conflict(7)]),
        &exec,
        None,
        &store,
        true,
        "acme/shop",
        LATER,
        &config,
        None,
        Some(&mut pending),
    )
    .unwrap();

    assert!(pending.snapshot().is_empty(), "{}", out.report);
}

#[test]
fn a_decision_names_its_class_for_metrics() {
    use crate::classify::{Class, SkipReason};
    use crate::decide::{Action, Decision};
    assert_eq!(Decision::Nothing.class_label(), "healthy");
    assert_eq!(Decision::Skip(SkipReason::Draft).class_label(), "skipped");
    assert_eq!(Decision::Act(Action::Queue).class_label(), "not-queued");
    assert_eq!(
        Decision::Act(Action::RepairConflict).class_label(),
        "conflict"
    );
    assert_eq!(
        Decision::Act(Action::NotifyAuthor {
            class: Class::Red,
            then: Box::new(Decision::Nothing)
        })
        .class_label(),
        "red"
    );
}

#[test]
fn the_writes_before_a_refusal_are_counted_as_done() {
    let writes = vec![
        Write::Label {
            number: 1,
            label: "partial-test".into(),
        },
        Write::Queue {
            number: 1,
            head: "h".into(),
            method: "squash".into(),
        },
    ];
    let sum = |action: &str, outcome: &str| {
        crate::metrics::global_sum(
            "lineworker_actions_total",
            &[("action", action), ("outcome", outcome)],
        )
    };
    let (done0, refused0) = (sum("label", "done"), sum("queue", "refused"));
    count_batch(
        &writes,
        &Err(Refused {
            done: (vec!["did add the label \"partial-test\"".into()], 0),
            write: &writes[1],
            error: "HTTP 500".into(),
        }),
    );
    assert!(sum("label", "done") > done0);
    assert!(sum("queue", "refused") > refused0);
}

#[test]
fn the_page_learns_the_stuck_pull_requests_and_why_a_write_failed() {
    let snapshot = Repo(Snapshot {
        repo: "stats-test/reason".into(),
        ..repo(vec![green()]).0
    });
    let exec = Recording {
        refuse: true,
        ..Default::default()
    };
    run(
        &snapshot,
        &exec,
        None,
        &MemoryStore::default(),
        true,
        "stats-test/reason",
        LATER,
        &Config::default(),
    )
    .unwrap();
    let stats = crate::stats::global();
    let pulls = &stats.repo("stats-test/reason").unwrap().pulls;
    assert_eq!(pulls.len(), 1);
    assert_eq!(
        (pulls[0].number, pulls[0].class.as_str()),
        (7, "not-queued")
    );
    assert!(pulls[0].since.is_some());
    let action = stats
        .actions()
        .iter()
        .rev()
        .find(|a| a.repo == "stats-test/reason")
        .unwrap();
    assert_eq!(action.outcome, "failed");
    // The fake refuses the hand-over too.
    assert_eq!(
        action.reason.as_deref(),
        Some("HTTP 500; then handing it over failed: HTTP 500")
    );
}
