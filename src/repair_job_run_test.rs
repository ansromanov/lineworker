use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use super::*;
use crate::act::{Write, Writer};
use crate::model_repair_decide::{Case, Gate};
use crate::model_usage::ModelReport;
use crate::repair::Task;
use crate::repair_stage::{JobOutcome, JobResult, result_line};
use crate::workspace::{Ran, Remote, Seal, Workspace, Workspaces};

const T: Time = 1_800_000_000;
const READ_TOKEN: &str = "ghs_canaryreadtoken0123456789abcdefXYZ";
const FORGE_TOKEN: &str = "ghs_canaryforgetoken0123456789abcdefXYZ";

const TOML: &str = r#"
    [github.app]
    app_id = 1
    private_key_file = "/etc/lineworker/app.pem"

    [model]
    api_key_file = "/etc/lineworker/anthropic-key"

    [[repository]]
    name = "acme/shop"
    [repository.repair]
    regenerable = ["Cargo.lock"]
    regenerate = ["cargo", "generate-lockfile"]
    fast_check = ["cargo", "check", "--locked"]
    [repository.repair.model]
    cases = ["conflict", "red"]
    deny_paths = [".github/**"]
    [repository.repair.runner]
    kind = "kubernetes-job"
    image = "registry.example/acme/shop-repair@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    namespace = "lineworker-repair"
    model_secret = "shop-model"
    fetch_token = true
    "#;

type Log = Rc<RefCell<Vec<String>>>;

/// The Kubernetes API: logs every call in one log with the workspace, so the order is visible.
struct Api {
    log: Log,
    jobs: RefCell<Vec<Value>>,
    secrets: RefCell<Vec<Value>>,
    /// The Job's answers in order; the last one repeats.
    states: RefCell<Vec<Value>>,
    /// The pods of the repair namespace (stale ones) and of the Job.
    stale_pods: Vec<Value>,
    job_pods: Vec<Value>,
    finish_log: String,
    fail_job: bool,
    fail_secret: bool,
    fail_delete: bool,
}

impl Api {
    fn new(log: &Log, result: &JobResult) -> Api {
        Api {
            log: log.clone(),
            jobs: RefCell::default(),
            secrets: RefCell::default(),
            states: RefCell::new(vec![
                json!({}),
                json!({"status": {"conditions": [{"type": "Complete", "status": "True"}]}}),
            ]),
            stale_pods: vec![],
            job_pods: vec![json!({"metadata": {"name": "the-pod"}})],
            finish_log: format!("noise\n{}\n", result_line(result)),
            fail_job: false,
            fail_secret: false,
            fail_delete: false,
        }
    }
    fn note(&self, s: String) {
        self.log.borrow_mut().push(s);
    }
}

impl JobApi for Api {
    fn create_job(&self, manifest: &Value) -> Result<String, String> {
        self.note(format!("create job {}", manifest["metadata"]["name"]));
        if self.fail_job {
            return Err("forbidden: exceeded quota".into());
        }
        self.jobs.borrow_mut().push(manifest.clone());
        Ok("uid-1".into())
    }
    fn create_secret(&self, manifest: &Value) -> Result<(), String> {
        self.note(format!(
            "create secret {} owner={}",
            manifest["metadata"]["name"], manifest["metadata"]["ownerReferences"][0]["uid"]
        ));
        if self.fail_secret {
            return Err("forbidden".into());
        }
        self.secrets.borrow_mut().push(manifest.clone());
        Ok(())
    }
    fn job(&self, _namespace: &str, name: &str) -> Result<Value, String> {
        self.note(format!("get job {name}"));
        let mut states = self.states.borrow_mut();
        Ok(if states.len() > 1 {
            states.remove(0)
        } else {
            states[0].clone()
        })
    }
    fn pods(&self, namespace: &str, selector: &str) -> Result<Vec<Value>, String> {
        assert_eq!(namespace, "lineworker-repair");
        self.note(format!("pods {selector}"));
        Ok(if selector == crate::kube::LABEL {
            self.stale_pods.clone()
        } else {
            self.job_pods.clone()
        })
    }
    fn log(
        &self,
        _namespace: &str,
        pod: &str,
        container: &str,
        limit: usize,
    ) -> Result<String, String> {
        self.note(format!("log {pod} {container} limit={limit}"));
        Ok(self.finish_log.clone())
    }
    fn delete_job(&self, _namespace: &str, name: &str) -> Result<(), String> {
        self.note(format!("delete job {name}"));
        if self.fail_delete {
            return Err("the API is away".into());
        }
        Ok(())
    }
    fn delete_secret(&self, _namespace: &str, name: &str) -> Result<(), String> {
        self.note(format!("delete secret {name}"));
        Ok(())
    }
}

struct Tokens(Log, bool);

impl crate::app::ReadTokens for Tokens {
    fn read_token(&self, repo: &str, _now: i64) -> Result<String, String> {
        self.0.borrow_mut().push(format!("mint {repo}"));
        if self.1 {
            Err("the GitHub App is not installed in acme/shop".into())
        } else {
            Ok(READ_TOKEN.into())
        }
    }
}

/// lineworker's own workspace.
#[derive(Clone)]
struct Fake {
    log: Log,
    conflicts: Vec<String>,
    changed: Vec<String>,
    special: Vec<String>,
    markers: Vec<String>,
    adopt: Result<(), String>,
    dir: PathBuf,
}

impl Fake {
    fn new(log: &Log, name: &str) -> Fake {
        Fake {
            log: log.clone(),
            conflicts: vec!["Cargo.lock".into()],
            changed: vec!["Cargo.lock".into()],
            special: vec![],
            markers: vec![],
            adopt: Ok(()),
            dir: crate::workspace::tests::scratch(name),
        }
    }
    fn note(&self, s: String) {
        self.log.borrow_mut().push(s);
    }
}

impl Workspace for Fake {
    fn checkout(
        &mut self,
        remote: &Remote,
        branch: &str,
        head: &str,
        _: &str,
    ) -> Result<(), String> {
        // lineworker's own checkout holds the push token; the Job never gets it.
        let auth = !remote.auth_env().is_empty();
        self.note(format!("checkout {branch}@{head} auth={auth}"));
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
            tree: "t".into(),
            state: "s".into(),
        })
    }
    fn run(&mut self, argv: &[String], _timeout: Duration) -> Result<Ran, String> {
        panic!("lineworker runs no command of the repository with a Job: {argv:?}");
    }
    fn changes(&mut self, _seal: &Seal) -> Result<Vec<String>, String> {
        self.note("changes".into());
        Ok(self.changed.clone())
    }
    fn stage(&mut self, paths: &[String]) -> Result<(), String> {
        self.note(format!("stage {}", paths.join(",")));
        Ok(())
    }
    fn commit(&mut self, message: &str) -> Result<String, String> {
        self.note(format!(
            "commit {}",
            message.lines().next().unwrap_or_default()
        ));
        Ok("beefcafe99".into())
    }
    fn push(&mut self, branch: &str) -> Result<(), String> {
        self.note(format!("push {branch}"));
        Ok(())
    }
    fn path(&self) -> Option<PathBuf> {
        Some(self.dir.clone())
    }
    fn conflict_markers(&mut self, paths: &[String]) -> Result<Vec<String>, String> {
        self.note(format!("markers {}", paths.join(",")));
        Ok(self.markers.clone())
    }
    fn special_paths(&mut self, paths: &[String]) -> Result<Vec<String>, String> {
        self.note(format!("special {}", paths.join(",")));
        Ok(self.special.clone())
    }
    fn adopt(&mut self, bundle: &[u8]) -> Result<(), String> {
        self.note(format!("adopt {}", String::from_utf8_lossy(bundle)));
        self.adopt.clone()
    }
}

struct Open(Fake);

impl Workspaces for Open {
    fn open(&self) -> Result<Box<dyn Workspace>, String> {
        Ok(Box::new(self.0.clone()))
    }
}

#[derive(Default)]
struct Forge(RefCell<Vec<String>>);

impl Writer for Forge {
    fn default_branch(&self, _repo: &str) -> Option<Result<String, String>> {
        Some(Ok("main".into()))
    }
    fn write(&self, _repo: &str, write: &Write) -> Result<(), String> {
        if let Write::Comment { body, .. } = write {
            self.0.borrow_mut().push(body.clone());
        }
        Ok(())
    }
    fn can_rerun(&self) -> bool {
        false
    }
}

thread_local! {
    /// Whether the next [`task`] claims its branch before the repair starts.
    static CLAIM_FIRST: Cell<bool> = const { Cell::new(false) };
}

fn task(case: Case) -> Task {
    let config = crate::config::File::parse(TOML)
        .unwrap()
        .repair_for("acme/shop")
        .unwrap();
    Task {
        repo: "acme/shop".into(),
        number: 7,
        head: "h1".into(),
        branch: "fix/login".into(),
        base: "main".into(),
        default_branch: "main".into(),
        project: None,
        config,
        case,
        logs: vec![],
        threads: vec![],
        claim_first: CLAIM_FIRST.get(),
        proposal: false,
    }
}

fn result(outcome: JobOutcome) -> JobResult {
    let ready = matches!(outcome, JobOutcome::Ready { .. });
    JobResult {
        version: crate::repair_job::TASK_VERSION,
        outcome,
        files: vec!["Cargo.lock".into()],
        check: ready.then(|| (true, String::new())),
        report: Some(ModelReport {
            model: "claude-haiku-5-5".into(),
            result: "LINEWORKER: RESOLVED".into(),
            turns: 3,
            ..ModelReport::default()
        }),
        bundle: ready.then(|| STANDARD.encode("the bundle")),
    }
}

fn ready() -> JobResult {
    result(JobOutcome::Ready {
        commit: "c0ffee".into(),
    })
}

struct Run {
    report: Result<crate::repair::Report, String>,
    log: Vec<String>,
    comments: Vec<String>,
    jobs: Vec<Value>,
    secrets: Vec<Value>,
    slept: u32,
}

/// A repair of `case` (with a model or not) through a Job whose API is `api` and lineworker's
/// workspace `ws`.
fn run_with(
    case: Case,
    with_model: bool,
    tweak_api: impl FnOnce(&mut Api),
    tweak_ws: impl FnOnce(&mut Fake),
    result: &JobResult,
) -> Run {
    let log: Log = Rc::default();
    let mut api = Api::new(&log, result);
    tweak_api(&mut api);
    let mut ws = Fake::new(&log, &format!("job-run-{}", log.as_ptr() as usize));
    tweak_ws(&mut ws);
    let tokens = Tokens(log.clone(), false);
    let slept = Cell::new(0u32);
    let sleep = |d: Duration| slept.set(slept.get() + d.as_secs() as u32);
    let clock = || T + Time::from(slept.get());
    let jobs = Jobs {
        api: &api,
        tokens: Some(&tokens),
        sleep: &sleep,
        clock: &clock,
    };
    let forge = Forge::default();
    let remote = Remote::new("https://github.com/acme/shop.git", Some(FORGE_TOKEN.into()));
    let t = task(case);
    let report = if with_model {
        model_repair(
            &jobs,
            &Open(ws),
            &forge,
            None,
            &remote,
            &t,
            "lineworker@test",
            T,
            &Gate::default(),
        )
    } else {
        repair(
            &jobs,
            &Open(ws),
            &forge,
            None,
            &remote,
            &t,
            "lineworker@test",
            T,
        )
    };
    let log = log.borrow().clone();
    Run {
        report,
        log,
        comments: forge.0.borrow().clone(),
        jobs: api.jobs.borrow().clone(),
        secrets: api.secrets.borrow().clone(),
        slept: slept.get(),
    }
}

fn position(log: &[String], prefix: &str) -> usize {
    log.iter()
        .position(|l| l.starts_with(prefix))
        .unwrap_or_else(|| panic!("no {prefix:?} in {log:#?}"))
}

#[test]
fn the_job_comes_first_then_its_secret_owned_by_it_and_lineworker_pushes() {
    let r = run_with(Case::Conflict, false, |_| {}, |_| {}, &ready());
    let report = r.report.unwrap();
    assert_eq!(report.pushed.as_deref(), Some("beefcafe99"), "{:#?}", r.log);
    let log = &r.log;
    let job = position(log, "create job");
    let mint = position(log, "mint acme/shop");
    let secret = position(log, "create secret");
    assert!(job < mint && mint < secret, "{log:#?}");
    assert!(
        log[secret].ends_with("-fetch\" owner=\"uid-1\""),
        "{}",
        log[secret]
    );
    // The result is read from the finish container, with a limit.
    let read = position(log, "log the-pod finish");
    assert!(log[read].ends_with(&format!(
        "limit={}",
        crate::repair_stage::MAX_RESULT_BYTES + 1
    )));
    // Both are deleted before lineworker checks the result in its own workspace and pushes.
    let deleted_secret = position(log, "delete secret");
    let deleted_job = position(log, "delete job");
    assert!(
        read < deleted_secret && deleted_secret < deleted_job,
        "{log:#?}"
    );
    let checkout = position(log, "checkout fix/login@h1 auth=true");
    let adopt = position(log, "adopt the bundle");
    let push = position(log, "push fix/login");
    assert!(
        deleted_job < checkout && checkout < adopt && adopt < push,
        "{log:#?}"
    );
    assert!(log.contains(&"theirs Cargo.lock".to_string()));
    assert!(
        log.iter()
            .any(|l| l.starts_with("commit Merge branch 'main'"))
    );
    // The Secret holds the token; nothing else does.
    assert_eq!(r.secrets[0]["stringData"]["token"], READ_TOKEN);
    let job_text = r.jobs[0].to_string();
    for secret in [READ_TOKEN, FORGE_TOKEN] {
        assert!(!job_text.contains(secret), "{secret} in the Job");
        assert!(
            !log.iter().any(|l| l.contains(secret)),
            "{secret} in {log:#?}"
        );
        assert!(!report.line.contains(secret));
        assert!(!r.comments.iter().any(|c| c.contains(secret)));
    }
    // The Job pulls from the remote's address without credentials, and has no model stage.
    assert!(job_text.contains("https://github.com/acme/shop.git"));
    assert!(!job_text.contains("\"model\""), "{job_text}");
    assert!(
        r.comments
            .last()
            .unwrap()
            .starts_with("<!-- lineworker: repair from=h1 pushed=beefcafe99")
    );
}

#[test]
fn the_job_and_its_secret_are_deleted_when_it_fails_or_times_out() {
    // A stage failed.
    let failed = json!({"status": {"conditions": [{
        "type": "Failed", "status": "True", "reason": "BackoffLimitExceeded", "message": "",
    }]}});
    let pod = json!({
        "metadata": {"name": "the-pod"},
        "status": {"initContainerStatuses": [{"name": "commands", "state": {"terminated": {
            "exitCode": 137, "reason": "OOMKilled",
        }}}]},
    });
    let r = run_with(
        Case::Conflict,
        false,
        |a| {
            *a.states.borrow_mut() = vec![failed.clone()];
            a.job_pods = vec![pod.clone()];
        },
        |_| {},
        &ready(),
    );
    assert_eq!(r.report.as_ref().unwrap().pushed, None);
    assert!(r.log.iter().any(|l| l.starts_with("delete secret")));
    assert!(r.log.iter().any(|l| l.starts_with("delete job")));
    assert!(
        !r.log.iter().any(|l| l.starts_with("checkout")),
        "{:#?}",
        r.log
    );
    assert!(
        r.comments
            .last()
            .unwrap()
            .contains("the commands failed: OOMKilled"),
        "{}",
        r.comments.last().unwrap()
    );
    // It never ends.
    let r = run_with(
        Case::Conflict,
        false,
        |a| *a.states.borrow_mut() = vec![json!({})],
        |_| {},
        &ready(),
    );
    assert_eq!(r.report.as_ref().unwrap().pushed, None);
    assert!(r.log.iter().any(|l| l.starts_with("delete job")));
    assert!(
        r.comments.last().unwrap().contains("did not finish"),
        "{}",
        r.comments.last().unwrap()
    );
    // Waited for the deadline and a little more, not forever.
    let crate::repair_job::RepairRunner::KubernetesJob(c) = task(Case::Conflict).config.runner
    else {
        panic!()
    };
    let deadline = c.deadline_secs as u32;
    assert!(
        r.slept >= deadline && r.slept <= deadline + 300,
        "{}",
        r.slept
    );
    // A failed deletion is said in the report; the attempt stands.
    let r = run_with(
        Case::Conflict,
        false,
        |a| a.fail_delete = true,
        |_| {},
        &ready(),
    );
    let report = r.report.unwrap();
    assert_eq!(report.pushed.as_deref(), Some("beefcafe99"));
    assert!(
        report.line.contains("deleting the Job failed"),
        "{}",
        report.line
    );
}

#[test]
fn a_job_that_cannot_start_records_nothing_and_leaves_nothing() {
    // The API refuses the Job: nothing else is created.
    let r = run_with(
        Case::Conflict,
        false,
        |a| a.fail_job = true,
        |_| {},
        &ready(),
    );
    assert!(r.report.unwrap_err().contains("quota"));
    assert!(r.comments.is_empty());
    assert!(
        !r.log
            .iter()
            .any(|l| l.starts_with("mint") || l.starts_with("create secret"))
    );
    // The Secret is refused: the Job is deleted, no attempt is recorded.
    let r = run_with(
        Case::Conflict,
        false,
        |a| a.fail_secret = true,
        |_| {},
        &ready(),
    );
    assert!(r.report.is_err());
    assert!(r.comments.is_empty());
    assert!(r.log.iter().any(|l| l.starts_with("delete job")));
    assert!(!r.log.iter().any(|l| l.starts_with("get job")));
}

#[test]
fn no_read_token_is_minted_for_a_repository_without_fetch_token() {
    let log: Log = Rc::default();
    let api = Api::new(&log, &ready());
    let slept = Cell::new(0u32);
    let sleep = |d: Duration| slept.set(slept.get() + d.as_secs() as u32);
    let clock = || T + Time::from(slept.get());
    let jobs = Jobs {
        api: &api,
        tokens: None,
        sleep: &sleep,
        clock: &clock,
    };
    let mut t = task(Case::Conflict);
    let crate::repair_job::RepairRunner::KubernetesJob(c) = &mut t.config.runner else {
        panic!()
    };
    c.fetch_token = false;
    let ws = Fake::new(&log, "job-run-public");
    let remote = Remote::new("https://github.com/acme/shop.git", Some(FORGE_TOKEN.into()));
    let r = repair(
        &jobs,
        &Open(ws),
        &Forge::default(),
        None,
        &remote,
        &t,
        "a",
        T,
    )
    .unwrap();
    assert!(r.pushed.is_some(), "{:#?}", log.borrow());
    let log = log.borrow();
    assert!(
        !log.iter()
            .any(|l| l.contains("secret") || l.starts_with("mint")),
        "{log:#?}"
    );
}

#[test]
fn a_bundle_on_other_parents_or_outside_the_policy_is_never_pushed() {
    let pushed = |r: &Run| r.log.iter().any(|l| l.starts_with("push"));
    // Not made on lineworker's merge.
    let r = run_with(
        Case::Conflict,
        false,
        |_| {},
        |w| w.adopt = Err("the Job's commit has the parents x instead of h1 m".into()),
        &ready(),
    );
    assert!(!pushed(&r));
    assert!(
        r.comments.last().unwrap().contains("parents"),
        "{}",
        r.comments.last().unwrap()
    );
    // A file outside the regenerable ones.
    let r = run_with(
        Case::Conflict,
        false,
        |_| {},
        |w| w.changed = vec!["Cargo.lock".into(), "src/main.rs".into()],
        &ready(),
    );
    assert!(!pushed(&r));
    assert!(
        r.comments.last().unwrap().contains("why=unfit"),
        "{}",
        r.comments.last().unwrap()
    );
    // With a model: a denied path, a symlink, a marker left.
    for tweak in [
        (|w: &mut Fake| w.changed = vec![".github/workflows/ci.yml".into()]) as fn(&mut Fake),
        |w| w.special = vec!["Cargo.lock".into()],
        |w| w.markers = vec!["Cargo.lock".into()],
    ] {
        let r = run_with(Case::Conflict, true, |_| {}, tweak, &ready());
        assert!(!pushed(&r), "{:#?}", r.log);
        assert!(
            r.comments.last().unwrap().contains("the paths failed"),
            "{}",
            r.comments.last().unwrap()
        );
    }
    // A red-checks repair that changed nothing.
    let r = run_with(
        Case::RedChecks,
        true,
        |_| {},
        |w| w.changed = vec![],
        &ready(),
    );
    assert!(!pushed(&r));
    assert!(
        !r.log.iter().any(|l| l.starts_with("merge")),
        "{:#?}",
        r.log
    );
}

#[test]
fn a_change_that_holds_a_token_lineworker_knows_is_never_pushed() {
    for token in [READ_TOKEN, FORGE_TOKEN] {
        let r = run_with(
            Case::Conflict,
            false,
            |_| {},
            |w| std::fs::write(w.dir.join("Cargo.lock"), format!("x {token}\n")).unwrap(),
            &ready(),
        );
        assert!(!r.log.iter().any(|l| l.starts_with("push")), "{:#?}", r.log);
        let c = r.comments.last().unwrap();
        assert!(
            c.contains("what lineworker reads or pushes this repository with (Cargo.lock)")
                && !c.contains(token),
            "{c}"
        );
    }
}

#[test]
fn what_the_job_reports_ends_the_attempt_as_in_process() {
    // Without a model: a conflict outside the regenerable files.
    let r = run_with(
        Case::Conflict,
        false,
        |_| {},
        |_| {},
        &result(JobOutcome::Unfit {
            files: vec!["src/main.rs".into()],
        }),
    );
    assert!(r.comments.last().unwrap().contains("why=unfit"));
    assert!(!r.log.iter().any(|l| l.starts_with("checkout")));
    // With a model: unresolved, a usage limit, a refused credential.
    let r = run_with(
        Case::Conflict,
        true,
        |_| {},
        |_| {},
        &result(JobOutcome::Unresolved {
            why: "both sides changed the API".into(),
        }),
    );
    assert!(
        r.comments.last().unwrap().contains("why=unresolved"),
        "{}",
        r.comments.last().unwrap()
    );
    let r = run_with(
        Case::Conflict,
        true,
        |_| {},
        |_| {},
        &result(JobOutcome::UsageLimit {
            until: T + 3600,
            read: true,
        }),
    );
    assert!(
        r.comments.last().unwrap().contains("why=usage-limit"),
        "{}",
        r.comments.last().unwrap()
    );
    let r = run_with(
        Case::Conflict,
        true,
        |_| {},
        |_| {},
        &result(JobOutcome::Unauthenticated {
            why: "invalid x-api-key".into(),
        }),
    );
    assert!(r.report.unwrap_err().starts_with(crate::act::CONFIG));
    assert!(r.comments.is_empty());
    // A result line that is missing.
    let r = run_with(
        Case::Conflict,
        false,
        |a| a.finish_log = "no result".into(),
        |_| {},
        &ready(),
    );
    assert!(
        r.comments.last().unwrap().contains("printed no result"),
        "{}",
        r.comments.last().unwrap()
    );
    // A model repair's Job has a model stage, and the push is a model repair's.
    let r = run_with(Case::Conflict, true, |_| {}, |_| {}, &ready());
    assert!(r.jobs[0].to_string().contains("\"name\":\"model\""));
    assert!(
        r.comments
            .last()
            .unwrap()
            .starts_with("<!-- lineworker: model-repair from=h1 pushed=beefcafe99")
    );
    assert!(r.log.iter().any(|l| l.starts_with("stage Cargo.lock")));
    assert!(!r.log.iter().any(|l| l.starts_with("theirs")));
}

#[test]
fn a_job_an_earlier_run_left_is_deleted_by_its_age() {
    let old = json!({"metadata": {
        "name": "old-pod",
        "creationTimestamp": "2020-01-01T00:00:00Z",
        "labels": {"batch.kubernetes.io/job-name": "lw-repair-old"},
    }});
    let shown = crate::time::utc(T - 120);
    let (date, clock) = shown.split_once(' ').unwrap();
    let young = json!({"metadata": {
        "name": "young-pod",
        "creationTimestamp": format!("{date}T{}:00Z", &clock[..5]),
        "labels": {"batch.kubernetes.io/job-name": "lw-repair-young"},
    }});
    let r = run_with(
        Case::Conflict,
        false,
        |a| a.stale_pods = vec![old.clone(), young.clone()],
        |_| {},
        &ready(),
    );
    let log = &r.log;
    let stale = position(log, "delete job lw-repair-old");
    assert!(log.contains(&"delete secret lw-repair-old-fetch".to_string()));
    assert!(stale < position(log, "create job"));
    assert!(!log.iter().any(|l| l.contains("lw-repair-young")));
}

#[test]
fn lineworker_judges_the_model_s_answer_again_before_it_checks_the_change() {
    let pushed = |r: &Run| r.log.iter().any(|l| l.starts_with("push"));
    let with = |result: &str, model: &str| {
        let mut r = ready();
        let report = r.report.as_mut().unwrap();
        report.result = result.into();
        report.model = model.into();
        r
    };
    for (result, model) in [
        ("LINEWORKER: UNRESOLVED not really", "claude-haiku-5-5"),
        ("done", "claude-haiku-5-5"),
        ("LINEWORKER: RESOLVED", "claude-opus-5-5"),
    ] {
        let r = run_with(Case::Conflict, true, |_| {}, |_| {}, &with(result, model));
        assert!(!pushed(&r), "{result} {model}: {:#?}", r.log);
        assert!(
            !r.log.iter().any(|l| l.starts_with("checkout")),
            "{:#?}",
            r.log
        );
    }
    // No report at all.
    let mut none = ready();
    none.report = None;
    let r = run_with(Case::Conflict, true, |_| {}, |_| {}, &none);
    assert!(!pushed(&r));
}

#[test]
fn a_claim_made_before_the_job_is_released_after_the_push_once() {
    CLAIM_FIRST.set(true);
    let r = run_with(Case::Conflict, true, |_| {}, |_| {}, &ready());
    CLAIM_FIRST.set(false);
    let report = r.report.unwrap();
    assert_eq!(report.pushed.as_deref(), Some("beefcafe99"), "{:#?}", r.log);
    let kinds: Vec<_> = r
        .comments
        .iter()
        .map(|c| c.lines().next().unwrap_or_default().to_string())
        .collect();
    assert_eq!(kinds[0], "<!-- lineworker: claimed -->", "{kinds:?}");
    assert_eq!(
        kinds.iter().filter(|k| k.contains("claimed")).count(),
        1,
        "{kinds:?}"
    );
    assert_eq!(
        kinds.iter().filter(|k| k.contains("released")).count(),
        1,
        "{kinds:?}"
    );
    assert!(kinds.last().unwrap().contains("model-repair"), "{kinds:?}");
}
