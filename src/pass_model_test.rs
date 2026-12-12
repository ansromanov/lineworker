//! The repair with a model in a pass: it takes over a conflict the repair without a model
//! found unfit (or every conflict of a repository that regenerates nothing), is printed in a
//! dry run, runs through the executor with `--apply`, and stops at its limits.

use std::cell::RefCell;

use super::*;
use crate::act::Write;
use crate::executor::{Done, Executor, Refused};
use crate::forge::Snapshot;
use crate::mainline::MainInput;
use crate::model::tests::pull;
use crate::model::{Mergeable, ModelRepairRecord, Repair};
use crate::model_repair_decide::ModelRepairSection;
use crate::notify::Sent;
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

fn conflict(number: u64) -> PullRequest {
    let mut pr = pull(T);
    pr.number = number;
    pr.head = format!("h{number}");
    pr.head_branch = format!("fix/{number}");
    pr.mergeable = Mergeable::Conflict;
    pr
}

fn unfit(mut pr: PullRequest) -> PullRequest {
    pr.history.repairs.push(Repair {
        at: T + 1,
        from_head: pr.head.clone(),
        pushed_head: None,
        why: Some("unfit".into()),
    });
    pr
}

/// With regenerable files (the repair without a model runs first) or without.
fn config(regenerable: bool) -> RepairConfig {
    let mut s = RepairSection {
        fast_check: vec!["cargo".into(), "check".into()],
        model: Some(ModelRepairSection::default()),
        ..RepairSection::default()
    };
    if regenerable {
        s.regenerable = vec!["Cargo.lock".into()];
        s.regenerate = vec!["cargo".into(), "generate-lockfile".into()];
    }
    s.config("acme/shop").unwrap()
}

#[derive(Default)]
struct Recording {
    writes: RefCell<Vec<Vec<Write>>>,
    repairs: RefCell<Vec<Task>>,
    model_repairs: RefCell<Vec<Task>>,
}

impl Executor for Recording {
    fn run<'a>(&self, _repo: &str, writes: &'a [Write]) -> Result<Done, Refused<'a>> {
        self.writes.borrow_mut().push(writes.to_vec());
        Ok((vec!["did it".into()], 0))
    }
    fn can_rerun(&self) -> bool {
        true
    }
    fn notice(&self, _notice: &crate::notify::Notice) -> Result<Sent, String> {
        Ok(Sent::Nobody)
    }
    fn repair(&self, _repo: &str, task: &Task, _now: Time) -> Result<Report, String> {
        self.repairs.borrow_mut().push(task.clone());
        Ok(Report {
            pushed: None,
            line: "tried".into(),
        })
    }
    fn model_repair(&self, _repo: &str, task: &Task, _now: Time) -> Result<Report, String> {
        self.model_repairs.borrow_mut().push(task.clone());
        Ok(Report {
            pushed: Some("beef".into()),
            line: "did repair the conflict with a model: pushed beef".into(),
        })
    }
}

fn pass(pulls: Vec<PullRequest>, apply: bool, repair: &RepairConfig) -> (Recording, Outcome) {
    let exec = Recording::default();
    let snapshot = Snapshot {
        repo: "acme/shop".into(),
        default_branch: "main".into(),
        pulls,
        main: MainInput::default(),
        can_queue: true,
        warnings: vec![],
    };
    let out = run_with(
        &Repo(snapshot),
        &exec,
        None,
        &MemoryStore::default(),
        apply,
        "acme/shop",
        LATER,
        &Config::default(),
        Some(repair),
    )
    .unwrap();
    (exec, out)
}

#[test]
fn the_repair_without_a_model_goes_first_and_an_unfit_head_goes_to_the_model() {
    let c = config(true);
    let (exec, _) = pass(vec![conflict(5)], true, &c);
    assert_eq!(exec.repairs.borrow().len(), 1);
    assert!(exec.model_repairs.borrow().is_empty());
    let (exec, out) = pass(vec![unfit(conflict(5))], true, &c);
    assert!(exec.repairs.borrow().is_empty());
    assert_eq!(exec.model_repairs.borrow().len(), 1, "{}", out.report);
    assert!(exec.writes.borrow().is_empty());
    assert!(
        out.report
            .contains("#5: did repair the conflict with a model")
    );
}

#[test]
fn without_regenerable_files_every_conflict_goes_to_the_model() {
    let (exec, _) = pass(vec![conflict(5)], true, &config(false));
    assert!(exec.repairs.borrow().is_empty());
    assert_eq!(exec.model_repairs.borrow().len(), 1);
}

#[test]
fn a_dry_run_describes_the_model_run_and_runs_nothing() {
    let (exec, out) = pass(vec![conflict(5)], false, &config(false));
    assert!(exec.model_repairs.borrow().is_empty() && exec.writes.borrow().is_empty());
    assert!(
        out.report
            .contains("#5: would repair the conflict with a model: claude -p"),
        "{}",
        out.report
    );
}

fn model_run(pr: &mut PullRequest, why: Option<&str>, until: Option<Time>) {
    pr.history.model_repairs.push(ModelRepairRecord {
        at: T + 2,
        from_head: pr.head.clone(),
        pushed_head: None,
        why: why.map(str::to_string),
        until,
    });
}

#[test]
fn an_unresolved_or_spent_head_goes_to_a_person() {
    for why in [Some("unresolved"), None] {
        let mut pr = conflict(5);
        model_run(&mut pr, why, None);
        let (exec, out) = pass(vec![pr], true, &config(false));
        assert!(exec.model_repairs.borrow().is_empty());
        assert!(
            exec.writes.borrow().iter().flatten().any(
                |w| matches!(w, Write::Comment { body, .. } if body.contains("did not fix it"))
            ),
            "{}",
            out.report
        );
    }
}

#[test]
fn a_usage_limit_on_any_pull_request_holds_every_model_run_until_its_reset() {
    let mut other = conflict(1);
    other.mergeable = Mergeable::Clean;
    model_run(&mut other, Some("usage-limit"), Some(LATER + 60));
    let (exec, out) = pass(vec![other.clone(), conflict(5)], true, &config(false));
    assert!(exec.model_repairs.borrow().is_empty(), "{}", out.report);
    // Nothing is handed over: it waits.
    assert!(exec.writes.borrow().is_empty(), "{}", out.report);
    let mut lifted = other;
    lifted.history.model_repairs[0].until = Some(LATER - 1);
    let (exec, _) = pass(vec![lifted, conflict(5)], true, &config(false));
    assert_eq!(exec.model_repairs.borrow().len(), 1);
}

#[test]
fn the_model_runs_of_the_day_are_capped_over_the_repository() {
    let mut c = config(false);
    c.model.as_mut().unwrap().per_day = 1;
    let (exec, _) = pass(vec![conflict(5), conflict(6)], true, &c);
    assert_eq!(exec.model_repairs.borrow().len(), 1);
    assert!(exec.writes.borrow().iter().flatten().any(
        |w| matches!(w, Write::Comment { number: 6, body } if body.contains("repairs of the day are spent"))
    ));
}

/// A runner whose credential cannot be read; it must never run.
struct NoCredential;

impl crate::model_run::ModelRunner for NoCredential {
    fn ready(&self) -> Result<(), String> {
        Err("cannot read the model credential /run/missing".into())
    }
    fn run(
        &self,
        _run: &crate::model_run::ModelRun<'_>,
    ) -> Result<crate::model_usage::ModelReport, String> {
        panic!("a runner that is not ready must not run");
    }
}

/// Workspaces that must never be opened.
struct NoWorkspaces;

impl crate::workspace::Workspaces for NoWorkspaces {
    fn open(&self) -> Result<Box<dyn crate::workspace::Workspace>, String> {
        panic!("no workspace may be opened for a repair that cannot run");
    }
}

#[derive(Default)]
struct Writes(RefCell<Vec<Write>>);

impl crate::act::Writer for Writes {
    fn write(&self, _repo: &str, write: &Write) -> Result<(), String> {
        self.0.borrow_mut().push(write.clone());
        Ok(())
    }
    fn can_rerun(&self) -> bool {
        false
    }
}

#[test]
fn an_unreadable_credential_is_a_configuration_problem_said_once_and_no_attempt() {
    let writer = Writes::default();
    let reported = crate::store::Reported::new();
    let executor = crate::executor::InProcess {
        writer: &writer,
        notifier: None,
        reported: &reported,
        workspaces: Some(&NoWorkspaces),
        runner: Some(&NoCredential),
    };
    let c = config(false);
    let pass_once = || {
        let snapshot = Snapshot {
            repo: "acme/shop".into(),
            default_branch: "main".into(),
            pulls: vec![conflict(5)],
            main: MainInput::default(),
            can_queue: true,
            warnings: vec![],
        };
        run_with(
            &Repo(snapshot),
            &executor,
            None,
            &MemoryStore::default(),
            true,
            "acme/shop",
            LATER,
            &Config::default(),
            Some(&c),
        )
        .unwrap()
    };
    let first = pass_once();
    assert_eq!(first.failures, 1, "{}", first.report);
    assert!(
        first.report.contains("config: ") && first.report.contains("/run/missing"),
        "{}",
        first.report
    );
    let second = pass_once();
    assert_eq!(second.failures, 0, "{}", second.report);
    assert!(
        second
            .report
            .contains("a configuration problem reported before"),
        "{}",
        second.report
    );
    // No record of an attempt and no hand-off: nothing was written at all.
    assert!(writer.0.borrow().is_empty(), "{:?}", writer.0.borrow());
}
