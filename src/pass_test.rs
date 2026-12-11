//! Tests of `pass.rs` with a fake forge and a fake executor: the planner writes nothing, the
//! executor is handed what was planned, and the store sees what was done.

use std::cell::RefCell;

use super::*;
use crate::act::Write;
use crate::executor::{Done, Executor, Refused};
use crate::forge::Snapshot;
use crate::mainline::MainInput;
use crate::model::Queue;
use crate::model::tests::pull;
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
            return Err((&writes[0], "HTTP 500".into()));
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
    assert_eq!(store.used("acme/shop#7:writes", 0), 0);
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
        out.report.contains("did did it") && out.failures == 0,
        "{}",
        out.report
    );
    assert_eq!(store.used("acme/shop#7:writes", LATER), 1);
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
    assert!(out.report.contains("failed: HTTP 500"), "{}", out.report);
    assert_eq!(store.used("acme/shop#7:writes", 0), 0);
}
