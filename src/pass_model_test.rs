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
            spent: false,
            record: None,
        })
    }
    fn model_repair(&self, repo: &str, task: &Task, _now: Time) -> Result<Report, String> {
        self.model_repairs.borrow_mut().push(task.clone());
        // What the runner tells of the attempt; the pass adds when, how long and the address.
        let record = crate::repair_log::RepairRecord {
            repo: repo.into(),
            number: task.number,
            head: task.head.clone(),
            case: "conflict".into(),
            model: "claude-haiku-5-5".into(),
            outcome: "pushed".into(),
            usage: crate::model_usage::Usage {
                input: 2000,
                output: 1000,
                cache_read: 120_000,
                cache_write: 7000,
            },
            cost_usd: Some(0.04),
            ..Default::default()
        };
        Ok(Report {
            pushed: Some("beef".into()),
            line: "did repair the conflict with a model: pushed beef".into(),
            spent: true,
            record: Some(record),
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
    fn scan(&self, _dir: &std::path::Path) -> Result<Option<String>, String> {
        Ok(None)
    }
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
        jobs: None,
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

/// A forge whose job `41` has `log`.
struct RedRepo(Snapshot, Option<&'static str>);

impl Forge for RedRepo {
    fn snapshot(&self, _repo: &str) -> Result<Snapshot, String> {
        Ok(self.0.clone())
    }
    fn check_log(&self, _repo: &str, check: &crate::model::Check) -> Option<String> {
        (check.log_ref.as_deref() == Some("41"))
            .then(|| self.1.map(str::to_string))
            .flatten()
    }
}

/// A pull request whose required check `test` failed on its head.
fn red(number: u64) -> PullRequest {
    let mut pr = pull(T);
    pr.number = number;
    pr.head = format!("h{number}");
    pr.head_branch = format!("fix/{number}");
    pr.queue = crate::model::Queue::NotQueued;
    let mut failed =
        crate::model::tests::check("test", crate::model::CheckState::Failure, Some(T + 60));
    failed.log_ref = Some("41".into());
    failed.duration = Some(300);
    pr.checks = vec![failed];
    pr
}

fn red_config(red: bool) -> RepairConfig {
    let mut c = config(false);
    if red {
        c.model.as_mut().unwrap().cases = vec![
            crate::model_repair_decide::Case::Conflict,
            crate::model_repair_decide::Case::RedChecks,
        ];
    }
    c
}

fn red_pass(
    pulls: Vec<PullRequest>,
    apply: bool,
    repair: &RepairConfig,
    log: Option<&'static str>,
) -> (Recording, Outcome) {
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
        &RedRepo(snapshot, log),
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

const LOG: &str = "running 12 tests\nerror[E0599]: no method named `run`\n";

#[test]
fn a_real_red_check_goes_to_the_model_with_its_log_where_opted_in() {
    let (exec, out) = red_pass(vec![red(5)], true, &red_config(true), Some(LOG));
    let tasks = exec.model_repairs.borrow();
    assert_eq!(tasks.len(), 1, "{}", out.report);
    assert_eq!(tasks[0].case, crate::model_repair_decide::Case::RedChecks);
    assert_eq!(
        tasks[0].logs,
        vec![crate::model_repair_decide::FailedLog {
            check: "test".into(),
            log: LOG.into(),
        }]
    );
    assert!(exec.writes.borrow().is_empty(), "{}", out.report);
    let (exec, out) = red_pass(vec![red(5)], false, &red_config(true), Some(LOG));
    assert!(exec.model_repairs.borrow().is_empty());
    assert!(
        out.report
            .contains("#5: would repair the failed checks with a model"),
        "{}",
        out.report
    );
}

/// Whether a hand-off was written for #5.
fn handed(exec: &Recording) -> bool {
    exec.writes.borrow().iter().flatten().any(
        |w| matches!(w, Write::Comment { number: 5, body } if body.contains("lineworker: handed")),
    )
}

#[test]
fn without_the_opt_in_or_without_a_log_a_red_check_goes_to_a_person_as_before() {
    let (exec, out) = red_pass(vec![red(5)], true, &red_config(false), Some(LOG));
    assert!(exec.model_repairs.borrow().is_empty(), "{}", out.report);
    assert!(handed(&exec), "{}", out.report);
    let (exec, out) = red_pass(vec![red(5)], true, &red_config(true), None);
    assert!(exec.model_repairs.borrow().is_empty(), "{}", out.report);
    assert!(handed(&exec), "{}", out.report);
}

#[test]
fn an_infrastructure_failure_is_rerun_before_any_model_runs() {
    let lost = "the runner has received a shutdown signal";
    let (exec, out) = red_pass(vec![red(5)], true, &red_config(true), Some(lost));
    assert!(exec.model_repairs.borrow().is_empty(), "{}", out.report);
    assert!(
        exec.writes
            .borrow()
            .iter()
            .flatten()
            .any(|w| matches!(w, Write::Rerun { .. })),
        "{}",
        out.report
    );
}

#[test]
fn a_red_head_is_not_repaired_twice_and_the_day_is_shared_with_conflicts() {
    let mut pushed = red(5);
    pushed.history.model_repairs.push(ModelRepairRecord {
        at: T + 2,
        from_head: "h5".into(),
        pushed_head: Some("beef".into()),
        why: None,
        until: None,
    });
    let (exec, out) = red_pass(vec![pushed], true, &red_config(true), Some(LOG));
    assert!(exec.model_repairs.borrow().is_empty(), "{}", out.report);
    assert!(exec.writes.borrow().is_empty(), "{}", out.report);
    let mut failed = red(5);
    model_run(&mut failed, None, None);
    let (exec, out) = red_pass(vec![failed], true, &red_config(true), Some(LOG));
    assert!(exec.model_repairs.borrow().is_empty(), "{}", out.report);
    assert!(handed(&exec), "{}", out.report);
    let mut c = red_config(true);
    c.model.as_mut().unwrap().per_day = 1;
    let (exec, out) = red_pass(vec![conflict(4), red(5)], true, &c, Some(LOG));
    assert_eq!(exec.model_repairs.borrow().len(), 1, "{}", out.report);
    assert!(
        exec.writes.borrow().iter().flatten().any(
            |w| matches!(w, Write::Comment { number: 5, body } if body.contains("repairs of the day are spent"))
        ),
        "{}",
        out.report
    );
}

/// The hand-off comment of #5.
fn handoff_body(exec: &Recording) -> String {
    exec.writes
        .borrow()
        .iter()
        .flatten()
        .find_map(|w| match w {
            Write::Comment { number: 5, body } if body.contains("lineworker: handed") => {
                Some(body.clone())
            }
            _ => None,
        })
        .unwrap_or_default()
}

#[test]
fn a_red_check_the_model_cannot_take_is_handed_over_with_the_reason() {
    // A model without the red case: it is set up, and it did not take this one.
    let (exec, _) = red_pass(vec![red(5)], true, &red_config(false), Some(LOG));
    let body = handoff_body(&exec);
    assert!(
        body.contains("model repair is set up for this repository, but it did not take"),
        "{body}"
    );
    assert!(!body.contains("needs a model"), "{body}");
    // A model for red checks, and no log to give it.
    let (exec, _) = red_pass(vec![red(5)], true, &red_config(true), None);
    let body = handoff_body(&exec);
    assert!(
        body.contains("lineworker could not read the failed check's log"),
        "{body}"
    );
    assert!(!body.contains("needs a model"), "{body}");
    let mut unlinked = red(5);
    unlinked.checks[0].log_ref = None;
    let (exec, _) = red_pass(vec![unlinked], true, &red_config(true), Some(LOG));
    let body = handoff_body(&exec);
    assert!(
        body.contains("could not read the failed check's log"),
        "{body}"
    );
    // More failed checks than one prompt holds.
    let mut many = red(5);
    for n in 0..crate::model_repair_decide::MAX_FAILED_CHECKS {
        let mut c = many.checks[0].clone();
        c.name = format!("job{n}");
        many.checks.push(c);
    }
    let (exec, _) = red_pass(vec![many], true, &red_config(true), Some(LOG));
    let body = handoff_body(&exec);
    assert!(
        body.contains("too many failed checks to repair automatically"),
        "{body}"
    );
}

/// Nobody works on any branch; the notices sent.
#[derive(Default)]
struct NobodyThere(RefCell<Vec<crate::notify::Notice>>);

impl crate::notify::Notifier for NobodyThere {
    fn working_session(&self, _project: &str, _branch: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn notice(&self, notice: &crate::notify::Notice) -> Result<Sent, String> {
        self.0.borrow_mut().push(notice.clone());
        Ok(Sent::Developers)
    }
}

fn offering_pass(pulls: Vec<PullRequest>, repair: &RepairConfig) -> (Recording, Outcome) {
    let exec = Recording::default();
    let snapshot = Snapshot {
        repo: "acme/shop".into(),
        default_branch: "main".into(),
        pulls,
        main: MainInput::default(),
        can_queue: true,
        warnings: vec![],
    };
    let config = Config {
        notify: Some(crate::decide::NotifyTo {
            project: "shop".into(),
            repo: "acme/shop".into(),
        }),
        offer_secs: Some(3600),
        ..Config::default()
    };
    let out = run_with(
        &Repo(snapshot),
        &exec,
        Some(&NobodyThere::default()),
        &MemoryStore::default(),
        true,
        "acme/shop",
        LATER,
        &config,
        Some(repair),
    )
    .unwrap();
    (exec, out)
}

#[test]
fn the_model_repair_runs_before_the_offer_and_the_offer_before_the_hand_over() {
    let c = config(false);
    let (exec, out) = offering_pass(vec![conflict(5)], &c);
    assert_eq!(exec.model_repairs.borrow().len(), 1, "{}", out.report);
    assert!(exec.writes.borrow().is_empty(), "{}", out.report);
    // The model could not: the reason notice goes to the branch first, no label yet.
    let mut pr = conflict(5);
    model_run(&mut pr, Some("unresolved"), None);
    let (exec, out) = offering_pass(vec![pr], &c);
    assert!(exec.model_repairs.borrow().is_empty());
    let writes = exec.writes.borrow();
    assert_eq!(writes.len(), 1, "{}", out.report);
    assert!(
        matches!(&writes[0][0], Write::Notice { notice, .. }
            if notice.reason == crate::notify::Reason::NotMerging),
        "{:?}",
        writes[0]
    );
    assert!(!writes[0].iter().any(|w| matches!(w, Write::Label { .. })));
}

#[test]
fn a_model_repair_is_logged_in_the_store_counted_in_the_metrics_and_shown_on_the_page() {
    let repo = "metrics-test/repairs";
    let mut c = RepairSection {
        fast_check: vec!["cargo".into(), "check".into()],
        model: Some(ModelRepairSection::default()),
        ..RepairSection::default()
    }
    .config(repo)
    .unwrap();
    c.on_gitea = false;
    let mut pr = conflict(5);
    pr.head_repo = Some(repo.into());
    pr.url = "https://forge.example.com/metrics-test/repairs/pull/5".into();
    let snapshot = Snapshot {
        repo: repo.into(),
        default_branch: "main".into(),
        pulls: vec![pr],
        main: MainInput::default(),
        can_queue: true,
        warnings: vec![],
    };
    let tokens = |kind: &str| {
        crate::metrics::global_sum(
            "lineworker_repair_tokens_total",
            &[("repository", repo), ("kind", kind)],
        )
    };
    let runs = || {
        crate::metrics::global_sum(
            "lineworker_repairs_total",
            &[
                ("repository", repo),
                ("case", "conflict"),
                ("outcome", "pushed"),
                ("model", "claude-haiku-5-5"),
            ],
        )
    };
    let cost =
        || crate::metrics::global_sum("lineworker_repair_cost_usd_total", &[("repository", repo)]);
    let (runs0, input0, cache0, cost0) = (runs(), tokens("input"), tokens("cache_read"), cost());
    let store = MemoryStore::default();
    let exec = Recording::default();
    let out = run_with(
        &Repo(snapshot),
        &exec,
        None,
        &store,
        true,
        repo,
        LATER,
        &Config::default(),
        Some(&c),
    )
    .unwrap();
    assert_eq!(exec.model_repairs.borrow().len(), 1, "{}", out.report);
    let logged = crate::repair_log::parse_lines(&store.repairs().unwrap());
    assert_eq!(logged.len(), 1, "{}", out.report);
    let r = &logged[0];
    // When it returned, by the executor's clock (this one's is the real one).
    assert!(r.number == 5 && r.at > 0);
    assert_eq!(
        r.url,
        "https://forge.example.com/metrics-test/repairs/pull/5"
    );
    assert_eq!(runs() - runs0, 1.0);
    assert_eq!(tokens("input") - input0, 2000.0);
    assert_eq!(tokens("cache_read") - cache0, 120_000.0);
    assert!((cost() - cost0 - 0.04).abs() < 1e-9);
    assert!(
        crate::stats::global()
            .repairs()
            .iter()
            .any(|x| x.repo == repo && x.number == 5)
    );
}

/// A green pull request held by two unresolved threads of the review bot.
fn threaded(number: u64) -> PullRequest {
    let mut pr = pull(T);
    pr.number = number;
    pr.head = format!("h{number}");
    pr.head_branch = format!("fix/{number}");
    pr.queue = crate::model::Queue::NotQueued;
    pr.review_threads = ["PRRT_1", "PRRT_2"]
        .iter()
        .map(|id| crate::model::ReviewThread {
            id: id.to_string(),
            author: "kilo-code-bot".into(),
            path: "src/lib.rs".into(),
            line: Some(3),
            body: format!("finding {id}"),
            ..Default::default()
        })
        .collect();
    pr
}

fn threads_pass(pulls: Vec<PullRequest>, repair: &RepairConfig) -> (Recording, Outcome) {
    let exec = Recording::default();
    let snapshot = Snapshot {
        repo: "acme/shop".into(),
        default_branch: "main".into(),
        pulls,
        main: MainInput::default(),
        can_queue: true,
        warnings: vec![],
    };
    let mut config = Config::default();
    config.rules.review_bots = vec!["kilo-code-bot".into()];
    let out = run_with(
        &Repo(snapshot),
        &exec,
        None,
        &MemoryStore::default(),
        true,
        "acme/shop",
        LATER,
        &config,
        Some(repair),
    )
    .unwrap();
    (exec, out)
}

fn threads_config(on: bool) -> RepairConfig {
    let mut c = config(false);
    if on {
        c.model.as_mut().unwrap().cases = vec![crate::model_repair_decide::Case::Threads];
    }
    c
}

#[test]
fn unresolved_bot_threads_go_to_the_model_with_their_text_where_opted_in() {
    let (exec, out) = threads_pass(vec![threaded(5)], &threads_config(true));
    let tasks = exec.model_repairs.borrow();
    assert_eq!(tasks.len(), 1, "{}", out.report);
    assert_eq!(tasks[0].case, crate::model_repair_decide::Case::Threads);
    assert_eq!(
        tasks[0]
            .threads
            .iter()
            .map(|t| t.id.as_str())
            .collect::<Vec<_>>(),
        ["PRRT_1", "PRRT_2"]
    );
    assert_eq!(tasks[0].threads[0].text, "finding PRRT_1");
    assert!(!handed(&exec), "{}", out.report);
}

#[test]
fn without_the_opt_in_the_threads_go_to_a_person_as_before() {
    let (exec, out) = threads_pass(vec![threaded(5)], &threads_config(false));
    assert!(exec.model_repairs.borrow().is_empty(), "{}", out.report);
    assert!(handed(&exec), "{}", out.report);
}

#[test]
fn threads_the_model_already_tried_on_this_head_go_to_a_person() {
    let mut tried = threaded(5);
    model_run(&mut tried, None, None);
    let (exec, out) = threads_pass(vec![tried], &threads_config(true));
    assert!(exec.model_repairs.borrow().is_empty(), "{}", out.report);
    assert!(handed(&exec), "{}", out.report);
}
