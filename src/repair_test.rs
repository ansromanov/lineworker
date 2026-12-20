use std::cell::RefCell;
use std::rc::Rc;

use super::*;
use crate::repair_decide::RepairSection;

const T: Time = 1_800_000_000;

/// What the fake workspace was asked, in order.
type Log = Rc<RefCell<Vec<String>>>;

/// A workspace whose answers are set by the test.
#[derive(Clone)]
struct Fake {
    log: Log,
    conflicts: Vec<String>,
    /// Paths regeneration changes.
    regenerated: Vec<String>,
    regenerate_ok: bool,
    check_ok: bool,
    push_ok: bool,
}

impl Fake {
    fn new(log: &Log) -> Fake {
        Fake {
            log: log.clone(),
            conflicts: vec!["Cargo.lock".into()],
            regenerated: vec!["Cargo.lock".into()],
            regenerate_ok: true,
            check_ok: true,
            push_ok: true,
        }
    }

    fn note(&self, what: String) {
        self.log.borrow_mut().push(what);
    }
}

impl Workspace for Fake {
    fn checkout(
        &mut self,
        remote: &Remote,
        branch: &str,
        head: &str,
        base: &str,
    ) -> Result<(), String> {
        self.note(format!("checkout {} {branch}@{head} {base}", remote.url));
        Ok(())
    }
    fn merge(&mut self, base: &str) -> Result<Vec<String>, String> {
        self.note(format!("merge {base}"));
        Ok(self.conflicts.clone())
    }
    fn take_theirs(&mut self, paths: &[String]) -> Result<(), String> {
        self.note(format!("theirs {}", paths.join(",")));
        Ok(())
    }
    fn run(&mut self, argv: &[String], _timeout: Duration) -> Result<Ran, String> {
        self.note(format!("run {}", argv.join(" ")));
        let ok = if argv[0] == "regen" {
            self.regenerate_ok
        } else {
            self.check_ok
        };
        Ok(Ran {
            ok,
            timed_out: false,
            code: Some(if ok { 0 } else { 1 }),
            output: if ok {
                "fine".into()
            } else {
                "error: it broke".into()
            },
        })
    }
    fn seal(&mut self) -> Result<crate::workspace::Seal, String> {
        self.note("seal".into());
        Ok(crate::workspace::Seal {
            tree: "t".into(),
            state: "s".into(),
        })
    }
    fn changes(&mut self, _seal: &crate::workspace::Seal) -> Result<Vec<String>, String> {
        self.note("changes".into());
        Ok(self.regenerated.clone())
    }
    fn stage(&mut self, paths: &[String]) -> Result<(), String> {
        self.note(format!("stage {}", paths.join(",")));
        Ok(())
    }
    fn commit(&mut self, _message: &str) -> Result<String, String> {
        self.note("commit".into());
        Ok("c0ffee1234".into())
    }
    fn push(&mut self, branch: &str) -> Result<(), String> {
        self.note(format!("push {branch}"));
        if self.push_ok {
            Ok(())
        } else {
            Err("rejected (fetch first)".into())
        }
    }
}

struct Open(Fake);

impl Workspaces for Open {
    fn open(&self) -> Result<Box<dyn Workspace>, String> {
        Ok(Box::new(self.0.clone()))
    }
}

/// A forge that logs comments into the same log.
struct Forge(Log);

impl Writer for Forge {
    fn default_branch(&self, _repo: &str) -> Option<Result<String, String>> {
        Some(Ok("main".into()))
    }
    fn write(&self, _repo: &str, write: &Write) -> Result<(), String> {
        if let Write::Comment { body, .. } = write {
            let first = body.lines().next().unwrap_or_default().to_string();
            self.0.borrow_mut().push(format!("comment {first}"));
        }
        Ok(())
    }
    fn can_rerun(&self) -> bool {
        false
    }
}

fn task() -> Task {
    Task {
        repo: "acme/shop".into(),
        number: 7,
        head: "h1".into(),
        branch: "fix/login".into(),
        base: "main".into(),
        default_branch: "main".into(),
        project: None,
        config: RepairSection {
            regenerable: vec!["Cargo.lock".into()],
            regenerate: vec!["regen".into()],
            fast_check: vec!["check".into(), "--fast".into()],
            ..RepairSection::default()
        }
        .config("acme/shop")
        .unwrap(),
        case: crate::model_repair_decide::Case::Conflict,
        logs: vec![],
        threads: vec![],
        claim_first: false,
        proposal: false,
    }
}

fn attempt_with(change: impl FnOnce(&mut Fake), task: &Task) -> (Report, Vec<String>) {
    let log: Log = Rc::default();
    let mut fake = Fake::new(&log);
    change(&mut fake);
    let forge = Forge(log.clone());
    let remote = Remote::new("https://forge.example.com/acme/shop.git", None);
    let report = run(
        &Open(fake),
        &forge,
        None,
        &remote,
        task,
        "lineworker@test",
        T,
    )
    .unwrap();
    let log = log.borrow().clone();
    (report, log)
}

#[test]
fn a_conflict_in_regenerable_files_is_merged_regenerated_checked_and_pushed_once() {
    let (report, log) = attempt_with(|_| {}, &task());
    assert_eq!(report.pushed.as_deref(), Some("c0ffee1234"));
    assert_eq!(
        log,
        vec![
            "checkout https://forge.example.com/acme/shop.git fix/login@h1 main",
            "merge main",
            "theirs Cargo.lock",
            "seal",
            "run regen",
            "run check --fast",
            "changes",
            "stage Cargo.lock",
            "commit",
            "comment <!-- lineworker: claimed -->",
            "push fix/login",
            "comment <!-- lineworker: released -->",
            "comment <!-- lineworker: repair from=h1 pushed=c0ffee1234 -->",
        ]
    );
}

#[test]
fn a_failing_fast_check_pushes_nothing_and_claims_nothing() {
    let (report, log) = attempt_with(|f| f.check_ok = false, &task());
    assert_eq!(report.pushed, None);
    assert!(
        !log.iter()
            .any(|l| l.starts_with("push") || l.contains("claimed")),
        "{log:?}"
    );
    assert_eq!(
        log.last().unwrap(),
        "comment <!-- lineworker: repair from=h1 pushed=none -->"
    );
    assert!(report.line.contains("fast check failed"), "{}", report.line);
}

#[test]
fn a_conflict_outside_the_regenerable_files_is_unfit_and_runs_nothing() {
    let (report, log) = attempt_with(
        |f| f.conflicts = vec!["Cargo.lock".into(), "src/main.rs".into()],
        &task(),
    );
    assert_eq!(report.pushed, None);
    assert!(
        !log.iter()
            .any(|l| l.starts_with("run") || l.starts_with("theirs")),
        "{log:?}"
    );
    assert_eq!(
        log.last().unwrap(),
        "comment <!-- lineworker: repair from=h1 pushed=none why=unfit -->"
    );
}

#[test]
fn regeneration_that_touches_other_files_pushes_nothing() {
    let (report, log) = attempt_with(
        |f| f.regenerated = vec!["Cargo.lock".into(), "build.rs".into()],
        &task(),
    );
    assert_eq!(report.pushed, None);
    // Checked after the commands ran; nothing is staged, committed or pushed.
    assert!(
        !log.iter()
            .any(|l| l.starts_with("stage") || l == "commit" || l.starts_with("push")),
        "{log:?}"
    );
    assert!(report.line.contains("not regenerable"), "{}", report.line);
}

#[test]
fn a_failed_regeneration_or_push_is_a_failed_attempt() {
    let (report, log) = attempt_with(|f| f.regenerate_ok = false, &task());
    assert_eq!(report.pushed, None);
    assert!(!log.iter().any(|l| l.starts_with("run check")), "{log:?}");
    let (report, log) = attempt_with(|f| f.push_ok = false, &task());
    assert_eq!(report.pushed, None);
    // The claim is released after the refused push.
    assert!(log.iter().any(|l| l.contains("released")), "{log:?}");
    assert_eq!(
        log.last().unwrap(),
        "comment <!-- lineworker: repair from=h1 pushed=none -->"
    );
}

#[test]
fn the_default_branch_or_a_misreadable_branch_is_never_touched() {
    for (branch, base) in [("main", "main"), ("-f", "main"), ("fix/x", "+main")] {
        let mut t = task();
        t.branch = branch.into();
        t.base = base.into();
        let (report, log) = attempt_with(|_| {}, &t);
        assert_eq!(report.pushed, None);
        assert_eq!(log.len(), 1, "{log:?}");
    }
}

#[test]
fn the_dry_run_line_names_the_commands_and_the_files() {
    let mut t = task();
    t.config.regenerate = vec!["sh".into(), "-c".into(), "make index".into()];
    let line = describe(&t);
    assert!(line.contains("\"Cargo.lock\""), "{line}");
    assert!(line.contains("`sh -c \"make index\"`"), "{line}");
    assert!(line.contains("`check --fast`"), "{line}");
    assert!(line.contains("600 s"), "{line}");
}

#[test]
fn the_comment_says_what_was_done() {
    let t = task();
    let a = Attempt {
        outcome: Outcome::Pushed {
            commit: "abcdef123".into(),
        },
        files: vec!["Cargo.lock".into()],
        check: Some((true, String::new())),
    };
    let body = comment(&t, &a);
    let h = crate::markers::history([(body.as_str(), T)]);
    assert_eq!(h.repairs[0].pushed_head.as_deref(), Some("abcdef123"));
    assert!(
        body.contains("`Cargo.lock`")
            && body.contains("`regen`")
            && body.contains("`check --fast`"),
        "{body}"
    );
    let failed = Attempt {
        outcome: Outcome::Failed {
            stage: "fast check",
            why: "it failed: boom".into(),
        },
        files: vec!["Cargo.lock".into()],
        check: Some((false, "boom".into())),
    };
    let body = comment(&t, &failed);
    assert!(body.contains("```\nboom\n```"), "{body}");
}

#[test]
fn the_output_of_a_failed_check_is_scrubbed_before_it_is_posted() {
    let t = task();
    let out = [
        "compiling shop",
        "token ghp_0123456789abcdefghijABCDEFGHIJ012345",
        "github_pat_11ABCDEFG0123456789_abcdefghijklmnop",
        "Authorization: Bearer abc",
        "-----BEGIN OPENSSH PRIVATE KEY-----",
        "blob QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlqa2xtbm9w",
        "error: tests failed",
    ]
    .join("\n");
    let failed = Attempt {
        outcome: Outcome::Failed {
            stage: "fast check",
            why: "it exited with status 1".into(),
        },
        files: vec!["Cargo.lock".into()],
        check: Some((false, out)),
    };
    let body = comment(&t, &failed);
    for secret in ["ghp_", "github_pat_", "Bearer", "BEGIN", "QUJDREVG"] {
        assert!(!body.contains(secret), "{secret} in {body}");
    }
    assert!(
        body.contains("error: tests failed") && body.contains("status 1"),
        "{body}"
    );
}

/// A forge whose default branch became the pull request's branch after the plan was made.
struct Moved(Log);

impl Writer for Moved {
    fn write(&self, repo: &str, write: &Write) -> Result<(), String> {
        Forge(self.0.clone()).write(repo, write)
    }
    fn can_rerun(&self) -> bool {
        false
    }
    fn default_branch(&self, _repo: &str) -> Option<Result<String, String>> {
        Some(Ok("fix/login".into()))
    }
}

#[test]
fn a_branch_that_became_the_default_branch_is_never_pushed() {
    // Read again before the push.
    let log: Log = Rc::default();
    let remote = Remote::new("https://forge.example.com/acme/shop.git", None);
    let report = run(
        &Open(Fake::new(&log)),
        &Moved(log.clone()),
        None,
        &remote,
        &task(),
        "lineworker@test",
        T,
    )
    .unwrap();
    assert_eq!(report.pushed, None, "{report:?}");
    assert!(
        !log.borrow().iter().any(|l| l.starts_with("push")),
        "{:?}",
        log.borrow()
    );
    // The plan's own read already says so: nothing runs.
    let mut t = task();
    t.default_branch = "fix/login".into();
    let (report, log) = attempt_with(|_| {}, &t);
    assert_eq!(report.pushed, None);
    assert_eq!(log.len(), 1, "{log:?}");
}

struct MovedProposalHead(Log);

impl Writer for MovedProposalHead {
    fn write(&self, repo: &str, write: &Write) -> Result<(), String> {
        Forge(self.0.clone()).write(repo, write)
    }
    fn can_rerun(&self) -> bool {
        false
    }
    fn default_branch(&self, _repo: &str) -> Option<Result<String, String>> {
        Some(Ok("main".into()))
    }
    fn branch_head(&self, _repo: &str, _branch: &str) -> Option<Result<String, String>> {
        Some(Ok("new-head".into()))
    }
}

#[test]
fn a_proposal_is_not_pushed_when_default_branch_head_moved() {
    let log: Log = Rc::default();
    let remote = Remote::new("https://forge.example.com/acme/shop.git", None);
    let mut proposal = task();
    proposal.proposal = true;
    let report = run(
        &Open(Fake::new(&log)),
        &MovedProposalHead(log.clone()),
        None,
        &remote,
        &proposal,
        "lineworker@test",
        T,
    )
    .unwrap();
    assert_eq!(report.pushed, None, "{report:?}");
    assert!(!log.borrow().iter().any(|line| line.starts_with("push")));
}

#[test]
fn a_default_branch_that_cannot_be_read_again_means_no_push() {
    // A writer that cannot say what the default branch is now: fail closed.
    struct Unknown(Log);
    impl Writer for Unknown {
        fn write(&self, repo: &str, write: &Write) -> Result<(), String> {
            Forge(self.0.clone()).write(repo, write)
        }
        fn can_rerun(&self) -> bool {
            false
        }
    }
    let log: Log = Rc::default();
    let remote = Remote::new("https://forge.example.com/acme/shop.git", None);
    let report = run(
        &Open(Fake::new(&log)),
        &Unknown(log.clone()),
        None,
        &remote,
        &task(),
        "lineworker@test",
        T,
    )
    .unwrap();
    assert_eq!(report.pushed, None, "{report:?}");
    let log = log.borrow();
    assert!(
        !log.iter()
            .any(|l| l.starts_with("push") || l.contains("claimed")),
        "{log:?}"
    );
    assert!(report.line.contains("default branch"), "{}", report.line);
}
