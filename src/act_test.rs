//! Tests of `act.rs`: plans from decisions, and writing through a fake.

use std::cell::RefCell;

use super::*;
use crate::decide::{NotifyTo, decide};
use crate::forge::Snapshot;
use crate::mainline::MainInput;
use crate::model::tests::{check, pull};
use crate::model::{Mergeable, Queue};
use crate::notify::{Notice, Notifier, Reason, Sent, To};

const T: Time = 1_800_000_000;
const LATER: Time = T + 7200;
const ALL: Abilities = Abilities {
    queue: true,
    rerun: true,
};

fn plan_now(pr: &PullRequest, can: Abilities) -> Vec<Write> {
    let mut config = Config::default();
    config.rules.review_bots = vec!["kilo-code-bot".into()];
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
        writes[1],
        Write::Label {
            number: 7,
            label: "needs-owner".into()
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
        body.starts_with("<!-- lineworker: handed head=h1 class=conflict -->\n"),
        "{body}"
    );
    assert!(body.contains("conflict for 2 h"), "{body}");
    assert!(
        body.contains(
            "repairing it needs a model, and model repair is not set up for this repository \
             ([repository.repair.model])"
        ),
        "{body}"
    );
    assert!(!body.contains("does not run"), "{body}");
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
    assert_eq!(
        plan(&fresh, &decision, ALL, &config, T + 60),
        vec![Write::Queue {
            number: 7,
            head: "h1".into(),
            method: "squash".into()
        }]
    );
    let notify = Decision::Act(Action::NotifyAuthor {
        class: Class::Conflict,
        then: Box::new(Decision::Act(Action::RepairConflict)),
    });
    assert_eq!(plan(&fresh, &notify, ALL, &config, LATER), vec![]);
}

/// Records writes, and fails the ones it is told to.
#[derive(Default)]
struct Fake {
    done: RefCell<Vec<Write>>,
    fail_labels: bool,
    fail_queue: bool,
    fail_comments: bool,
    /// The repository has no label and the token may not create it.
    no_label: bool,
}

impl Writer for Fake {
    fn write(&self, repo: &str, write: &Write) -> Result<(), String> {
        match write {
            Write::Label { .. } if self.fail_labels => return Err("HTTP 403".into()),
            Write::Label { label, .. } if self.no_label => {
                return Err(config_problem(&format!(
                    "{repo} has no label {label:?} and the token may not create it"
                )));
            }
            Write::Comment { .. } if self.fail_comments => return Err("HTTP 502".into()),
            Write::Queue { .. } if self.fail_queue => {
                return Err("Merge method squash is not allowed".into());
            }
            _ => {}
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
        warnings: vec!["#9: review threads not read: x".into()],
    })
}

fn run_with(writer: &Fake, apply: bool, pulls: Vec<PullRequest>) -> Outcome {
    run(
        &repo(pulls),
        writer,
        None,
        apply,
        "acme/shop",
        LATER,
        &Config::default(),
    )
    .unwrap()
}

#[test]
fn without_apply_nothing_is_written() {
    let writer = Fake::default();
    let out = run_with(&writer, false, vec![not_queued()]);
    assert!(
        out.report
            .contains("#7: would put it into the merge queue\n"),
        "{}",
        out.report
    );
    assert!(writer.done.borrow().is_empty());
    assert_eq!(out.failures, 0);
}

#[test]
fn with_apply_the_plan_is_written() {
    let writer = Fake::default();
    let mut conflict = pull(T);
    conflict.number = 8;
    conflict.mergeable = Mergeable::Conflict;
    let out = run_with(&writer, true, vec![not_queued(), conflict]);
    assert!(
        out.report
            .contains("#7: did put it into the merge queue\n#8: did comment "),
        "{}",
        out.report
    );
    assert!(
        out.report.contains("; did add the label \"needs-owner\"\n"),
        "{}",
        out.report
    );
    assert_eq!((writer.done.borrow().len(), out.failures), (3, 0));
}

#[test]
fn a_refused_label_does_not_keep_the_person_from_being_told() {
    let mut conflict = pull(T);
    conflict.mergeable = Mergeable::Conflict;
    let failing = Fake {
        fail_labels: true,
        ..Fake::default()
    };
    let out = run_with(&failing, true, vec![conflict]);
    assert!(
        out.report.contains(
            "#7: did comment \"**lineworker** needs a person here: conflict for 2 h; repairing it \
             needs a model, and model repair is not set up for this repository \
             ([repository.repair.model]).\"; failed to add the \
             label \"needs-owner\": HTTP 403\n"
        ),
        "{}",
        out.report
    );
    assert_eq!(out.failures, 1);
    assert!(matches!(
        failing.done.borrow().as_slice(),
        [Write::Comment { .. }]
    ));
}

#[test]
fn a_refused_queue_is_handed_to_a_person_once() {
    let failing = Fake {
        fail_queue: true,
        ..Fake::default()
    };
    let out = run_with(&failing, true, vec![not_queued()]);
    assert_eq!(out.failures, 1);
    let done = failing.done.borrow();
    let body = comment_of(&done);
    assert!(
        body.contains("the forge refused: Merge method squash is not allowed"),
        "{body}"
    );
    // Read back on the next run, the hand-off stops the retries of the queue.
    let mut handed = not_queued();
    handed.history = crate::markers::history([(body, LATER)]);
    assert_eq!(plan_now(&handed, ALL), vec![]);
}

#[test]
fn a_refused_record_stops_the_writes_that_depend_on_it() {
    // The record of a rerun is what keeps it from being tried again: without it, no rerun.
    let failing = Fake {
        fail_comments: true,
        ..Fake::default()
    };
    let out = run_with(&failing, true, vec![infra_failure()]);
    assert!(failing.done.borrow().is_empty(), "{}", out.report);
    assert_eq!(out.failures, 1);
    assert!(
        out.report.contains("#7: failed to comment ") && out.report.ends_with(": HTTP 502\n"),
        "{}",
        out.report
    );
}

#[test]
fn a_missing_label_does_not_send_an_owner_notice() {
    let bus = Bus::with(Ok(None), Sent::Owner);
    let writer = Fake {
        no_label: true,
        ..Fake::default()
    };
    let out = run_told(&writer, &bus, true, vec![conflict()]);
    assert!(
        matches!(writer.done.borrow().as_slice(), [Write::Comment { .. }]),
        "{}",
        out.report
    );
    assert!(bus.sent.borrow().is_empty(), "{}", out.report);
    assert!(
        out.report.contains("#7: did comment ") && !out.report.contains("tried to"),
        "{}",
        out.report
    );
}

#[test]
fn a_label_the_configuration_lacks_is_reported_once_per_repository() {
    let writer = Fake {
        no_label: true,
        ..Fake::default()
    };
    let reported = crate::store::Reported::new();
    let writes = plan_now(&conflict(), ALL);
    let (first, failed) = execute(&writer, None, &reported, "acme/shop", &writes).unwrap();
    assert_eq!(failed, 1, "{first:?}");
    assert_eq!(
        first[1],
        "failed to add the label \"needs-owner\": config: acme/shop has no label \
         \"needs-owner\" and the token may not create it"
    );
    // The next pass, or the next pull request: said, not failed again.
    let (again, failed) = execute(&writer, None, &reported, "acme/shop", &writes).unwrap();
    assert_eq!(failed, 0, "{again:?}");
    assert_eq!(
        again[1],
        "left out the label \"needs-owner\" (a configuration problem reported before)"
    );
    // Another repository is another configuration.
    let (_, failed) = execute(&writer, None, &reported, "acme/other", &writes).unwrap();
    assert_eq!(failed, 1);
    // Through a whole run, the process-wide record says it once too.
    let mut repo = repo(vec![conflict()]);
    repo.0.repo = "acme/label-once".into();
    let pass = || {
        run(
            &repo,
            &writer,
            None,
            true,
            "acme/label-once",
            LATER,
            &Config::default(),
        )
        .unwrap()
    };
    assert_eq!(pass().failures, 1);
    let second = pass();
    assert_eq!(second.failures, 0, "{}", second.report);
    assert!(
        second.report.contains("left out the label"),
        "{}",
        second.report
    );
}

#[test]
fn a_quiet_repository_says_so() {
    let out = run_with(&Fake::default(), false, vec![pull(T)]);
    assert!(out.report.ends_with("nothing to write\n"), "{}", out.report);
}

#[test]
fn a_hand_off_holds_for_its_class_only() {
    // Handed while blocked by threads; the threads are resolved without a push.
    let mut pr = not_queued();
    pr.review_threads = vec![crate::model::ReviewThread {
        author: "kilo-code-bot".into(),
        resolved: false,
        created_at: None,
        ..Default::default()
    }];
    let writes = plan_now(&pr, ALL);
    let body = comment_of(&writes).to_string();
    assert!(body.contains("class=threads"), "{body}");
    pr.history = crate::markers::history([(body.as_str(), LATER)]);
    assert_eq!(plan_now(&pr, ALL), vec![]);
    pr.review_threads[0].resolved = true;
    assert!(matches!(
        plan_now(&pr, ALL).as_slice(),
        [Write::Queue { .. }]
    ));
}

// ------------------------------------------------------------------ the notifier

fn notifying() -> Config {
    Config {
        notify: Some(NotifyTo {
            project: "shop".into(),
            repo: "acme/shop".into(),
        }),
        owner_digest: true,
        main_red_enabled: true,
        ..Config::default()
    }
}

fn conflict_of_a_working_author() -> PullRequest {
    let mut pr = pull(T);
    pr.mergeable = Mergeable::Conflict;
    pr.author_session = Some("dev-2".into());
    pr.url = "https://github.com/acme/shop/pull/7".into();
    pr
}

#[test]
fn a_working_author_is_told_what_lineworker_will_do_and_when() {
    let config = notifying();
    let pr = conflict_of_a_working_author();
    let decision = decide(&pr, &Default::default(), LATER, &config);
    let writes = plan(&pr, &decision, ALL, &config, LATER);
    let Write::Notice {
        number: 7,
        notice,
        required: true,
    } = &writes[0]
    else {
        panic!("{writes:?}")
    };
    assert_eq!(notice.project, "shop");
    assert_eq!(notice.to, To::Session("dev-2".into()));
    assert_eq!(notice.pull, "acme/shop#7");
    assert_eq!(notice.head, "h1");
    assert_eq!(notice.reason, Reason::NotMerging);
    assert_eq!(
        notice.link.as_deref(),
        Some("https://github.com/acme/shop/pull/7")
    );
    assert!(notice.what.contains("conflict for 2 h"), "{}", notice.what);
    assert!(
        notice.why.contains("feat") || notice.why.contains("fix/something"),
        "{}",
        notice.why
    );
    // When: the wait ends 10 minutes later; what: this version hands a repair to a person.
    assert!(
        notice.why.contains(&crate::time::clock(LATER + 600)),
        "{}",
        notice.why
    );
    assert!(notice.why.contains("hand it to a person"), "{}", notice.why);
    // Then the record, which starts the wait.
    let body = comment_of(&writes);
    assert!(
        body.starts_with("<!-- lineworker: notified head=h1 -->\n"),
        "{body}"
    );
    assert_eq!(writes.len(), 2);
    let mut told = pr.clone();
    told.history = crate::markers::history([(body, LATER)]);
    let decision = decide(&told, &Default::default(), LATER + 60, &config);
    assert!(matches!(decision, Decision::Wait { .. }), "{decision:?}");
    assert_eq!(plan(&told, &decision, ALL, &config, LATER + 60), vec![]);
}

#[test]
fn a_green_pull_request_is_announced_as_queued_and_threads_as_handed() {
    let config = notifying();
    let mut pr = not_queued();
    pr.author_session = Some("dev-2".into());
    let decision = decide(&pr, &Default::default(), LATER, &config);
    let writes = plan(&pr, &decision, ALL, &config, LATER);
    let Write::Notice { notice, .. } = &writes[0] else {
        panic!("{writes:?}")
    };
    assert!(
        notice.why.contains("put it into the merge queue"),
        "{}",
        notice.why
    );
    assert_eq!(notice.link, None);
}

/// A fake notifier: who works on the branch, and the notices sent.
struct Bus {
    working: Result<Option<String>, String>,
    answer: Sent,
    refuse: Option<String>,
    asked: RefCell<Vec<(String, String)>>,
    sent: RefCell<Vec<Notice>>,
}

impl Bus {
    fn with(working: Result<Option<&str>, &str>, answer: Sent) -> Bus {
        Bus {
            working: working
                .map(|w| w.map(str::to_string))
                .map_err(str::to_string),
            answer,
            refuse: None,
            asked: RefCell::default(),
            sent: RefCell::default(),
        }
    }
}

impl Notifier for Bus {
    fn working_session(&self, project: &str, branch: &str) -> Result<Option<String>, String> {
        self.asked
            .borrow_mut()
            .push((project.into(), branch.into()));
        self.working.clone()
    }

    fn notice(&self, notice: &Notice) -> Result<Sent, String> {
        self.sent.borrow_mut().push(notice.clone());
        match &self.refuse {
            Some(e) => Err(e.clone()),
            None => Ok(self.answer),
        }
    }
}

fn run_told(writer: &Fake, bus: &Bus, apply: bool, pulls: Vec<PullRequest>) -> Outcome {
    run(
        &repo(pulls),
        writer,
        Some(bus),
        apply,
        "acme/shop",
        LATER,
        &notifying(),
    )
    .unwrap()
}

fn conflict() -> PullRequest {
    let mut pr = pull(T);
    pr.mergeable = Mergeable::Conflict;
    pr
}

#[test]
fn act_mode_asks_who_works_on_the_branch_and_tells_only_with_apply() {
    let bus = Bus::with(Ok(Some("dev-2")), Sent::Session);
    let writer = Fake::default();
    // A moving pull request is not asked about.
    let out = run_told(
        &writer,
        &bus,
        false,
        vec![conflict(), {
            let mut moving = pull(T);
            moving.number = 9;
            moving
        }],
    );
    assert_eq!(
        bus.asked.borrow().as_slice(),
        [("shop".to_string(), "fix/something".to_string())]
    );
    assert!(
        out.report
            .contains("#7: would tell its author's session dev-2"),
        "{}",
        out.report
    );
    assert!(bus.sent.borrow().is_empty() && writer.done.borrow().is_empty());

    let out = run_told(&writer, &bus, true, vec![conflict()]);
    assert_eq!(out.failures, 0, "{}", out.report);
    assert_eq!(bus.sent.borrow().len(), 1);
    assert!(out.report.contains("its session got it"), "{}", out.report);
    let done = writer.done.borrow();
    assert!(comment_of(&done).starts_with("<!-- lineworker: notified"));
}

#[test]
fn an_idle_author_is_not_told_and_lineworker_acts_alone() {
    let bus = Bus::with(Ok(None), Sent::Session);
    let writer = Fake::default();
    let out = run_told(&writer, &bus, true, vec![conflict()]);
    let sent = bus.sent.borrow();
    assert!(sent.is_empty(), "{sent:?}");
    assert!(
        comment_of(&writer.done.borrow()).contains("needs a person"),
        "{}",
        out.report
    );
}

#[test]
fn nobody_to_tell_writes_no_record() {
    let bus = Bus::with(Ok(Some("dev-2")), Sent::Nobody);
    let writer = Fake::default();
    let out = run_told(&writer, &bus, true, vec![conflict()]);
    assert_eq!(out.failures, 0);
    assert!(
        writer.done.borrow().is_empty(),
        "{:?}",
        writer.done.borrow()
    );
    assert!(
        out.report.contains("there was nobody to tell"),
        "{}",
        out.report
    );
    // A notice told before still gets its record, so the wait starts.
    let bus = Bus::with(Ok(Some("dev-2")), Sent::AlreadyTold);
    run_told(&writer, &bus, true, vec![conflict()]);
    assert_eq!(writer.done.borrow().len(), 1);
}

#[test]
fn a_notifier_that_cannot_be_read_leaves_the_pull_request_alone() {
    let bus = Bus::with(Err("chappe: HTTP 503"), Sent::Session);
    let writer = Fake::default();
    let out = run_told(&writer, &bus, true, vec![conflict()]);
    assert!(writer.done.borrow().is_empty());
    assert_eq!(out.failures, 1);
    assert!(
        out.report
            .contains("#7: left alone: who works on its branch is not known (chappe: HTTP 503)"),
        "{}",
        out.report
    );
}

#[test]
fn a_fork_is_not_asked_about() {
    let bus = Bus::with(Ok(Some("dev-2")), Sent::Session);
    let mut fork = conflict();
    fork.head_repo = Some("someone/shop".into());
    run_told(&Fake::default(), &bus, false, vec![fork]);
    assert!(bus.asked.borrow().is_empty());
}

#[test]
fn an_owner_stage_pull_is_checked_for_the_dashboard_but_not_told_again() {
    // Handed at this head already: only the dashboard's session lookup and owner label remain.
    let mut pr = conflict();
    let handed = plan_now(&pr, ALL);
    pr.history = crate::markers::history([(comment_of(&handed), LATER)]);
    let bus = Bus::with(Ok(Some("dev-2")), Sent::Session);
    let writer = Fake::default();
    let out = run_told(&writer, &bus, true, vec![pr.clone()]);
    assert_eq!(
        bus.asked.borrow().as_slice(),
        [("shop".into(), pr.head_branch.clone())],
        "{}",
        out.report
    );
    // Only the owner label follows the forge facts: the record is there, the label is not.
    assert!(bus.sent.borrow().is_empty());
    assert!(matches!(&writer.done.borrow()[..], [Write::Label { .. }]));
    // Nor does a plan with a working session tell it about nothing.
    pr.author_session = Some("dev-2".into());
    let config = notifying();
    let decision = decide(&pr, &Default::default(), LATER, &config);
    assert_eq!(plan(&pr, &decision, ALL, &config, LATER), vec![]);
    // A chappe outage does not fail a run over it either.
    let down = Bus::with(Err("chappe: HTTP 503"), Sent::Session);
    assert_eq!(
        run_told(&Fake::default(), &down, true, vec![pr]).failures,
        0
    );
}

#[test]
fn a_notice_to_a_session_that_reached_the_owner_writes_no_record() {
    let bus = Bus::with(Ok(Some("dev-2")), Sent::Owner);
    let writer = Fake::default();
    let out = run_told(&writer, &bus, true, vec![conflict()]);
    assert!(writer.done.borrow().is_empty(), "{}", out.report);
    assert_eq!(out.failures, 0);
}

// ------------------------------------------------------------------ #32: hand-over, red main

const C2: &str = "2222222222222222222222222222222222222222";

fn commit(sha: &str, at: Time, subject: &str) -> crate::mainline::MainCommit {
    crate::mainline::MainCommit {
        sha: sha.into(),
        at,
        subject: subject.into(),
        authors: vec![],
        via_queue: true,
        touches_code: Some(true),
    }
}

fn red_main() -> MainInput {
    let run = |pulls: &[u64], at: Time, failed: bool| crate::mainline::QueueRun {
        pulls: pulls.iter().copied().collect(),
        finished_at: at,
        failure: failed.then(|| crate::model::tests::failure("build", "boom")),
    };
    MainInput {
        runs: vec![
            run(&[1], T - 300, false),
            run(&[2], T, true),
            run(&[3], T + 100, true),
        ],
        commits: vec![
            commit(&"1".repeat(40), T - 200, "feat: a (#40)"),
            commit(C2, T - 100, "fix: b (#41)"),
            commit(&"3".repeat(40), T + 50, "docs: c (#42)"),
        ],
        merged_pulls: vec![crate::mainline::MergedPull {
            number: 42,
            merge_commit: "3333333333333333333333333333333333333333".into(),
            head_branch: "fix/c".into(),
            merged_at: T + 50,
        }],
        latest_ci: Some(crate::mainline::CompletedRun {
            head_sha: "3333333333333333333333333333333333333333".into(),
            conclusion: "failure".into(),
            completed_at: T + 100,
            attempt: 1,
        }),
        ..MainInput::default()
    }
}

#[test]
fn a_hand_over_adds_an_owner_digest_entry_instead_of_a_per_pull_notice() {
    let config = notifying();
    let mut pr = conflict();
    pr.url = "https://github.com/acme/shop/pull/7".into();
    let decision = decide(&pr, &Default::default(), LATER, &config);
    let writes = plan(&pr, &decision, ALL, &config, LATER);
    assert_eq!(writes.len(), 3, "{writes:?}");
    // The record first, then the digest entry, then the label.
    assert!(comment_of(&writes[..1]).contains("needs a person"));
    let Write::OwnerDigest(entry) = &writes[1] else {
        panic!("{writes:?}")
    };
    assert_eq!(entry.repo, "acme/shop");
    assert_eq!(entry.number, 7);
    assert_eq!(entry.class, "conflict");
    assert_eq!(entry.session, "no active branch session");
    assert!(entry.repair.contains("needs a model"), "{}", entry.repair);
    assert!(
        entry.link == "https://github.com/acme/shop/pull/7",
        "{}",
        entry.link
    );
    assert!(matches!(writes[2], Write::Label { .. }));
    // A fork's branch is nobody's here: the forge comment alone.
    let mut fork = pr.clone();
    fork.head_repo = Some("someone/shop".into());
    let decision = decide(&fork, &Default::default(), LATER, &config);
    let writes = plan(&fork, &decision, ALL, &config, LATER);
    assert!(!writes.iter().any(|w| matches!(w, Write::Notice { .. })));
    // Without a notifier: the comment and the label of v0.2.
    assert_eq!(plan_now(&pr, ALL).len(), 2);
}

#[test]
fn an_owner_digest_says_when_the_previously_notified_branch_session_ended() {
    let config = notifying();
    let mut pr = conflict();
    pr.history.notified_author_at = Some(LATER - config.author_wait_secs);
    let decision = decide(&pr, &Default::default(), LATER, &config);
    let writes = plan(&pr, &decision, ALL, &config, LATER);

    assert!(matches!(
        writes.iter().find(|w| matches!(w, Write::OwnerDigest(_))),
        Some(Write::OwnerDigest(entry))
            if entry.session == "previously notified branch session ended"
    ));
}

#[test]
fn a_hand_over_does_not_send_a_per_pull_owner_notice() {
    let mut bus = Bus::with(Ok(None), Sent::Owner);
    bus.refuse = Some("chappe: HTTP 503".into());
    let writer = Fake::default();
    let out = run_told(&writer, &bus, true, vec![conflict()]);
    assert_eq!(writer.done.borrow().len(), 2, "{}", out.report);
    assert_eq!(out.failures, 0, "{}", out.report);
    assert!(bus.sent.borrow().is_empty(), "{}", out.report);
}

fn run_red(bus: Option<&Bus>, apply: bool) -> Outcome {
    let mut repo = repo(vec![]);
    repo.0.main = red_main();
    let notifier = bus.map(|b| b as &dyn Notifier);
    run(
        &repo,
        &Fake::default(),
        notifier,
        apply,
        "acme/shop",
        LATER,
        &notifying(),
    )
    .unwrap()
}

#[test]
fn a_red_default_branch_is_told_through_chappe_about_the_merge_it_followed() {
    let bus = Bus::with(Ok(None), Sent::Developers);
    let out = run_red(Some(&bus), false);
    assert!(
        out.report
            .contains("fix/c: would tell the branch session for fix/c that main is red"),
        "{}",
        out.report
    );
    assert!(bus.sent.borrow().is_empty());

    let out = run_red(Some(&bus), true);
    assert_eq!(out.failures, 0, "{}", out.report);
    assert!(
        out.report.contains("offered to the project's developers"),
        "{}",
        out.report
    );
    let sent = bus.sent.borrow();
    let notice = &sent[0];
    assert_eq!(notice.to, To::Branch("fix/c".into()));
    assert_eq!(notice.reason, Reason::MainRed);
    assert_eq!(
        (notice.pull.as_str(), notice.head.as_str()),
        ("acme/shop#42", "3333333333333333333333333333333333333333")
    );
    // Every run sends the same key; chappe says it was told before, once per red period.
    drop(sent);
    bus.sent.borrow_mut().clear();
    let told = Bus::with(Ok(None), Sent::AlreadyTold);
    let out = run_red(Some(&told), true);
    assert!(out.report.contains("it was told before"), "{}", out.report);
    // Without a notifier, the report alone says it.
    let out = run_red(None, true);
    assert!(!out.report.contains("would tell") && !out.report.contains("main: did"));
}

#[test]
fn a_hand_over_message_nobody_takes_does_not_keep_the_label_off() {
    let bus = Bus::with(Ok(None), Sent::Nobody);
    let writer = Fake::default();
    let out = run_told(&writer, &bus, true, vec![conflict()]);
    assert_eq!(writer.done.borrow().len(), 2, "{}", out.report);
    assert!(matches!(writer.done.borrow()[1], Write::Label { .. }));
}

#[test]
fn a_hand_over_does_not_call_the_notifier_per_pull() {
    let mut bus = Bus::with(Ok(None), Sent::Owner);
    bus.refuse = Some("chappe: HTTP 503".into());
    let out = run_told(&Fake::default(), &bus, true, vec![conflict()]);
    assert_eq!(out.failures, 0, "{}", out.report);
    assert!(bus.sent.borrow().is_empty(), "{}", out.report);
}

#[test]
fn without_a_merge_queue_a_green_pull_request_nobody_queued_goes_to_a_person() {
    let pr = not_queued();
    let mut config = Config::default();
    let decision = decide(&pr, &Default::default(), LATER, &config);
    assert!(matches!(
        plan(&pr, &decision, ALL, &config, LATER).as_slice(),
        [Write::Queue { .. }]
    ));
    config.queue_enabled = false;
    let decision = decide(&pr, &Default::default(), LATER, &config);
    let writes = plan(&pr, &decision, ALL, &config, LATER);
    assert!(
        !writes.iter().any(|w| matches!(w, Write::Queue { .. })),
        "{writes:?}"
    );
    assert!(
        comment_of(&writes).contains("class=not-queued"),
        "{writes:?}"
    );
}

// ------------------------------------------------------------------ a label queue

fn label_queue() -> Config {
    Config {
        queue_label: Some("queue".into()),
        ..Config::default()
    }
}

#[test]
fn a_label_queue_gets_the_record_of_the_head_then_its_label() {
    let config = label_queue();
    let pr = not_queued();
    let decision = decide(&pr, &Default::default(), LATER, &config);
    let writes = plan(&pr, &decision, ALL, &config, LATER);
    assert_eq!(writes.len(), 2, "{writes:?}");
    let body = comment_of(&writes);
    assert!(
        body.starts_with("<!-- lineworker: queued head=h1 -->\n"),
        "{body}"
    );
    assert_eq!(
        writes[1],
        Write::Label {
            number: 7,
            label: "queue".into()
        }
    );
    // Adding a label merges nothing, so a pull request the forge would merge as it is goes
    // into the label queue too.
    let mut ready = not_queued();
    ready.merge_ready = true;
    assert_eq!(plan(&ready, &decision, ALL, &config, LATER), writes);
}

#[test]
fn a_working_author_hears_that_lineworker_will_label_it_for_the_queue() {
    let config = Config {
        queue_label: Some("queue".into()),
        ..notifying()
    };
    let mut pr = not_queued();
    pr.author_session = Some("dev-2".into());
    let decision = decide(&pr, &Default::default(), LATER, &config);
    let writes = plan(&pr, &decision, ALL, &config, LATER);
    let Write::Notice { notice, .. } = &writes[0] else {
        panic!("{writes:?}")
    };
    assert!(
        notice.why.contains("put it into the merge queue"),
        "{}",
        notice.why
    );
}

/// A red pull request, handed over for `why` with a notifier configured.
fn red_handed(why: HandReason) -> Vec<Write> {
    let mut pr = not_queued();
    pr.checks = vec![check("test", CheckState::Failure, Some(T + 100))];
    let decision = Decision::HandToOwner {
        class: Class::Red,
        why,
    };
    plan(&pr, &decision, ALL, &notifying(), LATER)
}

#[test]
fn a_red_hand_over_records_its_owner_digest_reason() {
    let writes = red_handed(HandReason::LogUnreadable);
    let entries: Vec<_> = writes
        .iter()
        .filter_map(|w| match w {
            Write::OwnerDigest(entry) => Some(entry),
            _ => None,
        })
        .collect();
    assert_eq!(entries.len(), 1, "{writes:?}");
    assert_eq!(entries[0].class, "red");
    assert!(entries[0].repair.contains("could not read"));
}

#[test]
fn a_red_check_the_model_could_not_take_says_why_in_the_comment_and_digest() {
    for (why, says) in [
        (
            HandReason::LogUnreadable,
            "lineworker could not read the failed check's log",
        ),
        (
            HandReason::TooManyFailures,
            "too many failed checks to repair automatically",
        ),
        (
            HandReason::ModelDeclined,
            "model repair is set up for this repository, but it did not take this pull request",
        ),
    ] {
        let writes = red_handed(why);
        let body = comment_of(&writes);
        assert!(body.contains(says), "{body}");
        assert!(!body.contains("needs a model"), "{body}");
        let entry = writes
            .iter()
            .find_map(|w| match w {
                Write::OwnerDigest(entry) => Some(entry),
                _ => None,
            })
            .expect("an owner digest entry");
        assert!(entry.repair.contains(says), "{}", entry.repair);
    }
}

#[path = "act_offer_test.rs"]
mod offer;

#[test]
fn a_disabled_owner_digest_leaves_only_the_comment_and_the_label() {
    let mut config = notifying();
    config.owner_digest = false;
    let pr = conflict();
    let decision = decide(&pr, &Default::default(), LATER, &config);
    let writes = plan(&pr, &decision, ALL, &config, LATER);
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert!(matches!(writes[0], Write::Comment { .. }));
    assert!(matches!(&writes[1], Write::Label { label, .. } if label == "needs-owner"));
    assert!(
        !writes
            .iter()
            .any(|w| matches!(w, Write::OwnerDigest(_) | Write::Notice { .. }))
    );
}

#[test]
fn the_owner_label_follows_the_forge_facts_alone() {
    let config = Config::default();
    let mut handed = conflict();
    let decision = decide(&handed, &Default::default(), LATER, &config);
    let writes = plan(&handed, &decision, ALL, &config, LATER);
    handed.history = crate::markers::history([(comment_of(&writes), LATER)]);
    let stage = crate::owner_stage::owner_stage(&handed, &config)
        .expect("label and dashboard share owner stage");
    assert_eq!(stage.class, Class::Conflict);
    assert_eq!(stage.since, T);
    let label = |n: &str| Write::Label {
        number: 7,
        label: n.into(),
    };
    // Handed to a person, label missing: add it; present: nothing.
    assert_eq!(
        owner_label_write(&handed, &config),
        Some(label("needs-owner"))
    );
    handed.labels = vec!["needs-owner".into()];
    assert_eq!(owner_label_write(&handed, &config), None);
    // A new push: no longer handed over at this head, the label goes.
    let mut moved = handed.clone();
    moved.head = "h2".into();
    assert_eq!(crate::owner_stage::owner_stage(&moved, &config), None);
    assert_eq!(
        owner_label_write(&moved, &config),
        Some(Write::Unlabel {
            number: 7,
            label: "needs-owner".into()
        })
    );
    // Not stuck at all: the label goes; no label, not handed: nothing.
    let mut healthy = pull(T);
    healthy.labels = vec!["needs-owner".into(), "other".into()];
    assert!(matches!(
        owner_label_write(&healthy, &config),
        Some(Write::Unlabel { .. })
    ));
    healthy.labels = vec!["other".into()];
    assert_eq!(owner_label_write(&healthy, &config), None);
}
