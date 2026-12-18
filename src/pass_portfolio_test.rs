//! The limit of model repairs across every repository (`[model] repairs_per_day`): counted in
//! the store, so repositories share it and a closed pull request's repair still counts.

use std::cell::{Cell, RefCell};

use super::*;
use crate::act::Write;
use crate::executor::{Done, Executor, Refused};
use crate::forge::Snapshot;
use crate::mainline::MainInput;
use crate::model::Mergeable;
use crate::model::tests::pull;
use crate::model_repair_decide::ModelRepairSection;
use crate::notify::Sent;
use crate::repair::{Report, Task};
use crate::repair_decide::RepairSection;
use crate::store::MemoryStore;

const T: Time = 1_800_000_000;
const LATER: Time = T + 7200;
const DAY: Time = 24 * 3600;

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

/// A repository whose conflicts go to the model, with `limit` across repositories.
fn config(repo: &str, limit: Option<usize>) -> RepairConfig {
    let mut c = RepairSection {
        fast_check: vec!["cargo".into(), "check".into()],
        model: Some(ModelRepairSection::default()),
        ..RepairSection::default()
    }
    .config(repo)
    .unwrap();
    let m = c.model.as_mut().unwrap();
    m.access.repairs_per_day = limit;
    m.access.store_file = limit.map(|_| "/unused/in/tests".into());
    c
}

struct Recording {
    writes: RefCell<Vec<Write>>,
    model_repairs: RefCell<Vec<(String, u64)>>,
    /// The runner is not ready: every repair is left out without starting.
    left_out: bool,
    /// Every repair fails before the model runs (at the checkout).
    before_model: bool,
    /// The executor's clock: [`LATER`] when the pass starts, and every model run takes
    /// [`RUN_SECS`].
    clock: Cell<Time>,
}

const RUN_SECS: Time = 3 * 3600;

impl Default for Recording {
    fn default() -> Recording {
        Recording {
            writes: RefCell::default(),
            model_repairs: RefCell::default(),
            left_out: false,
            before_model: false,
            clock: Cell::new(LATER),
        }
    }
}

impl Executor for Recording {
    fn run<'a>(&self, _repo: &str, writes: &'a [Write]) -> Result<Done, Refused<'a>> {
        self.writes.borrow_mut().extend(writes.iter().cloned());
        Ok((vec!["did it".into()], 0))
    }
    fn can_rerun(&self) -> bool {
        true
    }
    fn clock(&self) -> Time {
        self.clock.get()
    }
    fn notice(&self, _notice: &crate::notify::Notice) -> Result<Sent, String> {
        Ok(Sent::Nobody)
    }
    fn repair(&self, _repo: &str, _task: &Task, _now: Time) -> Result<Report, String> {
        panic!("no repair without a model here");
    }
    fn model_repair(&self, repo: &str, task: &Task, _now: Time) -> Result<Report, String> {
        if self.left_out {
            return Ok(Report {
                pushed: None,
                line: "left out the repair (a configuration problem reported before)".into(),
                spent: false,
                record: None,
            });
        }
        if self.before_model {
            return Ok(Report {
                pushed: None,
                line: "tried to repair the conflict with a model: the checkout failed".into(),
                spent: false,
                record: None,
            });
        }
        self.model_repairs
            .borrow_mut()
            .push((repo.to_string(), task.number));
        self.clock.set(self.clock.get() + RUN_SECS);
        // A failed attempt spends as much as a pushed one.
        Ok(Report {
            pushed: None,
            line: "tried to repair the conflict with a model: the check failed".into(),
            spent: true,
            record: None,
        })
    }
}

impl Recording {
    /// The pull requests handed over because the repairs of the day are spent.
    fn spent(&self) -> Vec<u64> {
        self.writes
            .borrow()
            .iter()
            .filter_map(|w| match w {
                Write::Comment { number, body }
                    if body.contains("the repairs of the day are spent") =>
                {
                    Some(*number)
                }
                _ => None,
            })
            .collect()
    }
}

fn pass(
    exec: &Recording,
    store: &dyn Store,
    repo: &str,
    pulls: Vec<PullRequest>,
    limit: Option<usize>,
    apply: bool,
) -> Outcome {
    // The branches live in the repository itself, not a fork.
    let pulls = pulls
        .into_iter()
        .map(|pr| PullRequest {
            head_repo: Some(repo.into()),
            ..pr
        })
        .collect();
    let snapshot = Snapshot {
        repo: repo.into(),
        default_branch: "main".into(),
        pulls,
        main: MainInput::default(),
        can_queue: true,
        warnings: vec![],
    };
    run_with(
        &Repo(snapshot),
        exec,
        None,
        store,
        apply,
        repo,
        LATER,
        &Config::default(),
        Some(&config(repo, limit)),
    )
    .unwrap()
}

#[test]
fn two_repositories_spend_one_daily_budget_and_the_next_repair_goes_to_a_person() {
    let store = MemoryStore::default();
    let a = Recording::default();
    let out = pass(&a, &store, "acme/shop", vec![conflict(5)], Some(2), true);
    assert_eq!(
        *a.model_repairs.borrow(),
        vec![("acme/shop".into(), 5)],
        "{}",
        out.report
    );
    let b = Recording::default();
    let out = pass(
        &b,
        &store,
        "acme/web",
        vec![conflict(6), conflict(7)],
        Some(2),
        true,
    );
    assert_eq!(
        *b.model_repairs.borrow(),
        vec![("acme/web".into(), 6)],
        "{}",
        out.report
    );
    assert_eq!(b.spent(), vec![7], "{}", out.report);
    // Either repository: the budget is spent for both.
    let a = Recording::default();
    let out = pass(&a, &store, "acme/shop", vec![conflict(8)], Some(2), true);
    assert!(a.model_repairs.borrow().is_empty(), "{}", out.report);
    assert_eq!(a.spent(), vec![8], "{}", out.report);
}

#[test]
fn a_repair_of_a_closed_pull_request_still_counts() {
    // Two runs recorded on pull requests that are closed now: no marker in the snapshot tells
    // of them, the store does.
    let store = MemoryStore::default();
    store.record(PORTFOLIO_KEY, T).unwrap();
    store.record(PORTFOLIO_KEY, T + 60).unwrap();
    let exec = Recording::default();
    let out = pass(&exec, &store, "acme/shop", vec![conflict(5)], Some(2), true);
    assert!(exec.model_repairs.borrow().is_empty(), "{}", out.report);
    assert_eq!(exec.spent(), vec![5], "{}", out.report);
}

#[test]
fn without_the_limit_nothing_changes() {
    let store = MemoryStore::default();
    for _ in 0..10 {
        store.record(PORTFOLIO_KEY, LATER - 1).unwrap();
    }
    let exec = Recording::default();
    let out = pass(
        &exec,
        &store,
        "acme/shop",
        vec![conflict(5), conflict(6)],
        None,
        true,
    );
    assert_eq!(exec.model_repairs.borrow().len(), 2, "{}", out.report);
    assert!(exec.spent().is_empty());
}

#[test]
fn the_window_rolls_over_24_hours() {
    let store = MemoryStore::default();
    // A day ago exactly: out of the window; a second later: in it.
    store.record(PORTFOLIO_KEY, LATER - DAY).unwrap();
    let exec = Recording::default();
    pass(&exec, &store, "acme/shop", vec![conflict(5)], Some(1), true);
    assert_eq!(exec.model_repairs.borrow().len(), 1);
    let store = MemoryStore::default();
    store.record(PORTFOLIO_KEY, LATER - DAY + 1).unwrap();
    let exec = Recording::default();
    pass(&exec, &store, "acme/shop", vec![conflict(5)], Some(1), true);
    assert!(exec.model_repairs.borrow().is_empty());
}

#[test]
fn a_run_is_counted_once_it_started_and_never_in_a_dry_run() {
    let store = MemoryStore::default();
    let exec = Recording::default();
    let out = pass(
        &exec,
        &store,
        "acme/shop",
        vec![conflict(5)],
        Some(2),
        false,
    );
    assert!(out.report.contains("would repair"), "{}", out.report);
    assert_eq!(store.used(PORTFOLIO_KEY, 0), Ok(0));
    pass(&exec, &store, "acme/shop", vec![conflict(5)], Some(2), true);
    assert_eq!(store.used(PORTFOLIO_KEY, 0), Ok(1));
    // A repair that never started (the runner is not ready) spends nothing.
    let not_ready = Recording {
        left_out: true,
        ..Default::default()
    };
    pass(
        &not_ready,
        &store,
        "acme/shop",
        vec![conflict(6)],
        Some(2),
        true,
    );
    assert_eq!(store.used(PORTFOLIO_KEY, 0), Ok(1));
}

#[test]
fn a_run_that_failed_before_the_model_spends_nothing() {
    let store = MemoryStore::default();
    let exec = Recording {
        before_model: true,
        ..Default::default()
    };
    let out = pass(&exec, &store, "acme/shop", vec![conflict(5)], Some(1), true);
    assert!(out.report.contains("the checkout failed"), "{}", out.report);
    assert_eq!(store.used(PORTFOLIO_KEY, 0), Ok(0));
}

/// A store that cannot be read or written.
struct Broken;

impl Store for Broken {
    fn record(&self, _key: &str, _at: Time) -> Result<(), String> {
        Err("cannot write the store /s: read-only file system".into())
    }
    fn used(&self, _key: &str, _since: Time) -> Result<usize, String> {
        Err("cannot read the store /s: permission denied".into())
    }
}

#[test]
fn a_store_that_cannot_be_read_holds_every_model_repair_and_hands_nothing_over() {
    let exec = Recording::default();
    let out = pass(
        &exec,
        &Broken,
        "acme/shop",
        vec![conflict(5)],
        Some(2),
        true,
    );
    assert!(exec.model_repairs.borrow().is_empty(), "{}", out.report);
    assert!(exec.writes.borrow().is_empty(), "{}", out.report);
    // Without the limit the store is not needed.
    let exec = Recording::default();
    let out = pass(&exec, &Broken, "acme/shop", vec![conflict(5)], None, true);
    assert_eq!(exec.model_repairs.borrow().len(), 1, "{}", out.report);
    assert_eq!(out.failures, 0, "{}", out.report);
}

/// A store that reads but cannot record.
struct ReadOnly(MemoryStore);

impl Store for ReadOnly {
    fn record(&self, _key: &str, _at: Time) -> Result<(), String> {
        Err("read-only file system".into())
    }
    fn used(&self, key: &str, since: Time) -> Result<usize, String> {
        self.0.used(key, since)
    }
}

#[test]
fn a_run_the_store_cannot_record_is_a_failure() {
    let exec = Recording::default();
    let out = pass(
        &exec,
        &ReadOnly(MemoryStore::default()),
        "acme/shop",
        vec![conflict(5)],
        Some(2),
        true,
    );
    assert_eq!(exec.model_repairs.borrow().len(), 1);
    assert_eq!(out.failures, 1, "{}", out.report);
    assert!(
        out.report
            .contains("the state store could not record it: read-only file system"),
        "{}",
        out.report
    );
}

#[test]
fn a_run_is_recorded_when_it_returns_not_when_the_pass_started() {
    let store = MemoryStore::default();
    let exec = Recording::default();
    pass(&exec, &store, "acme/shop", vec![conflict(5)], Some(2), true);
    // The spend ages out a day after the run returned, not after the pass began.
    assert_eq!(store.used(PORTFOLIO_KEY, LATER + RUN_SECS), Ok(1));
    assert_eq!(store.used(PORTFOLIO_KEY, LATER + RUN_SECS + 1), Ok(0));
}

/// A store that reads but cannot be written (a read-only volume, a wrong directory).
struct NotReady(MemoryStore);

impl Store for NotReady {
    fn record(&self, _key: &str, _at: Time) -> Result<(), String> {
        Err("read-only file system".into())
    }
    fn used(&self, key: &str, since: Time) -> Result<usize, String> {
        self.0.used(key, since)
    }
    fn ready(&self) -> Result<(), String> {
        Err("cannot write the store /s: read-only file system".into())
    }
}

#[test]
fn a_store_that_cannot_be_written_holds_the_repair_before_it_starts() {
    let exec = Recording::default();
    let out = pass(
        &exec,
        &NotReady(MemoryStore::default()),
        "acme/shop",
        vec![conflict(5)],
        Some(2),
        true,
    );
    assert!(exec.model_repairs.borrow().is_empty(), "{}", out.report);
    assert!(exec.writes.borrow().is_empty(), "{}", out.report);
}

#[test]
fn after_a_failed_record_no_further_limited_repair_starts_in_the_pass() {
    let exec = Recording::default();
    let out = pass(
        &exec,
        &ReadOnly(MemoryStore::default()),
        "acme/shop",
        vec![conflict(5), conflict(6), conflict(7)],
        Some(5),
        true,
    );
    assert_eq!(
        *exec.model_repairs.borrow(),
        vec![("acme/shop".into(), 5)],
        "{}",
        out.report
    );
    // Said once; the others are held, not handed over.
    assert_eq!(out.failures, 1, "{}", out.report);
    assert!(exec.writes.borrow().is_empty(), "{}", out.report);
    assert_eq!(
        out.report
            .matches("could not record an earlier run")
            .count(),
        2,
        "{}",
        out.report
    );
}
