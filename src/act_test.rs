//! Tests of `act.rs`: plans from decisions, and writing through a fake.

use std::cell::RefCell;

use super::*;
use crate::mainline::MainInput;
use crate::model::tests::{check, pull};
use crate::model::{Mergeable, Queue};

const T: Time = 1_800_000_000;
const LATER: Time = T + 7200;
const ALL: Abilities = Abilities {
    queue: true,
    rerun: true,
};

fn plan_now(pr: &PullRequest, can: Abilities) -> Vec<Write> {
    let config = Config::default();
    let decision = decide(pr, &Default::default(), LATER, &config);
    plan(pr, &decision, can, &config, LATER)
}

fn not_queued() -> PullRequest {
    let mut pr = pull(T);
    pr.queue = Queue::NotQueued;
    pr
}

fn infra_failure() -> PullRequest {
    let mut pr = not_queued();
    let mut lost = check("test", CheckState::Failure, Some(T + 100));
    lost.infrastructure = true;
    lost.log_ref = Some("41".into());
    pr.checks = vec![lost];
    pr
}

fn comment_of(writes: &[Write]) -> &str {
    writes
        .iter()
        .find_map(|w| match w {
            Write::Comment { body, .. } => Some(body.as_str()),
            _ => None,
        })
        .expect("a comment")
}

#[test]
fn a_green_pull_request_that_nobody_queued_is_queued_at_its_head() {
    assert_eq!(
        plan_now(&not_queued(), ALL),
        vec![Write::Queue {
            number: 7,
            head: "h1".into(),
            method: "squash".into()
        }]
    );
}

#[test]
fn where_queueing_is_not_safe_or_not_needed_a_person_is_told_instead() {
    let cannot = Abilities {
        queue: false,
        rerun: true,
    };
    let writes = plan_now(&not_queued(), cannot);
    assert_eq!(
        writes[0],
        Write::Label {
            number: 7,
            label: "lineworker: needs a person".into()
        }
    );
    assert!(comment_of(&writes).contains("cannot put it into a merge queue"));
    // GitHub would merge it as it is: lineworker does not merge, and does not queue.
    let mut ready = not_queued();
    ready.merge_ready = true;
    let writes = plan_now(&ready, ALL);
    assert!(!writes.iter().any(|w| matches!(w, Write::Queue { .. })));
    assert!(comment_of(&writes).contains("lineworker does not merge"));
    // The comment names the class the pull request is in.
    let mut removed = not_queued();
    removed.queue = Queue::Removed {
        at: T + 100,
        head: "h1".into(),
        reason: crate::model::RemovalReason::FailedCheck,
        failure: None,
    };
    let main = crate::mainline::MainState {
        red_cleared_at: Some(T + 200),
        ..Default::default()
    };
    let config = Config::default();
    let decision = decide(&removed, &main, LATER, &config);
    assert_eq!(decision, Decision::Act(Action::Queue));
    let writes = plan(&removed, &decision, cannot, &config, LATER);
    assert!(
        comment_of(&writes).contains("removed from the queue for"),
        "{writes:?}"
    );
}

#[test]
fn an_infrastructure_failure_is_recorded_then_rerun() {
    let writes = plan_now(&infra_failure(), ALL);
    assert_eq!(writes.len(), 2);
    let body = comment_of(&writes);
    assert!(
        body.starts_with("<!-- lineworker: rerun head=h1 -->\n"),
        "{body}"
    );
    assert!(body.contains("`test`"), "{body}");
    assert_eq!(
        writes[1],
        Write::Rerun {
            number: 7,
            head: "h1".into(),
            checks: vec![Rerun {
                name: "test".into(),
                log_ref: "41".into()
            }]
        }
    );
    // The marker is what the next run reads back: no second rerun of the same head.
    let mut again = infra_failure();
    again.history = crate::markers::history([(body, LATER)]);
    assert!(
        !plan_now(&again, ALL)
            .iter()
            .any(|w| matches!(w, Write::Rerun { .. }))
    );
}

#[test]
fn a_rerun_the_forge_cannot_do_goes_to_a_person() {
    let no_rerun = Abilities {
        queue: true,
        rerun: false,
    };
    let body = comment_of(&plan_now(&infra_failure(), no_rerun)).to_string();
    assert!(body.contains("cannot rerun"), "{body}");
    // Nor a check without a job to rerun (a commit status).
    let mut status = infra_failure();
    status.checks[0].log_ref = None;
    assert!(comment_of(&plan_now(&status, ALL)).contains("cannot rerun"));
}

#[test]
fn what_needs_a_repair_is_handed_to_a_person_once_per_head() {
    let mut pr = pull(T);
    pr.mergeable = Mergeable::Conflict;
    let writes = plan_now(&pr, ALL);
    let body = comment_of(&writes);
    assert!(
        body.starts_with("<!-- lineworker: handed head=h1 -->\n"),
        "{body}"
    );
    assert!(body.contains("conflict for 2 h"), "{body}");
    assert!(body.contains("needs a model"), "{body}");
    // The next run reads the marker back and writes nothing for this head.
    pr.history = crate::markers::history([(body, LATER)]);
    assert_eq!(plan_now(&pr, ALL), vec![]);
    // A new head starts over.
    pr.head = "h2".into();
    assert_eq!(plan_now(&pr, ALL).len(), 2);
}

#[test]
fn moving_skipped_and_waiting_pull_requests_get_nothing() {
    let config = Config::default();
    let mut draft = not_queued();
    draft.draft = true;
    for pr in [pull(T), draft] {
        let decision = decide(&pr, &Default::default(), LATER, &config);
        assert_eq!(plan(&pr, &decision, ALL, &config, LATER), vec![]);
    }
    let fresh = not_queued();
    let decision = decide(&fresh, &Default::default(), T + 60, &config);
    assert_eq!(plan(&fresh, &decision, ALL, &config, T + 60), vec![]);
    let notify = Decision::Act(Action::NotifyAuthor {
        class: Class::Conflict,
    });
    assert_eq!(plan(&fresh, &notify, ALL, &config, LATER), vec![]);
}

/// Records writes, and fails the ones it is told to.
#[derive(Default)]
struct Fake {
    done: RefCell<Vec<Write>>,
    fail_labels: bool,
}

impl Writer for Fake {
    fn write(&self, _repo: &str, write: &Write) -> Result<(), String> {
        if self.fail_labels && matches!(write, Write::Label { .. }) {
            return Err("HTTP 403".into());
        }
        self.done.borrow_mut().push(write.clone());
        Ok(())
    }

    fn can_rerun(&self) -> bool {
        true
    }
}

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
    })
}

#[test]
fn without_apply_nothing_is_written() {
    let writer = Fake::default();
    let out = run(
        &repo(vec![not_queued()]),
        &writer,
        false,
        "acme/shop",
        LATER,
        &Config::default(),
    )
    .unwrap();
    assert!(
        out.contains("#7: would put it into the merge queue\n"),
        "{out}"
    );
    assert!(writer.done.borrow().is_empty());
}

#[test]
fn with_apply_the_plan_is_written_and_a_failure_stops_the_rest() {
    let writer = Fake::default();
    let mut conflict = pull(T);
    conflict.number = 8;
    conflict.mergeable = Mergeable::Conflict;
    let out = run(
        &repo(vec![not_queued(), conflict.clone()]),
        &writer,
        true,
        "acme/shop",
        LATER,
        &Config::default(),
    )
    .unwrap();
    assert!(
        out.contains("#7: did put it into the merge queue\n"),
        "{out}"
    );
    assert!(
        out.contains("#8: did add the label \"lineworker: needs a person\"; comment "),
        "{out}"
    );
    assert_eq!(writer.done.borrow().len(), 3);

    // The label fails: the comment, which records the hand-off, is not written either.
    let failing = Fake {
        fail_labels: true,
        ..Fake::default()
    };
    let out = run(
        &repo(vec![conflict]),
        &failing,
        true,
        "acme/shop",
        LATER,
        &Config::default(),
    )
    .unwrap();
    assert!(out.contains("failed: HTTP 403"), "{out}");
    assert!(failing.done.borrow().is_empty());
}

#[test]
fn a_quiet_repository_says_so() {
    let out = run(
        &repo(vec![pull(T)]),
        &Fake::default(),
        false,
        "acme/shop",
        LATER,
        &Config::default(),
    )
    .unwrap();
    assert!(out.ends_with("nothing to write\n"), "{out}");
}
