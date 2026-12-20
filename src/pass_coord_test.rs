//! A model repair under `repair_coordination`: asked, offered, claimed first, and held back
//! while somebody may be working on the branch, in a whole pass.

use std::cell::RefCell;

use super::*;
use crate::act::{Outcome, Write};
use crate::decide::{Config, NotifyTo};
use crate::executor::{Done, Executor, Refused};
use crate::forge::{Forge, Snapshot};
use crate::mainline::MainInput;
use crate::model::tests::pull;
use crate::model::{Mergeable, OfferWent, Offered};
use crate::model_repair_decide::ModelRepairSection;
use crate::notify::{Notice, Notifier, Sent};
use crate::pass::{Item, plan_with, run_with};
use crate::repair::{Report, Task};
use crate::repair_coord::{Coordination, Mode};
use crate::repair_decide::{RepairConfig, RepairSection};
use crate::store::MemoryStore;

const T: Time = 1_800_000_000;
const HOUR: Time = 3600;

struct Repo(Snapshot);

impl Forge for Repo {
    fn snapshot(&self, _repo: &str) -> Result<Snapshot, String> {
        Ok(self.0.clone())
    }
}

fn conflict() -> PullRequest {
    let mut pr = pull(T);
    pr.mergeable = Mergeable::Conflict;
    pr
}

fn repair_config() -> RepairConfig {
    RepairSection {
        fast_check: vec!["cargo".into(), "check".into()],
        model: Some(ModelRepairSection::default()),
        ..RepairSection::default()
    }
    .config("acme/shop")
    .unwrap()
}

/// What the notifier knows of the branch: nobody, a session, or it cannot be read.
#[derive(Clone, Copy)]
enum Chappe {
    Nobody,
    Session,
    Down,
}

impl Notifier for Chappe {
    fn working_session(&self, _project: &str, _branch: &str) -> Result<Option<String>, String> {
        match self {
            Chappe::Nobody => Ok(None),
            Chappe::Session => Ok(Some("s1".into())),
            Chappe::Down => Err("refused".into()),
        }
    }
    fn notice(&self, _notice: &Notice) -> Result<Sent, String> {
        Ok(Sent::Developers)
    }
}

#[derive(Default)]
struct Recording {
    writes: RefCell<Vec<Vec<Write>>>,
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
    fn notice(&self, _notice: &Notice) -> Result<Sent, String> {
        Ok(Sent::Nobody)
    }
    fn model_repair(&self, _repo: &str, task: &Task, _now: Time) -> Result<Report, String> {
        self.model_repairs.borrow_mut().push(task.clone());
        Ok(Report {
            pushed: None,
            line: "tried".into(),
            spent: false,
            record: None,
        })
    }
}

fn config(mode: Mode, chappe: bool) -> Config {
    Config {
        notify: chappe.then(|| NotifyTo {
            project: "shop".into(),
            repo: "acme/shop".into(),
        }),
        offer_secs: chappe.then_some(3600),
        coordination: Coordination {
            mode,
            ..Coordination::default()
        },
        ..Config::default()
    }
}

fn pass(pr: PullRequest, config: &Config, chappe: Chappe, now: Time) -> (Recording, Outcome) {
    let exec = Recording::default();
    let snapshot = Snapshot {
        repo: "acme/shop".into(),
        default_branch: "main".into(),
        pulls: vec![pr],
        main: MainInput::default(),
        can_queue: true,
        warnings: vec![],
    };
    let out = run_with(
        &Repo(snapshot),
        &exec,
        Some(&chappe),
        &MemoryStore::default(),
        true,
        "acme/shop",
        now,
        config,
        Some(&repair_config()),
    )
    .unwrap();
    (exec, out)
}

fn offer_of(exec: &Recording) -> Vec<Write> {
    exec.writes.borrow().iter().flatten().cloned().collect()
}

#[test]
fn off_repairs_at_once_without_a_claim_first_as_before() {
    let (exec, _) = pass(
        conflict(),
        &config(Mode::Off, true),
        Chappe::Nobody,
        T + HOUR,
    );
    let runs = exec.model_repairs.borrow();
    assert_eq!(runs.len(), 1);
    assert!(!runs[0].claim_first);
}

#[test]
fn ask_offers_first_and_repairs_nothing_while_the_offer_is_open() {
    let (exec, out) = pass(
        conflict(),
        &config(Mode::Ask, true),
        Chappe::Nobody,
        T + HOUR,
    );
    assert!(exec.model_repairs.borrow().is_empty(), "{}", out.report);
    let writes = offer_of(&exec);
    assert!(
        matches!(&writes[0], Write::Notice { notice, .. } if notice.why.contains("repairs it with a model")),
        "{writes:?}"
    );
    assert!(
        matches!(&writes[1], Write::Comment { body, .. } if body.contains("lineworker: offered")),
        "{writes:?}"
    );
    assert!(!writes.iter().any(|w| matches!(w, Write::Label { .. })));
    // The record is there: the next pass inside the offer's time does nothing.
    let mut pr = conflict();
    pr.history.offered.push(Offered {
        head: pr.head.clone(),
        class: "conflict".into(),
        at: T + HOUR,
        went: OfferWent::Developers,
    });
    let (exec, _) = pass(
        pr.clone(),
        &config(Mode::Ask, true),
        Chappe::Nobody,
        T + HOUR + 60,
    );
    assert!(exec.model_repairs.borrow().is_empty());
    assert!(exec.writes.borrow().is_empty());
    // After `repair_offer_secs` nobody took it: the model repairs, with the claim first.
    let after = T + HOUR + Coordination::default().offer_secs;
    let (exec, _) = pass(pr, &config(Mode::Ask, true), Chappe::Nobody, after);
    let runs = exec.model_repairs.borrow();
    assert_eq!(runs.len(), 1);
    assert!(runs[0].claim_first);
}

#[test]
fn a_live_session_is_never_repaired_over_in_ask_mode() {
    let (exec, _) = pass(
        conflict(),
        &config(Mode::Ask, true),
        Chappe::Session,
        T + 100 * HOUR,
    );
    assert!(exec.model_repairs.borrow().is_empty());
}

#[test]
fn without_chappe_ask_waits_until_the_pull_request_has_been_idle() {
    let c = config(Mode::Ask, false);
    let idle = Coordination::default().idle_secs;
    let (exec, _) = pass(conflict(), &c, Chappe::Nobody, T + idle - 60);
    assert!(exec.model_repairs.borrow().is_empty());
    let (exec, _) = pass(conflict(), &c, Chappe::Nobody, T + idle);
    assert_eq!(exec.model_repairs.borrow().len(), 1);
}

#[test]
fn idle_only_never_offers() {
    let c = config(Mode::IdleOnly, true);
    let (exec, _) = pass(conflict(), &c, Chappe::Nobody, T + HOUR);
    assert!(exec.model_repairs.borrow().is_empty());
    assert!(exec.writes.borrow().is_empty());
    let (exec, _) = pass(
        conflict(),
        &c,
        Chappe::Nobody,
        T + Coordination::default().idle_secs,
    );
    assert_eq!(exec.model_repairs.borrow().len(), 1);
}

#[test]
fn chappe_unreachable_leaves_the_run_failed_and_repairs_only_an_idle_pull_request() {
    let c = config(Mode::Ask, true);
    let idle = Coordination::default().idle_secs;
    let (exec, out) = pass(conflict(), &c, Chappe::Down, T + HOUR);
    assert!(exec.model_repairs.borrow().is_empty() && exec.writes.borrow().is_empty());
    assert!(out.failures > 0, "{}", out.report);
    let (exec, _) = pass(conflict(), &c, Chappe::Down, T + idle);
    assert_eq!(exec.model_repairs.borrow().len(), 1);
    // `off` keeps today's rule: an unreadable branch is left alone whatever its age.
    let (exec, out) = pass(conflict(), &config(Mode::Off, true), Chappe::Down, T + idle);
    assert!(exec.model_repairs.borrow().is_empty());
    assert!(out.failures > 0);
}

#[test]
fn a_dry_plan_names_the_offer_and_runs_nothing() {
    let snapshot = Snapshot {
        repo: "acme/shop".into(),
        default_branch: "main".into(),
        pulls: vec![conflict()],
        main: MainInput::default(),
        can_queue: true,
        warnings: vec![],
    };
    let planned = plan_with(
        &Repo(snapshot),
        Some(&Chappe::Nobody),
        "acme/shop",
        T + HOUR,
        &config(Mode::Ask, true),
        true,
        Some(&repair_config()),
        crate::model_repair_decide::Portfolio::Off,
    )
    .unwrap();
    assert!(matches!(&planned.items[..], [Item::Pull { .. }]));
}

#[test]
fn only_the_breaker_hands_over_as_switched_off() {
    use crate::model_repair_decide::ModelSkip;
    assert_eq!(declined(ModelSkip::Disabled), HandReason::RepairsOff);
    assert_eq!(declined(ModelSkip::Fork), HandReason::ModelDeclined);
}
