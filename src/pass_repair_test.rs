//! The repair without a model in a pass: planned only for a repository that configures it,
//! printed (not run) in a dry run, run through the executor with `--apply`, and limited by
//! the markers already on the pull requests.

use std::cell::RefCell;

use super::*;
use crate::act::Write;
use crate::decide::NotifyTo;
use crate::executor::{Done, Executor, Refused};
use crate::forge::Snapshot;
use crate::mainline::MainInput;
use crate::model::tests::pull;
use crate::model::{Mergeable, Repair};
use crate::notify::{Notice, Notifier, Reason, Sent, To};
use crate::repair::{Report, Task};
use crate::repair_decide::{RepairConfig, RepairSection};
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

fn conflict(number: u64) -> PullRequest {
    let mut pr = pull(T);
    pr.number = number;
    pr.head = format!("h{number}");
    pr.head_branch = format!("fix/{number}");
    pr.mergeable = Mergeable::Conflict;
    pr
}

fn repair_config() -> RepairConfig {
    RepairSection {
        regenerable: vec!["Cargo.lock".into()],
        regenerate: vec!["cargo".into(), "generate-lockfile".into()],
        fast_check: vec!["cargo".into(), "check".into()],
        per_day: Some(2),
        ..RepairSection::default()
    }
    .config("acme/shop")
    .unwrap()
}

#[derive(Default)]
struct Recording {
    writes: RefCell<Vec<Vec<Write>>>,
    repairs: RefCell<Vec<Task>>,
}

impl Executor for Recording {
    fn run<'a>(&self, _repo: &str, writes: &'a [Write]) -> Result<Done, Refused<'a>> {
        self.writes.borrow_mut().push(writes.to_vec());
        Ok((vec!["did it".into()], 0))
    }
    fn can_rerun(&self) -> bool {
        true
    }
    fn notice(&self, notice: &Notice) -> Result<Sent, String> {
        Ok(match notice.to {
            To::Session(_) => Sent::Session,
            To::Branch(_) => Sent::Developers,
        })
    }
    fn repair(&self, _repo: &str, task: &Task, _now: Time) -> Result<Report, String> {
        self.repairs.borrow_mut().push(task.clone());
        Ok(Report {
            pushed: Some("c0ffee".into()),
            line: "did repair the conflict: pushed c0ffee (Cargo.lock)".into(),
            spent: false,
            record: None,
        })
    }
}

fn pass(
    pulls: Vec<PullRequest>,
    apply: bool,
    repair: Option<&RepairConfig>,
) -> (Recording, Outcome) {
    pass_with(pulls, apply, repair, None)
}

fn pass_with(
    pulls: Vec<PullRequest>,
    apply: bool,
    repair: Option<&RepairConfig>,
    notifier: Option<&dyn Notifier>,
) -> (Recording, Outcome) {
    pass_at(pulls, apply, repair, notifier, LATER)
}

fn pass_at(
    pulls: Vec<PullRequest>,
    apply: bool,
    repair: Option<&RepairConfig>,
    notifier: Option<&dyn Notifier>,
    now: Time,
) -> (Recording, Outcome) {
    let exec = Recording::default();
    let mut config = Config::default();
    if notifier.is_some() {
        config.notify = Some(NotifyTo {
            project: "shop".into(),
            repo: "acme/shop".into(),
        });
    }
    let out = run_with(
        &repo(pulls),
        &exec,
        notifier,
        &MemoryStore::default(),
        apply,
        "acme/shop",
        now,
        &config,
        repair,
    )
    .unwrap();
    (exec, out)
}

fn model_repair_config(attempts_per_head: usize) -> RepairConfig {
    RepairSection {
        fast_check: vec!["cargo".into(), "check".into()],
        model: Some(crate::model_repair_decide::ModelRepairSection {
            attempts_per_head: Some(attempts_per_head),
            ..Default::default()
        }),
        ..Default::default()
    }
    .config("acme/shop")
    .unwrap()
}

fn model_repair_config_with_regeneration(attempts_per_head: usize) -> RepairConfig {
    RepairSection {
        regenerable: vec!["Cargo.lock".into()],
        regenerate: vec!["cargo".into(), "generate-lockfile".into()],
        fast_check: vec!["cargo".into(), "check".into()],
        model: Some(crate::model_repair_decide::ModelRepairSection {
            attempts_per_head: Some(attempts_per_head),
            ..Default::default()
        }),
        ..Default::default()
    }
    .config("acme/shop")
    .unwrap()
}

struct Session(Option<String>, RefCell<Vec<Notice>>);

impl Notifier for Session {
    fn working_session(&self, _project: &str, _branch: &str) -> Result<Option<String>, String> {
        Ok(self.0.clone())
    }
    fn notice(&self, notice: &Notice) -> Result<Sent, String> {
        self.1.borrow_mut().push(notice.clone());
        Ok(if self.0.is_some() {
            Sent::Session
        } else {
            Sent::Nobody
        })
    }
}

#[test]
fn a_branch_session_gets_the_notice_then_model_repair_waits_for_its_window() {
    let repair = model_repair_config_with_regeneration(2);
    let active = Session(Some("branch-session".into()), RefCell::default());
    let (exec, out) = pass_at(
        vec![conflict(5)],
        false,
        Some(&repair),
        Some(&active),
        LATER,
    );
    assert!(exec.repairs.borrow().is_empty());
    assert!(
        out.report.contains("would tell its author's session"),
        "{}",
        out.report
    );

    let mut pr = conflict(5);
    pr.author_session = Some("branch-session".into());
    pr.history.notified_author_at = Some(LATER);
    let (exec, _) = pass_at(
        vec![pr.clone()],
        false,
        Some(&repair),
        Some(&active),
        LATER + 599,
    );
    assert!(exec.repairs.borrow().is_empty());
    assert!(exec.writes.borrow().is_empty());

    pr.history
        .model_repairs
        .push(crate::model::ModelRepairRecord {
            at: LATER - 300,
            from_head: pr.head.clone(),
            pushed_head: None,
            why: None,
            until: None,
        });
    let (exec, out) = pass_at(vec![pr], false, Some(&repair), Some(&active), LATER + 601);
    assert!(exec.repairs.borrow().is_empty());
    assert!(
        out.report
            .contains("would repair the conflict with a model"),
        "{}",
        out.report
    );
}

#[test]
fn spent_model_attempts_keep_the_legacy_notice_until_digest_batching() {
    let repair = model_repair_config(1);
    let mut pr = conflict(5);
    pr.history.notified_author_at = Some(LATER - 600);
    pr.history
        .model_repairs
        .push(crate::model::ModelRepairRecord {
            at: LATER - 300,
            from_head: pr.head.clone(),
            pushed_head: None,
            why: None,
            until: None,
        });
    let idle = Session(None, RefCell::default());
    let (exec, _) = pass_at(vec![pr], true, Some(&repair), Some(&idle), LATER);
    assert!(exec.repairs.borrow().is_empty());
    let writes = exec.writes.borrow();
    assert_eq!(writes.len(), 1);
    assert!(writes[0].iter().any(|w| matches!(
        w,
        Write::Comment { body, .. } if body.contains("did not fix it")
    )));
    assert!(writes[0].iter().any(|w| matches!(
        w,
        Write::Notice { notice, .. } if notice.reason == Reason::HandedOver
    )));
}

#[test]
fn without_the_section_a_conflict_is_handed_over_as_before() {
    let (exec, out) = pass(vec![conflict(5)], true, None);
    assert!(exec.repairs.borrow().is_empty());
    assert_eq!(exec.writes.borrow().len(), 1, "{}", out.report);
}

#[test]
fn a_dry_run_prints_the_commands_and_runs_nothing() {
    let (exec, out) = pass(vec![conflict(5)], false, Some(&repair_config()));
    assert!(exec.repairs.borrow().is_empty() && exec.writes.borrow().is_empty());
    assert!(
        out.report
            .contains("#5: would repair the conflict without a model")
            && out.report.contains("`cargo generate-lockfile`")
            && out.report.contains("`cargo check`")
            && out.report.contains("\"Cargo.lock\""),
        "{}",
        out.report
    );
}

#[test]
fn an_applied_pass_runs_the_repair_through_the_executor() {
    let (exec, out) = pass(vec![conflict(5)], true, Some(&repair_config()));
    let repairs = exec.repairs.borrow();
    assert_eq!(repairs.len(), 1);
    let t = &repairs[0];
    assert_eq!(
        (
            t.number,
            t.head.as_str(),
            t.branch.as_str(),
            t.base.as_str()
        ),
        (5, "h5", "fix/5", "main")
    );
    assert!(exec.writes.borrow().is_empty());
    assert!(
        out.report.contains("#5: did repair the conflict"),
        "{}",
        out.report
    );
    assert_eq!(out.failures, 0);
}

#[test]
fn the_repairs_of_the_day_are_capped_over_the_repository() {
    // One repair today already (on #1, pushed); the cap is 2: one more, then a hand-over.
    let mut done = conflict(1);
    done.mergeable = Mergeable::Clean;
    done.history.repairs.push(Repair {
        at: LATER - 60,
        from_head: "old".into(),
        pushed_head: Some("h1".into()),
        why: None,
    });
    let (exec, out) = pass(
        vec![done, conflict(5), conflict(6)],
        true,
        Some(&repair_config()),
    );
    assert_eq!(exec.repairs.borrow().len(), 1, "{}", out.report);
    // #6 is handed to a person: the budget is spent.
    let writes = exec.writes.borrow();
    assert!(
        writes.iter().flatten().any(|w| matches!(w, Write::Comment { number: 6, body } if body.contains("repairs of the day are spent"))),
        "{writes:?}"
    );
}

#[test]
fn two_failed_attempts_on_one_head_go_to_a_person_and_a_pushed_head_waits() {
    let failed = |at| Repair {
        at,
        from_head: "h5".into(),
        pushed_head: None,
        why: None,
    };
    // One failed attempt: one more (the old decision would have handed it over).
    let mut pr = conflict(5);
    pr.history.repairs.push(failed(T));
    let (exec, _) = pass(vec![pr.clone()], true, Some(&repair_config()));
    assert_eq!(exec.repairs.borrow().len(), 1);
    // Two: a person.
    pr.history.repairs.push(failed(T + 1));
    let (exec, _) = pass(vec![pr], true, Some(&repair_config()));
    assert!(exec.repairs.borrow().is_empty());
    assert!(
        exec.writes
            .borrow()
            .iter()
            .flatten()
            .any(|w| matches!(w, Write::Comment { body, .. } if body.contains("did not fix it")))
    );
    // Pushed from this head already: nothing until the forge shows the new head.
    let mut pr = conflict(5);
    pr.history.repairs.push(Repair {
        at: T,
        from_head: "h5".into(),
        pushed_head: Some("new".into()),
        why: None,
    });
    let (exec, out) = pass(vec![pr], true, Some(&repair_config()));
    assert!(
        exec.repairs.borrow().is_empty() && exec.writes.borrow().is_empty(),
        "{}",
        out.report
    );
}

/// A notifier that knows a working session on every branch.
struct Working;

impl Notifier for Working {
    fn working_session(&self, _project: &str, _branch: &str) -> Result<Option<String>, String> {
        Ok(Some("handle-1".into()))
    }
    fn notice(&self, _notice: &crate::notify::Notice) -> Result<Sent, String> {
        Ok(Sent::Session)
    }
}

#[test]
fn a_fork_or_a_working_session_is_never_repaired() {
    let mut fork = conflict(5);
    fork.head_repo = Some("someone/shop".into());
    let (exec, _) = pass(vec![fork], true, Some(&repair_config()));
    assert!(exec.repairs.borrow().is_empty());
    assert_eq!(exec.writes.borrow().len(), 1, "handed over as before");
    // A working session is told, as before.
    let (exec, _) = pass_with(
        vec![conflict(5)],
        true,
        Some(&repair_config()),
        Some(&Working),
    );
    assert!(exec.repairs.borrow().is_empty());
    assert!(
        exec.writes
            .borrow()
            .iter()
            .flatten()
            .any(|w| matches!(w, Write::Notice { .. })),
        "{:?}",
        exec.writes.borrow()
    );
    // After the wait, still not repaired while the session works there.
    let mut told = conflict(5);
    told.history.notified_author_at = Some(T + 10);
    let (exec, _) = pass_with(vec![told], true, Some(&repair_config()), Some(&Working));
    assert!(exec.repairs.borrow().is_empty());
}
