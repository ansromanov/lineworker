use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use super::*;
use crate::model_repair_decide::{Case, FailedLog};
use crate::model_usage::ModelReport;
use crate::repair_job::job_task;
use crate::workspace::{Ran, Remote, Seal, Workspace};

const TOKEN: &str = "ghs_canaryreadtoken0123456789abcdefABCDEF";
const T: crate::model::Time = 1_800_000_000;

type Log = Rc<RefCell<Vec<String>>>;

/// A workspace that records what is done to it.
struct Fake {
    log: Log,
    conflicts: Vec<String>,
    changed: Vec<String>,
    /// The output and success of each command, by its first word.
    runs: HashMap<String, (bool, String)>,
    bundle: Vec<u8>,
}

impl Fake {
    fn new(log: &Log) -> Fake {
        Fake {
            log: log.clone(),
            conflicts: vec!["Cargo.lock".into()],
            changed: vec!["Cargo.lock".into()],
            runs: HashMap::new(),
            bundle: b"a bundle".to_vec(),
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
        let auth = remote.auth_env();
        let token = auth.iter().any(|(_, v)| !v.is_empty());
        self.note(format!(
            "checkout {} {branch} {head} {base} auth={token}",
            remote.url
        ));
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
    fn seal(&mut self) -> Result<Seal, String> {
        self.note("seal".into());
        Ok(Seal {
            tree: "tree".into(),
            state: "state".into(),
        })
    }
    fn run(&mut self, argv: &[String], _timeout: Duration) -> Result<Ran, String> {
        self.note(format!("run {}", argv.join(" ")));
        let (ok, output) = self
            .runs
            .get(&argv[0])
            .cloned()
            .unwrap_or((true, String::new()));
        Ok(Ran {
            ok,
            timed_out: false,
            code: Some(if ok { 0 } else { 1 }),
            output,
        })
    }
    fn changes(&mut self, seal: &Seal) -> Result<Vec<String>, String> {
        self.note(format!("changes {}", seal.tree));
        Ok(self.changed.clone())
    }
    fn stage(&mut self, paths: &[String]) -> Result<(), String> {
        self.note(format!("stage {}", paths.join(",")));
        Ok(())
    }
    fn commit(&mut self, _message: &str) -> Result<String, String> {
        self.note("commit".into());
        Ok("c0ffee".into())
    }
    fn push(&mut self, _branch: &str) -> Result<(), String> {
        panic!("a stage of a Job never pushes");
    }
    fn path(&self) -> Option<std::path::PathBuf> {
        Some("/work".into())
    }
    fn conflict_diff(&mut self) -> Result<String, String> {
        Ok("<<<<<<< ours\nfeat\n=======\nmain\n>>>>>>> theirs\n".into())
    }
    fn bundle(&mut self, exclude: &[String]) -> Result<Vec<u8>, String> {
        self.note(format!("bundle ^{}", exclude.join(" ^")));
        Ok(self.bundle.clone())
    }
}

/// Files in memory; every path read is logged.
#[derive(Default)]
struct Mem {
    files: RefCell<HashMap<String, String>>,
    reads: RefCell<Vec<String>>,
}

impl Files for Mem {
    fn read(&self, path: &str) -> Result<Option<String>, String> {
        self.reads.borrow_mut().push(path.to_string());
        Ok(self.files.borrow().get(path).cloned())
    }
    fn write(&self, path: &str, text: &str) -> Result<(), String> {
        self.files.borrow_mut().insert(path.into(), text.into());
        Ok(())
    }
}

fn task(case: Case, with_model: bool) -> JobTask {
    let toml = r#"
        [model]
        api_key_file = "/etc/lineworker/key"
        [[repository]]
        name = "acme/shop"
        [repository.repair]
        regenerable = ["Cargo.lock"]
        regenerate = ["regen"]
        fast_check = ["check", "--fast"]
        [repository.repair.model]
        cases = ["conflict", "red"]
        "#;
    let config = crate::config::File::parse(toml)
        .unwrap()
        .repair_for("acme/shop")
        .unwrap();
    let t = crate::repair::Task {
        repo: "acme/shop".into(),
        number: 7,
        head: "h1".into(),
        branch: "fix/login".into(),
        base: "main".into(),
        default_branch: "main".into(),
        project: None,
        config,
        case,
        logs: if case == Case::RedChecks {
            vec![FailedLog {
                check: "test".into(),
                log: "error: it broke".into(),
            }]
        } else {
            vec![]
        },
        threads: vec![],
        claim_first: false,
        proposal: false,
    };
    job_task(
        &t,
        &Remote::new("https://github.com/acme/shop.git", None),
        with_model,
    )
    .unwrap()
}

#[test]
fn a_stage_is_named_and_the_task_is_read_from_its_variable() {
    assert_eq!(Stage::parse("fetch"), Some(Stage::Fetch));
    assert_eq!(Stage::parse("finish"), Some(Stage::Finish));
    assert_eq!(Stage::parse("push"), None);
    // The files the stages read are where the manifest mounts them.
    use crate::repair_job::{FETCH_CREDENTIAL_DIR, MODEL_CREDENTIAL_DIR};
    assert_eq!(FETCH_TOKEN, format!("{FETCH_CREDENTIAL_DIR}/token"));
    assert_eq!(MODEL_TOKEN, format!("{MODEL_CREDENTIAL_DIR}/token"));
    let t = task(Case::Conflict, false);
    let text = serde_json::to_string(&t).unwrap();
    assert_eq!(read_task(Some(text.clone())).unwrap(), t);
    assert!(read_task(None).unwrap_err().contains("LINEWORKER_TASK"));
    let other = text.replace("\"version\":1", "\"version\":2");
    assert!(read_task(Some(other)).unwrap_err().contains("version"));
}

#[test]
fn fetch_reads_the_token_only_from_its_file_and_gives_it_only_to_git() {
    let log: Log = Rc::default();
    let files = Mem::default();
    files.write(FETCH_TOKEN, &format!("{TOKEN}\n")).unwrap();
    run_fetch(&mut Fake::new(&log), &files, &task(Case::Conflict, false)).unwrap();
    assert_eq!(*files.reads.borrow(), [FETCH_TOKEN]);
    let log = log.borrow();
    // The remote's address carries no token; git gets it in its environment only.
    assert!(
        log[0].starts_with("checkout https://github.com/acme/shop.git "),
        "{log:?}"
    );
    assert!(log[0].ends_with("auth=true"), "{log:?}");
    assert_eq!(log[1..], ["merge main", "theirs Cargo.lock", "seal"]);
    let state = files.files.borrow()[STATE_FILE].clone();
    assert!(!state.contains(TOKEN), "{state}");
    assert!(files.files.borrow().contains_key(READY_FILE));
    // A public repository: no token file, no credential.
    let log: Log = Rc::default();
    run_fetch(
        &mut Fake::new(&log),
        &Mem::default(),
        &task(Case::Conflict, false),
    )
    .unwrap();
    assert!(log.borrow()[0].ends_with("auth=false"));
}

#[test]
fn fetch_ends_the_attempt_when_a_conflict_is_not_regenerable() {
    let log: Log = Rc::default();
    let mut ws = Fake::new(&log);
    ws.conflicts = vec!["Cargo.lock".into(), "src/main.rs".into()];
    let state = fetch(&mut ws, None, &task(Case::Conflict, false));
    assert_eq!(
        state.outcome,
        Some(JobOutcome::Unfit {
            files: vec!["src/main.rs".into()]
        })
    );
    assert!(!log.borrow().iter().any(|l| l.starts_with("theirs")));
    assert!(!ready(&state, &task(Case::Conflict, false)));
    // No conflict here at all.
    ws.conflicts = vec![];
    let state = fetch(&mut ws, None, &task(Case::Conflict, false));
    assert!(
        matches!(state.outcome, Some(JobOutcome::Failed { ref stage, .. }) if stage == "merge")
    );
}

#[test]
fn fetch_for_a_model_stages_the_conflicts_as_they_are_or_merges_nothing_for_red_checks() {
    let log: Log = Rc::default();
    let t = task(Case::Conflict, true);
    let state = fetch(&mut Fake::new(&log), None, &t);
    assert_eq!(
        log.borrow()[1..],
        ["merge main", "stage Cargo.lock", "seal"]
    );
    assert_eq!(state.conflicts, ["Cargo.lock"]);
    assert!(state.diff.contains("<<<<<<<"));
    // The commands wait for the model.
    assert!(!ready(&state, &t));
    let log: Log = Rc::default();
    let state = fetch(&mut Fake::new(&log), None, &task(Case::RedChecks, true));
    assert_eq!(log.borrow()[1..], ["seal"]);
    assert!(state.outcome.is_none() && state.conflicts.is_empty());
}

/// A model runner that answers `answer`, and records the prompt.
struct Answers {
    answer: &'static str,
    prompts: RefCell<Vec<String>>,
    tools: RefCell<Vec<Vec<String>>>,
    ready: Result<(), String>,
}

impl crate::model_run::ModelRunner for Answers {
    fn scan(&self, _dir: &std::path::Path) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn ready(&self) -> Result<(), String> {
        self.ready.clone()
    }
    fn run(&self, run: &crate::model_run::ModelRun<'_>) -> Result<ModelReport, String> {
        self.prompts.borrow_mut().push(run.prompt.to_string());
        self.tools
            .borrow_mut()
            .push(run.tools.iter().map(|t| t.to_string()).collect());
        assert_eq!(run.dir, std::path::Path::new("/work"));
        Ok(ModelReport {
            model: "claude-haiku-5-5".into(),
            result: self.answer.into(),
            turns: 3,
            ..ModelReport::default()
        })
    }
}

/// A working copy without the model's credential.
fn clean(dir: &std::path::Path) -> Result<Option<String>, String> {
    assert_eq!(dir, std::path::Path::new("/work"));
    Ok(None)
}

fn answers(answer: &'static str) -> Answers {
    Answers {
        answer,
        prompts: RefCell::default(),
        tools: RefCell::default(),
        ready: Ok(()),
    }
}

#[test]
fn the_model_stage_runs_the_model_on_the_fetched_conflict_and_judges_its_answer() {
    let t = task(Case::Conflict, true);
    let log: Log = Rc::default();
    let fetched = fetch(&mut Fake::new(&log), None, &t);
    let runner = answers("done\nLINEWORKER: RESOLVED");
    let state = model(&Fake::new(&log), &runner, &t, fetched.clone(), T, &clean);
    assert!(state.outcome.is_none(), "{:?}", state.outcome);
    assert!(ready(&state, &t));
    assert!(runner.prompts.borrow()[0].contains("<<<<<<<"));
    assert_eq!(state.report.as_ref().unwrap().turns, 3);
    let state = model(
        &Fake::new(&log),
        &answers("LINEWORKER: UNRESOLVED both sides needed"),
        &t,
        fetched.clone(),
        T,
        &clean,
    );
    assert!(
        matches!(state.outcome, Some(JobOutcome::Unresolved { .. })),
        "{:?}",
        state.outcome
    );
    assert!(!ready(&state, &t));
    // A credential that cannot be read is a problem of the configuration.
    let mut broken = answers("LINEWORKER: RESOLVED");
    broken.ready = Err("cannot read the model credential".into());
    let state = model(&Fake::new(&log), &broken, &t, fetched.clone(), T, &clean);
    assert!(matches!(
        state.outcome,
        Some(JobOutcome::Unauthenticated { .. })
    ));
    assert!(broken.prompts.borrow().is_empty());
    // An attempt that already ended runs no model.
    let mut ended = fetched;
    ended.outcome = Some(JobOutcome::Failed {
        stage: "merge".into(),
        why: "x".into(),
    });
    let runner = answers("LINEWORKER: RESOLVED");
    let state = model(&Fake::new(&log), &runner, &t, ended, T, &clean);
    assert!(runner.prompts.borrow().is_empty());
    assert!(matches!(state.outcome, Some(JobOutcome::Failed { .. })));
}

#[test]
fn a_review_runs_lineworker_s_prompt_with_read_only_tools_and_returns_the_answer_without_commands()
{
    let mut t = task(Case::RedChecks, true);
    (t.review, t.prompt) = (true, "review it: the data block".into());
    let log: Log = Rc::default();
    let fetched = fetch(&mut Fake::new(&log), None, &t);
    let runner = answers("LINEWORKER: FINDING high a.rs:1 Bad.\nLINEWORKER: RESOLVED");
    let state = model(&Fake::new(&log), &runner, &t, fetched, T, &clean);
    assert_eq!(*runner.prompts.borrow(), ["review it: the data block"]);
    assert_eq!(*runner.tools.borrow(), [["Read", "Glob", "Grep"]]);
    assert_eq!(state.outcome, Some(JobOutcome::Answered));
    // Nothing runs after it: no marker for the commands, and `finish` commits and bundles
    // nothing, whatever the working copy holds.
    assert!(!ready(&state, &t));
    let r = finish(&mut Fake::new(&log), &t, &state, &CommandsResult::default());
    assert_eq!(r.outcome, JobOutcome::Answered);
    assert!(r.bundle.is_none() && r.files.is_empty());
    assert!(r.report.unwrap().result.contains("FINDING"));
    let line = result_line(&finish(
        &mut Fake::new(&log),
        &t,
        &state,
        &CommandsResult::default(),
    ));
    assert_eq!(
        parse_result(&line, MAX_RESULT_BYTES).unwrap().outcome,
        JobOutcome::Answered
    );
    // A model stage that gave no answer is no review.
    let none = StageState::default();
    let r = finish(&mut Fake::new(&log), &t, &none, &CommandsResult::default());
    assert!(matches!(r.outcome, JobOutcome::Failed { .. }));
}

#[test]
fn a_model_that_left_its_credential_in_the_working_copy_returns_nothing() {
    let t = task(Case::Conflict, true);
    let log: Log = Rc::default();
    let fetched = fetch(&mut Fake::new(&log), None, &t);
    let runner = answers("done\nLINEWORKER: RESOLVED");
    let leaked = |_: &std::path::Path| Ok(Some("docs/notes.txt".to_string()));
    let state = model(&Fake::new(&log), &runner, &t, fetched.clone(), T, &leaked);
    match &state.outcome {
        Some(JobOutcome::Unresolved { why }) => {
            assert!(
                why.contains("signs in with") && why.contains("docs/notes.txt")
                    // A comment shows it: no word that drops it as a possible secret.
                    && crate::repair::scrub(why) == *why,
                "{why}"
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(!ready(&state, &t));
    // The scan itself failing fails the attempt too.
    let broken = |_: &std::path::Path| Err("cannot read /work/x".to_string());
    let state = model(&Fake::new(&log), &runner, &t, fetched, T, &broken);
    assert!(
        matches!(state.outcome, Some(JobOutcome::Failed { ref stage, .. }) if stage == "model"),
        "{:?}",
        state.outcome
    );
    assert!(!ready(&state, &t));
}

#[test]
fn the_commands_stage_reads_no_credential_and_no_state_and_runs_only_when_ready() {
    for with_model in [false, true] {
        let t = task(Case::Conflict, with_model);
        let files = Mem::default();
        let log: Log = Rc::default();
        run_commands(&mut Fake::new(&log), &files, &t).unwrap();
        // Not ready: nothing ran.
        assert!(log.borrow().is_empty(), "{:?}", log.borrow());
        let out: CommandsResult = serde_json::from_str(&files.files.borrow()[OUT_FILE]).unwrap();
        assert!(!out.ran);
        files.write(READY_FILE, "").unwrap();
        files.write(FETCH_TOKEN, TOKEN).unwrap();
        files.write(MODEL_TOKEN, TOKEN).unwrap();
        files.write(STATE_FILE, TOKEN).unwrap();
        run_commands(&mut Fake::new(&log), &files, &t).unwrap();
        // It read whether to run, nothing else.
        assert!(
            files.reads.borrow().iter().all(|p| p == READY_FILE),
            "{:?}",
            files.reads.borrow()
        );
        let expected: &[&str] = if with_model {
            &["run check --fast"]
        } else {
            &["run regen", "run check --fast"]
        };
        assert_eq!(*log.borrow(), expected);
        assert!(!files.files.borrow()[OUT_FILE].contains(TOKEN));
    }
    // The commands get none of the stage's variables.
    for var in crate::repair_job::ENV {
        if *var != "TMPDIR" {
            assert!(!crate::workspace::allowed_env().contains(var), "{var}");
        }
    }
}

#[test]
fn a_failed_regeneration_runs_no_check() {
    let log: Log = Rc::default();
    let mut ws = Fake::new(&log);
    ws.runs.insert("regen".into(), (false, "no lock".into()));
    let out = commands(&mut ws, &task(Case::Conflict, false), true);
    assert_eq!(*log.borrow(), ["run regen"]);
    assert!(out.ran && out.check.is_none() && !out.regenerate.unwrap().ok);
}

fn fetched(t: &JobTask) -> StageState {
    let log: Log = Rc::default();
    fetch(&mut Fake::new(&log), None, t)
}

#[test]
fn finish_commits_and_returns_the_change_as_a_bundle_and_never_pushes() {
    let t = task(Case::Conflict, false);
    let log: Log = Rc::default();
    let out = commands(&mut Fake::new(&log), &t, true);
    let log: Log = Rc::default();
    let r = finish(&mut Fake::new(&log), &t, &fetched(&t), &out);
    assert_eq!(
        r.outcome,
        JobOutcome::Ready {
            commit: "c0ffee".into()
        }
    );
    assert_eq!(
        *log.borrow(),
        [
            "changes tree",
            "stage Cargo.lock",
            "commit",
            "bundle ^h1 ^refs/remotes/origin/main"
        ]
    );
    assert_eq!(r.files, ["Cargo.lock"]);
    assert_eq!(r.check, Some((true, String::new())));
    let bundle = r.bundle.as_deref().unwrap();
    use base64::Engine;
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(bundle)
            .unwrap(),
        b"a bundle"
    );
    // Red checks: no base to leave out.
    let t = task(Case::RedChecks, true);
    let mut state = fetched(&t);
    state.report = Some(ModelReport::default());
    let log: Log = Rc::default();
    let r = finish(
        &mut Fake::new(&log),
        &t,
        &state,
        &commands(&mut Fake::new(&log), &t, true),
    );
    assert!(
        log.borrow().contains(&"bundle ^h1".to_string()),
        "{:?}",
        log.borrow()
    );
    assert!(r.report.is_some());
}

#[test]
fn finish_reports_an_attempt_that_ended_or_failed_without_a_bundle() {
    let t = task(Case::Conflict, false);
    // Ended before the commands.
    let mut state = fetched(&t);
    state.outcome = Some(JobOutcome::Unfit {
        files: vec!["src/main.rs".into()],
    });
    let log: Log = Rc::default();
    let r = finish(&mut Fake::new(&log), &t, &state, &CommandsResult::default());
    assert!(matches!(r.outcome, JobOutcome::Unfit { .. }));
    assert!(r.bundle.is_none() && log.borrow().is_empty());
    // The commands did not run although they should have.
    let r = finish(
        &mut Fake::new(&log),
        &t,
        &fetched(&t),
        &CommandsResult::default(),
    );
    assert!(matches!(r.outcome, JobOutcome::Failed { ref stage, .. } if stage == "commands"));
    // A failed check: its scrubbed tail, no commit.
    let mut ws = Fake::new(&log);
    ws.runs.insert(
        "check".into(),
        (false, format!("error here\ntoken {TOKEN}\nlast")),
    );
    let out = commands(&mut ws, &t, true);
    let log: Log = Rc::default();
    let r = finish(&mut Fake::new(&log), &t, &fetched(&t), &out);
    assert!(matches!(r.outcome, JobOutcome::Failed { ref stage, .. } if stage == "fast check"));
    let (ok, tail) = r.check.clone().unwrap();
    assert!(
        !ok && tail.contains("error here") && !tail.contains(TOKEN),
        "{tail}"
    );
    assert!(r.bundle.is_none() && log.borrow().is_empty());
    // A change too large to return.
    let mut big = Fake::new(&log);
    big.bundle = vec![0; MAX_BUNDLE_BYTES + 1];
    let ok = commands(&mut Fake::new(&log), &t, true);
    let r = finish(&mut big, &t, &fetched(&t), &ok);
    assert!(matches!(r.outcome, JobOutcome::Failed { ref why, .. } if why.contains("too large")));
    assert!(r.bundle.is_none());
}

#[test]
fn a_result_with_thousands_of_files_and_the_largest_bundle_stays_within_the_bound() {
    // Paths that JSON escapes to six bytes a character, and more of them than are shown.
    let path = |i: usize| format!("{i}/{}", "\u{1}".repeat(5_000));
    let files: Vec<String> = (0..5_000).map(path).collect();
    let r = JobResult {
        version: crate::repair_job::TASK_VERSION,
        outcome: JobOutcome::Unfit {
            files: files.clone(),
        },
        files,
        check: Some((false, format!("{}\n", "\u{1}".repeat(100_000)).repeat(50))),
        report: Some(ModelReport {
            model: "\u{1}".repeat(100_000),
            subtype: "\u{1}".repeat(100_000),
            result: format!("{}\nLINEWORKER: RESOLVED", "\u{1}".repeat(100_000)),
            ..ModelReport::default()
        }),
        bundle: Some(STANDARD.encode(vec![0xff; MAX_BUNDLE_BYTES])),
    };
    let line = result_line(&r);
    assert!(
        line.len() <= MAX_RESULT_BYTES,
        "{} > {MAX_RESULT_BYTES}",
        line.len()
    );
    let back = parse_result(&line, MAX_RESULT_BYTES).unwrap();
    let shown = |files: &[String]| {
        assert!(files.len() <= 51, "{}", files.len());
        assert!(
            files[..files.len() - 1]
                .iter()
                .all(|f| f.chars().count() <= 201)
        );
        assert_eq!(
            files.last().unwrap(),
            &format!("…and {} more", 5_000 - (files.len() - 1))
        );
        assert!(files[0].starts_with("0/") && files[0].ends_with('…'));
    };
    shown(&back.files);
    let JobOutcome::Unfit { files } = &back.outcome else {
        panic!("{:?}", back.outcome)
    };
    shown(files);
    assert_eq!(back.bundle, r.bundle);
    // A short list is kept as it is.
    let mut few = r.clone();
    few.files = vec!["Cargo.lock".into(), "src/lib.rs".into()];
    few.outcome = JobOutcome::Unfit {
        files: few.files.clone(),
    };
    let back = parse_result(&result_line(&few), MAX_RESULT_BYTES).unwrap();
    assert_eq!(back.files, few.files);
    assert_eq!(back.outcome, few.outcome);
}

#[test]
fn the_result_is_one_bounded_line_without_secrets_that_reads_back() {
    let mut report = ModelReport {
        result: format!("{}\nLINEWORKER: RESOLVED", "x".repeat(100_000)),
        ..ModelReport::default()
    };
    report.model = "claude-haiku-5-5".into();
    let r = JobResult {
        version: crate::repair_job::TASK_VERSION,
        outcome: JobOutcome::Failed {
            stage: "fast check".into(),
            why: format!("it failed\nwith {TOKEN}"),
        },
        files: vec!["Cargo.lock".into()],
        check: Some((false, format!("line\nAuthorization: Bearer {TOKEN}\n"))),
        report: Some(report),
        bundle: None,
    };
    let line = result_line(&r);
    assert!(line.starts_with(RESULT_PREFIX));
    assert_eq!(line.lines().count(), 1);
    assert!(!line.contains(TOKEN), "{line}");
    assert!(line.len() < 20_000, "{}", line.len());
    let log = format!("some noise\n{line}\n");
    let back = parse_result(&log, MAX_RESULT_BYTES).unwrap();
    assert!(
        back.report
            .unwrap()
            .result
            .ends_with("LINEWORKER: RESOLVED")
    );
    assert!(matches!(back.outcome, JobOutcome::Failed { .. }));
    assert!(parse_result("no result here", MAX_RESULT_BYTES).is_err());
    assert!(parse_result(&log, 10).unwrap_err().contains("larger"));
    let other = line.replace("\"version\":1", "\"version\":9");
    assert!(
        parse_result(&other, MAX_RESULT_BYTES)
            .unwrap_err()
            .contains("version")
    );
}

/// The stages in order on real git, as the Job runs them: each opens the shared working copy
/// with a home of its own; the result's bundle holds the merge on top of the head and the base.
#[test]
fn the_stages_repair_a_conflict_on_real_git_and_return_a_bundle_git_accepts() {
    use crate::workspace::LocalGit;
    use crate::workspace::tests::{git, remote_with_conflict, scratch, task as repair_task};
    let root = scratch("job-stages");
    let head = remote_with_conflict(&root, false);
    let bare = root.join("remote.git");
    let remote = Remote::new(bare.to_str().unwrap(), None);
    let t = job_task(
        &repair_task(&head, "grep -qx regenerated Cargo.lock && test -f main.txt"),
        &remote,
        false,
    )
    .unwrap();
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let open = |stage: &str| LocalGit::at(&work, &root.join(format!("home-{stage}"))).unwrap();
    // Each stage reads only its own part of the task, as the manifest gives it.
    let part = |stage: &str| crate::repair_job::stage_task(&t, stage);
    let state = fetch(&mut open("fetch"), None, &part("fetch"));
    assert!(state.outcome.is_none(), "{:?}", state.outcome);
    assert!(ready(&state, &part("fetch")));
    let out = commands(&mut open("commands"), &part("commands"), true);
    assert!(out.check.as_ref().unwrap().ok, "{out:?}");
    assert!(out.regenerate.as_ref().unwrap().ok, "{out:?}");
    let r = finish(&mut open("finish"), &part("finish"), &state, &out);
    let JobOutcome::Ready { commit } = &r.outcome else {
        panic!("{:?}", r.outcome);
    };
    // The working copy is kept for the next stage, not removed with the workspace.
    assert!(work.join(".git").is_dir());
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(r.bundle.unwrap())
        .unwrap();
    let check = root.join("check");
    std::fs::create_dir_all(&check).unwrap();
    git(&check, &["clone", "--quiet", bare.to_str().unwrap(), "."]);
    git(&check, &["fetch", "--quiet", "origin", "feat:feat"]);
    std::fs::write(root.join("repair.bundle"), bytes).unwrap();
    git(
        &check,
        &[
            "bundle",
            "verify",
            "--quiet",
            root.join("repair.bundle").to_str().unwrap(),
        ],
    );
    git(
        &check,
        &[
            "fetch",
            "--quiet",
            root.join("repair.bundle").to_str().unwrap(),
            "HEAD",
        ],
    );
    let parents = git(&check, &["rev-list", "--parents", "-n", "1", "FETCH_HEAD"]);
    let main = git(&check, &["rev-parse", "origin/main"]);
    assert_eq!(parents, format!("{commit} {head} {main}"));
    assert_eq!(
        git(&check, &["show", "FETCH_HEAD:Cargo.lock"]),
        "regenerated"
    );
    let _ = std::fs::remove_dir_all(&root);
}
