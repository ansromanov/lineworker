use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use super::*;
use crate::act::{Write, Writer};
use crate::model_access::Share;
use crate::model_repair_decide::{Case, FailedLog, ModelRepairSection, ThreadTask};
use crate::model_share::Windows;
use crate::model_usage::{ModelReport, Usage};
use crate::repair_decide::RepairSection;
use crate::workspace::{Ran, Remote, Seal, Workspace, Workspaces};

const T: Time = 1_800_000_000;

type Log = Rc<RefCell<Vec<String>>>;

#[derive(Clone)]
struct Fake {
    log: Log,
    conflicts: Vec<String>,
    /// What the working copy differs in after the model ran.
    changed: Vec<String>,
    markers_left: Vec<String>,
    /// Changed paths that are symlinks, go through one, or are gitlinks.
    special: Vec<String>,
    check_ok: bool,
}

impl Fake {
    fn new(log: &Log) -> Fake {
        Fake {
            log: log.clone(),
            conflicts: vec!["src/lib.rs".into()],
            changed: vec!["src/lib.rs".into()],
            markers_left: vec![],
            special: vec![],
            check_ok: true,
        }
    }
    fn note(&self, s: String) {
        self.log.borrow_mut().push(s);
    }
}

impl Workspace for Fake {
    fn checkout(
        &mut self,
        _r: &Remote,
        branch: &str,
        head: &str,
        base: &str,
    ) -> Result<(), String> {
        self.note(format!("checkout {branch}@{head} {base}"));
        Ok(())
    }
    fn merge(&mut self, base: &str) -> Result<Vec<String>, String> {
        self.note(format!("merge {base}"));
        Ok(self.conflicts.clone())
    }
    fn take_theirs(&mut self, _paths: &[String]) -> Result<(), String> {
        self.note("theirs".into());
        Ok(())
    }
    fn seal(&mut self) -> Result<Seal, String> {
        self.note("seal".into());
        Ok(Seal {
            tree: "t".into(),
            state: "s".into(),
        })
    }
    fn run(&mut self, argv: &[String], _timeout: Duration) -> Result<Ran, String> {
        self.note(format!("run {}", argv.join(" ")));
        Ok(Ran {
            ok: self.check_ok,
            timed_out: false,
            code: Some(if self.check_ok { 0 } else { 1 }),
            output: if self.check_ok {
                "ok"
            } else {
                "error[E0425]: oops"
            }
            .into(),
        })
    }
    fn changes(&mut self, _seal: &Seal) -> Result<Vec<String>, String> {
        self.note("changes".into());
        Ok(self.changed.clone())
    }
    fn stage(&mut self, paths: &[String]) -> Result<(), String> {
        self.note(format!("stage {}", paths.join(",")));
        Ok(())
    }
    fn commit(&mut self, _message: &str) -> Result<String, String> {
        self.note("commit".into());
        Ok("beefcafe99".into())
    }
    fn push(&mut self, branch: &str) -> Result<(), String> {
        self.note(format!("push {branch}"));
        Ok(())
    }
    fn path(&self) -> Option<PathBuf> {
        Some(PathBuf::from("/work"))
    }
    fn conflict_diff(&mut self) -> Result<String, String> {
        self.note("diff".into());
        Ok("<<<<<<< HEAD\na\n=======\nb\n>>>>>>> main\n".into())
    }
    fn conflict_markers(&mut self, paths: &[String]) -> Result<Vec<String>, String> {
        self.note(format!("markers {}", paths.join(",")));
        Ok(self.markers_left.clone())
    }
    fn special_paths(&mut self, paths: &[String]) -> Result<Vec<String>, String> {
        self.note(format!("special {}", paths.join(",")));
        Ok(self.special.clone())
    }
}

struct Open(Fake);

impl Workspaces for Open {
    fn open(&self) -> Result<Box<dyn Workspace>, String> {
        Ok(Box::new(self.0.clone()))
    }
}

/// A runner that answers with a set report and logs what it was asked.
struct Runner {
    log: Log,
    answer: Result<ModelReport, String>,
    /// What searching the working copy for the credential finds.
    scan: Result<Option<String>, String>,
}

impl ModelRunner for Runner {
    fn run(&self, run: &ModelRun<'_>) -> Result<ModelReport, String> {
        self.log.borrow_mut().push(format!(
            "model {} turns={} dir={} prompt={}B",
            run.model,
            run.max_turns,
            run.dir.display(),
            run.prompt.len()
        ));
        assert!(run.prompt.contains("BEGIN DATA") && run.prompt.contains("src/lib.rs"));
        assert_eq!(run.dir, Path::new("/work"));
        self.answer.clone()
    }
    fn scan(&self, dir: &Path) -> Result<Option<String>, String> {
        assert_eq!(dir, Path::new("/work"));
        self.scan.clone()
    }
}

/// The log, the comment bodies, and the head the pull request has now (`None`: the forge cannot
/// say).
struct Forge(Log, RefCell<Vec<String>>, Option<String>);

impl Writer for Forge {
    fn pull_head(&self, _repo: &str, _number: u64) -> Option<Result<String, String>> {
        self.2.clone().map(Ok)
    }
    fn default_branch(&self, _repo: &str) -> Option<Result<String, String>> {
        Some(Ok("main".into()))
    }
    fn write(&self, _repo: &str, write: &Write) -> Result<(), String> {
        if let Write::ResolveThread {
            thread_id, body, ..
        } = write
        {
            self.0.borrow_mut().push(format!("resolve {thread_id}"));
            self.1.borrow_mut().push(body.clone());
        }
        if let Write::Comment { body, .. } = write {
            let first = body.lines().next().unwrap_or_default().to_string();
            self.0.borrow_mut().push(format!("comment {first}"));
            self.1.borrow_mut().push(body.clone());
        }
        Ok(())
    }
    fn can_rerun(&self) -> bool {
        false
    }
}

fn task() -> Task {
    let mut config = RepairSection {
        fast_check: vec!["check".into()],
        model: Some(ModelRepairSection::default()),
        ..RepairSection::default()
    }
    .config("acme/shop")
    .unwrap();
    config.on_gitea = false;
    Task {
        repo: "acme/shop".into(),
        number: 7,
        head: "h1".into(),
        branch: "fix/login".into(),
        base: "main".into(),
        default_branch: "main".into(),
        project: None,
        config,
        case: Case::Conflict,
        logs: vec![],
        threads: vec![],
        claim_first: false,
        proposal: false,
    }
}

fn report(result: &str) -> ModelReport {
    ModelReport {
        model: "claude-haiku-5-5".into(),
        result: result.into(),
        turns: 6,
        cost_usd: 0.04,
        usage: Usage {
            input: 2000,
            output: 1000,
            cache_read: 120_000,
            cache_write: 7000,
        },
        ..ModelReport::default()
    }
}

/// Runs one attempt; the report, the log and the comments written.
fn attempt(
    change: impl FnOnce(&mut Fake),
    answer: Result<ModelReport, String>,
) -> (Report, Vec<String>, Vec<String>) {
    attempt_on(&task(), change, answer)
}

/// [`attempt`] of `task`.
fn attempt_on(
    task: &Task,
    change: impl FnOnce(&mut Fake),
    answer: Result<ModelReport, String>,
) -> (Report, Vec<String>, Vec<String>) {
    attempt_scanning(task, change, answer, Ok(None))
}

/// [`attempt_on`] where searching the working copy for the credential gives `scan`.
fn attempt_scanning(
    task: &Task,
    change: impl FnOnce(&mut Fake),
    answer: Result<ModelReport, String>,
    scan: Result<Option<String>, String>,
) -> (Report, Vec<String>, Vec<String>) {
    let log: Log = Rc::default();
    let mut fake = Fake::new(&log);
    change(&mut fake);
    let forge = Forge(log.clone(), RefCell::default(), None);
    let runner = Runner {
        log: log.clone(),
        answer,
        scan,
    };
    let remote = Remote::new("https://forge.example.com/acme/shop.git", None);
    let gate = crate::model_repair_decide::Gate::default();
    let r = run(
        &Open(fake),
        &runner,
        &forge,
        None,
        &remote,
        task,
        "lineworker@test",
        T,
        &gate,
    )
    .unwrap();
    let log = log.borrow().clone();
    let comments = forge.1.borrow().clone();
    (r, log, comments)
}

#[test]
fn a_resolved_conflict_whose_check_passes_is_pushed_as_one_merge_commit() {
    let (r, log, comments) = attempt(|_| {}, Ok(report("fixed\nLINEWORKER: RESOLVED")));
    assert_eq!(r.pushed.as_deref(), Some("beefcafe99"));
    let model_line = log
        .iter()
        .find(|l| l.starts_with("model "))
        .unwrap()
        .clone();
    assert!(
        model_line.starts_with("model haiku turns=20 dir=/work"),
        "{model_line}"
    );
    assert_eq!(
        log.iter()
            .filter(|l| !l.starts_with("model "))
            .cloned()
            .collect::<Vec<_>>(),
        vec![
            "checkout fix/login@h1 main",
            "merge main",
            "diff",
            "stage src/lib.rs",
            "seal",
            "run check",
            "changes",
            "special src/lib.rs",
            "markers src/lib.rs",
            "stage src/lib.rs",
            "commit",
            "comment <!-- lineworker: claimed -->",
            "push fix/login",
            "comment <!-- lineworker: released -->",
            "comment <!-- lineworker: model-repair from=h1 pushed=beefcafe99 -->",
        ]
    );
    let body = comments.last().unwrap();
    assert!(body.contains("`check` passed"), "{body}");
    assert!(
        body.contains(
            "claude-haiku-5-5 · 6 turns · 130k tokens (120k from cache) · $0.04 at list price"
        ),
        "{body}"
    );
}

#[test]
fn a_model_that_says_it_cannot_resolve_pushes_nothing_and_is_marked_unresolved() {
    let (r, log, comments) = attempt(
        |_| {},
        Ok(report("LINEWORKER: UNRESOLVED both sides changed the API")),
    );
    assert_eq!(r.pushed, None);
    assert!(!log.iter().any(|l| l.starts_with("run ") || l == "commit"));
    let body = comments.last().unwrap();
    assert!(
        body.starts_with("<!-- lineworker: model-repair from=h1 pushed=none why=unresolved -->")
    );
    assert!(body.contains("both sides changed the API") && body.contains("needs a person"));
}

#[test]
fn another_model_a_failed_run_or_silence_is_a_failed_attempt() {
    let mut sonnet = report("LINEWORKER: RESOLVED");
    sonnet.model = "claude-sonnet-5-5".into();
    let mut errored = report("Error: max turns");
    errored.is_error = true;
    errored.subtype = "error_max_turns".into();
    for (answer, says) in [
        (Ok(sonnet), "claude-sonnet-5-5"),
        (Ok(errored), "error_max_turns"),
        (Ok(report("I changed some things")), "did not say"),
        (Err("timed out after 900 s".to_string()), "timed out"),
    ] {
        let (r, log, comments) = attempt(|_| {}, answer);
        assert_eq!(r.pushed, None);
        assert!(!log.iter().any(|l| l == "commit"), "{log:?}");
        let body = comments.last().unwrap();
        assert!(
            body.starts_with("<!-- lineworker: model-repair from=h1 pushed=none -->"),
            "{body}"
        );
        assert!(body.contains(says), "{says}: {body}");
    }
}

#[test]
fn a_failed_run_says_what_the_model_answered() {
    // As Claude Code reports an API error: an error whose subtype is "success".
    let mut failed = report("API Error: 529 overloaded");
    failed.is_error = true;
    failed.subtype = "success".into();
    let (_, _, comments) = attempt(|_| {}, Ok(failed));
    let body = comments.last().unwrap();
    assert!(body.contains("API Error: 529 overloaded"), "{body}");
    assert!(!body.contains("ended with success"), "{body}");
}

#[test]
fn a_usage_limit_is_recorded_with_its_reset_and_pushes_nothing() {
    let mut limited = report("Claude AI usage limit reached|1800007200");
    limited.is_error = true;
    let (r, _, comments) = attempt(|_| {}, Ok(limited));
    assert_eq!(r.pushed, None);
    assert_eq!(
        r.line,
        "tried to repair the conflict with a model: the model's usage limit holds model runs until 2027-01-15 10:00 UTC; nothing was pushed"
    );
    let body = comments.last().unwrap();
    assert!(
        body.starts_with(
            "<!-- lineworker: model-repair from=h1 pushed=none why=usage-limit until=1800007200 -->"
        ),
        "{body}"
    );
    let mut unknown = report("You've hit your limit · resets 3pm");
    unknown.is_error = true;
    let (_, _, comments) = attempt(|_| {}, Ok(unknown));
    let body = comments.last().unwrap();
    assert!(
        body.contains(&format!("until={}", T + crate::model_usage::LIMIT_BACKOFF)),
        "{body}"
    );
    assert!(body.contains("could not be read"), "{body}");
}

#[test]
fn a_failed_check_a_denied_path_or_a_marker_left_pushes_nothing() {
    let resolved = || Ok(report("LINEWORKER: RESOLVED"));
    let (r, _, comments) = attempt(|f| f.check_ok = false, resolved());
    assert_eq!(r.pushed, None);
    assert!(comments.last().unwrap().contains("E0425"));
    let (r, log, comments) = attempt(
        |f| f.changed = vec!["src/lib.rs".into(), ".github/workflows/ci.yml".into()],
        resolved(),
    );
    assert_eq!(r.pushed, None);
    assert!(!log.iter().any(|l| l == "commit"));
    assert!(
        comments
            .last()
            .unwrap()
            .contains(".github/workflows/ci.yml")
    );
    let (r, _, comments) = attempt(|f| f.markers_left = vec!["src/lib.rs".into()], resolved());
    assert_eq!(r.pushed, None);
    assert!(comments.last().unwrap().contains("conflict markers"));
}

#[test]
fn a_merge_without_a_conflict_runs_no_model() {
    let (r, log, _) = attempt(|f| f.conflicts = vec![], Ok(report("LINEWORKER: RESOLVED")));
    assert_eq!(r.pushed, None);
    assert!(!log.iter().any(|l| l.starts_with("model ")));
}

#[test]
fn the_dry_run_says_what_would_run_but_not_the_prompt() {
    let d = describe(&task());
    for part in [
        "claude -p",
        "haiku",
        "Read, Edit, Write, Glob, Grep",
        "20 turns",
        "900 s",
        "bytes",
        "estimate",
        "`check`",
    ] {
        assert!(d.contains(part), "{part}: {d}");
    }
    assert!(!d.contains("BEGIN DATA"));
}

#[test]
fn a_symlink_or_a_gitlink_in_the_change_pushes_nothing() {
    let (r, log, comments) = attempt(
        |f| {
            f.changed = vec!["src/lib.rs".into(), "docs".into()];
            f.special = vec!["docs".into()];
        },
        Ok(report("LINEWORKER: RESOLVED")),
    );
    assert_eq!(r.pushed, None);
    assert!(!log.iter().any(|l| l == "commit"));
    let body = comments.last().unwrap();
    assert!(
        body.contains("symlink") && body.contains("`docs`") || body.contains("docs"),
        "{body}"
    );
}

#[test]
fn a_model_that_leaves_its_credential_in_the_working_copy_pushes_nothing() {
    let (r, log, comments) = attempt_scanning(
        &task(),
        |_| {},
        Ok(report("LINEWORKER: RESOLVED")),
        Ok(Some("src/lib.rs".into())),
    );
    assert_eq!(r.pushed, None);
    // Nothing was checked or committed after it.
    assert!(!log.iter().any(|l| l.starts_with("run ") || l == "commit"));
    let body = comments.last().unwrap();
    assert!(
        body.starts_with("<!-- lineworker: model-repair from=h1 pushed=none why=unresolved -->"),
        "{body}"
    );
    // The file is named; the credential is not (the fake never knew it).
    assert!(
        body.contains("src/lib.rs") && body.contains("working copy"),
        "{body}"
    );
}

#[test]
fn a_working_copy_that_cannot_be_searched_for_the_credential_pushes_nothing() {
    let (r, log, comments) = attempt_scanning(
        &task(),
        |_| {},
        Ok(report("LINEWORKER: RESOLVED")),
        Err("src: permission denied".into()),
    );
    assert_eq!(r.pushed, None);
    assert!(!log.iter().any(|l| l.starts_with("run ") || l == "commit"));
    let body = comments.last().unwrap();
    assert!(body.contains("the model failed"), "{body}");
    assert!(body.contains("src: permission denied"), "{body}");
}

/// A runner that counts its runs and answers with a usage limit.
struct Limited(RefCell<usize>);

impl ModelRunner for Limited {
    fn run(&self, _run: &ModelRun<'_>) -> Result<ModelReport, String> {
        *self.0.borrow_mut() += 1;
        let mut r = report("Claude AI usage limit reached|1800007200");
        r.is_error = true;
        Ok(r)
    }
    fn scan(&self, _dir: &Path) -> Result<Option<String>, String> {
        Ok(None)
    }
}

#[test]
fn after_a_usage_limit_the_next_planned_repair_does_not_run_the_model() {
    let log: Log = Rc::default();
    let forge = Forge(log.clone(), RefCell::default(), None);
    let runner = Limited(RefCell::new(0));
    let remote = Remote::new("https://forge.example.com/acme/shop.git", None);
    let gate = crate::model_repair_decide::Gate::default();
    let open = Open(Fake::new(&log));
    let go = || {
        run(
            &open,
            &runner,
            &forge,
            None,
            &remote,
            &task(),
            "lineworker@test",
            T,
            &gate,
        )
        .unwrap()
    };
    let first = go();
    assert_eq!(first.pushed, None);
    let comments = forge.1.borrow().len();
    let second = go();
    assert_eq!(
        *runner.0.borrow(),
        1,
        "the model ran again after its usage limit"
    );
    assert_eq!(second.pushed, None);
    assert!(second.line.starts_with("left out "), "{}", second.line);
    // Nothing is written for the skipped one.
    assert_eq!(forge.1.borrow().len(), comments);
}

/// A runner that reads the subscription's usage as `usage` says and counts its runs.
struct Shared {
    usage: Result<Windows, String>,
    runs: RefCell<usize>,
}

impl ModelRunner for Shared {
    fn usage(&self, model: &str) -> Result<Windows, String> {
        assert_eq!(model, "haiku");
        self.usage.clone()
    }
    fn run(&self, _run: &ModelRun<'_>) -> Result<ModelReport, String> {
        *self.runs.borrow_mut() += 1;
        Err("the model was not meant to answer".into())
    }
    fn scan(&self, _dir: &Path) -> Result<Option<String>, String> {
        Ok(None)
    }
}

fn shared_run(usage: Result<Windows, String>, share: bool) -> (Report, usize, usize) {
    let log: Log = Rc::default();
    let forge = Forge(log.clone(), RefCell::default(), None);
    let runner = Shared {
        usage,
        runs: RefCell::new(0),
    };
    let mut t = task();
    if share {
        t.config
            .model
            .as_mut()
            .unwrap()
            .access
            .subscription_max_share_5h = Some(Share(800_000));
    }
    let remote = Remote::new("https://forge.example.com/acme/shop.git", None);
    let r = run(
        &Open(Fake::new(&log)),
        &runner,
        &forge,
        None,
        &remote,
        &t,
        "lineworker@test",
        T,
        &crate::model_repair_decide::Gate::default(),
    )
    .unwrap();
    let (runs, comments) = (*runner.runs.borrow(), forge.1.borrow().len());
    (r, runs, comments)
}

fn five(utilization: f64) -> Result<Windows, String> {
    Ok(Windows {
        five_hour: Some(crate::model_share::Window {
            utilization,
            resets_at: 1_800_007_200,
        }),
        week: None,
    })
}

#[test]
fn a_window_over_its_share_leaves_the_repair_out_before_anything_is_claimed_or_written() {
    let (r, runs, comments) = shared_run(five(0.9), true);
    assert_eq!((runs, comments, r.pushed.as_deref()), (0, 0, None));
    assert!(!r.spent && r.record.is_none());
    assert!(r.line.starts_with("left out "), "{}", r.line);
    assert!(
        r.line.contains("five-hour") && r.line.contains("2027-"),
        "{}",
        r.line
    );
}

#[test]
fn unreadable_usage_with_a_share_set_leaves_the_repair_out() {
    let (r, runs, comments) = shared_run(Err("no reading".into()), true);
    assert_eq!((runs, comments), (0, 0));
    assert!(
        r.line.contains("unknown") && r.line.contains("no reading"),
        "{}",
        r.line
    );
}

#[test]
fn room_in_the_window_or_no_share_lets_the_model_run() {
    for (usage, share) in [(five(0.1), true), (Err("never asked".into()), false)] {
        let (_, runs, _) = shared_run(usage, share);
        assert_eq!(runs, 1);
    }
}

#[test]
fn a_failed_login_is_a_configuration_problem_with_no_comment_and_no_push() {
    let failed =
        crate::model_usage::parse_report(include_str!("testdata/claude_result_auth_error.json"))
            .unwrap();
    let log: Log = Rc::default();
    let forge = Forge(log.clone(), RefCell::default(), None);
    let runner = Runner {
        log: log.clone(),
        answer: Ok(failed),
        scan: Ok(None),
    };
    let remote = Remote::new("https://forge.example.com/acme/shop.git", None);
    let gate = crate::model_repair_decide::Gate::default();
    let e = run(
        &Open(Fake::new(&log)),
        &runner,
        &forge,
        None,
        &remote,
        &task(),
        "lineworker@test",
        T,
        &gate,
    )
    .unwrap_err();
    assert!(e.starts_with(crate::act::CONFIG), "{e}");
    assert!(e.contains("Failed to authenticate"), "{e}");
    assert!(
        forge.1.borrow().is_empty(),
        "no comment: {:?}",
        forge.1.borrow()
    );
    let log = log.borrow();
    assert!(
        !log.iter().any(|l| l == "commit" || l.starts_with("push")),
        "{log:?}"
    );
    assert_eq!(gate.until(), None);
}

/// A red-checks repair of `test`, whose log names the file to fix.
fn red_task() -> Task {
    let mut t = task();
    t.case = Case::RedChecks;
    t.config.model.as_mut().unwrap().cases = vec![Case::Conflict, Case::RedChecks];
    t.logs = vec![FailedLog {
        check: "test".into(),
        log: "error[E0599]: no method `run` at src/lib.rs:3".into(),
    }];
    t
}

#[test]
fn a_fixed_red_check_is_pushed_as_one_ordinary_commit_on_the_head_without_a_merge() {
    let (r, log, comments) = attempt_on(
        &red_task(),
        |_| {},
        Ok(report("fixed\nLINEWORKER: RESOLVED")),
    );
    assert_eq!(
        r.pushed.as_deref(),
        Some("beefcafe99"),
        "{log:?} {comments:?}"
    );
    assert_eq!(
        log.iter()
            .filter(|l| !l.starts_with("model "))
            .cloned()
            .collect::<Vec<_>>(),
        vec![
            "checkout fix/login@h1 main",
            "seal",
            "run check",
            "changes",
            "special src/lib.rs",
            "stage src/lib.rs",
            "commit",
            "comment <!-- lineworker: claimed -->",
            "push fix/login",
            "comment <!-- lineworker: released -->",
            "comment <!-- lineworker: model-repair case=red from=h1 pushed=beefcafe99 -->",
        ]
    );
    let body = comments.last().unwrap();
    assert!(body.contains("failed check"), "{body}");
    assert!(body.contains("`test`"), "{body}");
    assert!(body.contains("`check` passed"), "{body}");
    assert!(body.contains("6 turns"), "{body}");
    assert!(!body.contains("merge"), "{body}");
    assert!(
        r.line
            .starts_with("did repair the failed checks with a model: pushed beefcaf "),
        "{}",
        r.line
    );
}

#[test]
fn a_red_checks_run_that_changes_nothing_or_a_denied_path_or_fails_its_check_pushes_nothing() {
    let resolved = || Ok(report("LINEWORKER: RESOLVED"));
    let (r, log, comments) = attempt_on(&red_task(), |f| f.changed = vec![], resolved());
    assert_eq!(r.pushed, None);
    assert!(!log.iter().any(|l| l == "commit"), "{log:?}");
    assert!(
        comments
            .last()
            .unwrap()
            .starts_with("<!-- lineworker: model-repair case=red from=h1 pushed=none -->")
    );
    assert!(comments.last().unwrap().contains("changed nothing"));
    let (r, _, comments) = attempt_on(
        &red_task(),
        |f| f.changed = vec![".github/workflows/ci.yml".into()],
        resolved(),
    );
    assert_eq!(r.pushed, None);
    assert!(
        comments
            .last()
            .unwrap()
            .contains(".github/workflows/ci.yml")
    );
    let (r, _, comments) = attempt_on(
        &red_task(),
        |f| {
            f.changed = vec!["src/lib.rs".into(), "link".into()];
            f.special = vec!["link".into()];
        },
        resolved(),
    );
    assert_eq!(r.pushed, None);
    assert!(comments.last().unwrap().contains("symlink"));
    let (r, _, comments) = attempt_on(&red_task(), |f| f.check_ok = false, resolved());
    assert_eq!(r.pushed, None);
    assert!(comments.last().unwrap().contains("E0425"));
    let (r, _, comments) = attempt_on(
        &red_task(),
        |_| {},
        Ok(report(
            "LINEWORKER: UNRESOLVED the test needs a design decision",
        )),
    );
    assert_eq!(r.pushed, None);
    assert!(comments.last().unwrap().starts_with(
        "<!-- lineworker: model-repair case=red from=h1 pushed=none why=unresolved -->"
    ));
}

#[test]
fn the_dry_run_of_red_checks_names_the_failed_checks_and_the_log_cap() {
    let d = describe(&red_task());
    for part in [
        "failed checks",
        "`test`",
        "claude -p",
        "one commit",
        "`check`",
    ] {
        assert!(d.contains(part), "{part}: {d}");
    }
    assert!(!d.contains("merge commit") && !d.contains("E0599"), "{d}");
}

#[test]
fn only_a_failure_before_the_model_ran_spends_no_model_run() {
    let failed = |stage: &'static str| ModelOutcome::Failed {
        stage,
        why: "x".into(),
    };
    let ran = Some(report("LINEWORKER: RESOLVED"));
    let cases = [
        (failed("checkout"), None, false),
        (failed("merge"), None, false),
        (failed("fetch"), None, false),
        // In a Job, lineworker checks out again after the model ran.
        (failed("checkout"), ran.clone(), true),
        (failed("model"), None, true),
        (failed("fast check"), None, true),
        (failed("paths"), ran.clone(), true),
        (failed("job"), None, true),
        (
            ModelOutcome::Unresolved { why: "no".into() },
            ran.clone(),
            true,
        ),
        (ModelOutcome::Pushed { commit: "c".into() }, ran, true),
    ];
    for (outcome, report, want) in cases {
        let a = ModelAttempt {
            outcome: outcome.clone(),
            files: vec![],
            check: None,
            report,
            answers: vec![],
        };
        assert_eq!(spent(&a), want, "{outcome:?}");
    }
}

/// [`attempt_on`] with the pull request's head now `head`, no notifier.
fn attempt_head(task: &Task, head: &str) -> (Report, Vec<String>, Vec<String>) {
    let log: Log = Rc::default();
    let forge = Forge(log.clone(), RefCell::default(), Some(head.into()));
    let runner = Runner {
        log: log.clone(),
        answer: Ok(report("fixed\nLINEWORKER: RESOLVED")),
        scan: Ok(None),
    };
    let remote = Remote::new("https://forge.example.com/acme/shop.git", None);
    let r = run(
        &Open(Fake::new(&log)),
        &runner,
        &forge,
        None,
        &remote,
        task,
        "lineworker@test",
        T,
        &crate::model_repair_decide::Gate::default(),
    )
    .unwrap();
    let (log, comments) = (log.borrow().clone(), forge.1.borrow().clone());
    (r, log, comments)
}

#[test]
fn a_head_that_moved_during_the_repair_is_dropped_as_superseded_and_never_pushed() {
    let (r, log, comments) = attempt_head(&task(), "h2");
    assert_eq!(r.pushed, None);
    assert!(!log.iter().any(|l| l.starts_with("push ")), "{log:?}");
    // The claim made around the push is released at once.
    assert_eq!(
        &log[log.len() - 3..],
        [
            "comment <!-- lineworker: claimed -->",
            "comment <!-- lineworker: released -->",
            "comment <!-- lineworker: model-repair from=h1 pushed=none -->"
        ]
    );
    assert_eq!(r.record.unwrap().outcome, "superseded");
    assert!(comments.last().unwrap().contains("moved"), "{comments:?}");
    assert!(
        r.line.contains("superseded") || r.line.contains("moved"),
        "{}",
        r.line
    );
}

#[test]
fn a_head_that_did_not_move_is_pushed_as_before() {
    let (r, log, _) = attempt_head(&task(), "h1");
    assert_eq!(r.pushed.as_deref(), Some("beefcafe99"));
    assert!(log.iter().any(|l| l == "push fix/login"));
}

#[test]
fn a_claim_made_before_the_repair_holds_the_branch_through_the_model_run_and_is_released() {
    let mut t = task();
    t.claim_first = true;
    let (r, log, _) = attempt_head(&t, "h1");
    assert_eq!(r.pushed.as_deref(), Some("beefcafe99"));
    let at = |what: &str| log.iter().position(|l| l.contains(what)).unwrap();
    assert!(at("claimed") < at("checkout"), "{log:?}");
    assert!(
        at("model ") < at("push ") && at("push ") < at("released"),
        "{log:?}"
    );
    // One claim and one release, not a second pair around the push.
    assert_eq!(log.iter().filter(|l| l.contains("claimed")).count(), 1);
    assert_eq!(log.iter().filter(|l| l.contains("released")).count(), 1);
}

#[test]
fn a_claim_made_before_the_repair_is_released_when_the_head_moved() {
    let mut t = task();
    t.claim_first = true;
    let (r, log, _) = attempt_head(&t, "h2");
    assert_eq!(r.record.unwrap().outcome, "superseded");
    assert!(!log.iter().any(|l| l.starts_with("push ")));
    assert_eq!(
        log.iter().filter(|l| l.contains("released")).count(),
        1,
        "{log:?}"
    );
}

struct Refuses;

impl crate::notify::Notifier for Refuses {
    fn working_session(&self, _: &str, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn notice(&self, _: &crate::notify::Notice) -> Result<crate::notify::Sent, String> {
        Ok(crate::notify::Sent::Nobody)
    }
    fn can_hold(&self) -> bool {
        true
    }
    fn hold(&self, _: &str, _: &str, _: &str, _: &str) -> Result<String, String> {
        Err("somebody holds it".into())
    }
}

#[test]
fn a_claim_the_notifier_refuses_keeps_the_model_from_running_at_all() {
    let mut t = task();
    t.claim_first = true;
    t.project = Some("shop".into());
    let log: Log = Rc::default();
    let forge = Forge(log.clone(), RefCell::default(), Some("h1".into()));
    let runner = Runner {
        log: log.clone(),
        answer: Ok(report("LINEWORKER: RESOLVED")),
        scan: Ok(None),
    };
    let remote = Remote::new("https://forge.example.com/acme/shop.git", None);
    let r = run(
        &Open(Fake::new(&log)),
        &runner,
        &forge,
        Some(&Refuses),
        &remote,
        &t,
        "lineworker@test",
        T,
        &crate::model_repair_decide::Gate::default(),
    )
    .unwrap();
    assert!(r.record.is_none() && !r.spent && r.pushed.is_none());
    assert!(
        r.line.starts_with("left out the repair with a model"),
        "{}",
        r.line
    );
    let log = log.borrow();
    assert!(
        !log.iter()
            .any(|l| l.starts_with("checkout") || l.starts_with("model ")),
        "{log:?}"
    );
}

/// A repair of two unresolved review threads on `src/lib.rs`.
fn threads_task() -> Task {
    let mut t = task();
    t.case = Case::Threads;
    t.config.model.as_mut().unwrap().cases = vec![Case::Threads];
    t.threads = vec![
        ThreadTask {
            id: "PRRT_1".into(),
            path: "src/lib.rs".into(),
            line: Some(3),
            text: "overflow".into(),
        },
        ThreadTask {
            id: "PRRT_2".into(),
            path: "src/lib.rs".into(),
            line: Some(9),
            text: "rename this".into(),
        },
    ];
    t
}

const BOTH: &str = "done\nLINEWORKER: THREAD 1 FIXED added a bounds check\n\
                    LINEWORKER: THREAD 2 NOT-A-PROBLEM the name is the public API\n\
                    LINEWORKER: RESOLVED";

#[test]
fn a_fix_is_pushed_and_then_lineworker_resolves_the_threads_the_model_addressed() {
    let (r, log, comments) = attempt_on(&threads_task(), |_| {}, Ok(report(BOTH)));
    assert_eq!(r.pushed.as_deref(), Some("beefcafe99"), "{log:?}");
    let pos = |what: &str| log.iter().position(|l| l.starts_with(what)).unwrap();
    assert!(pos("push") < pos("comment <!-- lineworker: model-repair"));
    assert!(pos("comment <!-- lineworker: model-repair") < pos("resolve PRRT_1"));
    assert!(pos("resolve PRRT_1") < pos("resolve PRRT_2"));
    assert!(
        log.contains(
            &"comment <!-- lineworker: model-repair case=threads from=h1 pushed=beefcafe99 -->"
                .to_string()
        ),
        "{log:?}"
    );
    let all = comments.join("\n---\n");
    assert!(
        all.contains("Fixed in beefcaf: added a bounds check"),
        "{all}"
    );
    assert!(
        all.contains("Not a problem: the name is the public API"),
        "{all}"
    );
    assert!(r.line.contains("resolved 2 of 2 threads"), "{}", r.line);
}

#[test]
fn an_answer_without_a_change_resolves_only_the_threads_it_says_are_no_problem() {
    let (r, log, comments) = attempt_on(&threads_task(), |f| f.changed = vec![], Ok(report(BOTH)));
    assert_eq!(r.pushed, None);
    assert!(
        !log.iter().any(|l| l == "commit" || l.starts_with("push")),
        "{log:?}"
    );
    // The fast check has nothing to check without a change.
    assert!(!log.iter().any(|l| l.starts_with("run ")), "{log:?}");
    // "Fixed" with no change is not evidence: that thread stays open and is named for a person.
    assert!(log.contains(&"resolve PRRT_2".to_string()), "{log:?}");
    assert!(!log.contains(&"resolve PRRT_1".to_string()), "{log:?}");
    let all = comments.join("\n---\n");
    assert!(all.contains("pushed=none"), "{all}");
    assert!(
        all.contains("Left open") && all.contains("src/lib.rs:3") && all.contains("overflow"),
        "{all}"
    );
    assert!(r.line.contains("resolved 1 of 2 threads"), "{}", r.line);
}

#[test]
fn nothing_is_resolved_when_the_fix_fails_its_check_or_the_model_gives_up() {
    for (change, answer) in [
        (false, BOTH),
        (true, "LINEWORKER: UNRESOLVED needs a design decision"),
    ] {
        let (r, log, _) = attempt_on(&threads_task(), |f| f.check_ok = change, Ok(report(answer)));
        assert_eq!(r.pushed, None);
        assert!(!log.iter().any(|l| l.starts_with("resolve")), "{log:?}");
    }
}

#[test]
fn a_thread_the_model_names_no_answer_for_stays_open() {
    let (r, log, _) = attempt_on(
        &threads_task(),
        |_| {},
        Ok(report(
            "LINEWORKER: THREAD 1 FIXED added a check\nLINEWORKER: RESOLVED",
        )),
    );
    assert!(r.pushed.is_some());
    assert!(log.contains(&"resolve PRRT_1".to_string()));
    assert!(!log.contains(&"resolve PRRT_2".to_string()), "{log:?}");
}
