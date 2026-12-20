//! The review in a Job, with fakes: no cluster is involved. Part of the tests of `review`, whose
//! fakes (the forge, the workspace) it uses.

use std::cell::RefCell;
use std::rc::Rc;

use serde_json::{Value, json};

use super::*;
use crate::kube::JobApi;
use crate::repair_job::{ENV, JobConfig, RepairRunner, manifest};
use crate::repair_job_run::Jobs;
use crate::repair_stage::{JobOutcome, JobResult, result_line};

/// A secret that no scrub of a comment would know by its look.
const READ_TOKEN: &str = "plainreadvalue77";

const TOML: &str = r#"
    [github.app]
    app_id = 1
    private_key_file = "/etc/lineworker/app.pem"

    [model]
    api_key_file = "/etc/lineworker/anthropic-key"

    [[repository]]
    name = "acme/shop"
    review = true
    [repository.repair]
    fast_check = ["cargo", "check", "--locked"]
    [repository.repair.model]
    deny_paths = [".github/**"]
    [repository.repair.runner]
    kind = "kubernetes-job"
    image = "registry.example/acme/shop-repair@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    namespace = "lineworker-repair"
    model_secret = "shop-model"
    fetch_token = true
    "#;

fn job_repair() -> RepairConfig {
    crate::config::File::parse(TOML)
        .unwrap()
        .repair_for("acme/shop")
        .unwrap()
}

fn job_config() -> JobConfig {
    match job_repair().runner {
        RepairRunner::KubernetesJob(c) => c,
        RepairRunner::Local => panic!("a Job runner"),
    }
}

fn answered(text: &str) -> JobResult {
    result_of(JobOutcome::Answered, text)
}

fn result_of(outcome: JobOutcome, text: &str) -> JobResult {
    JobResult {
        version: crate::repair_job::TASK_VERSION,
        outcome,
        files: vec![],
        check: None,
        report: Some(report(text)),
        bundle: None,
    }
}

/// The Kubernetes API: every call goes into the log of the workspace, so the order shows.
struct Api {
    log: Log,
    jobs: RefCell<Vec<Value>>,
    secrets: RefCell<Vec<Value>>,
    finish_log: String,
    fail_job: bool,
}

impl Api {
    fn new(log: &Log, result: &JobResult) -> Api {
        Api {
            log: log.clone(),
            jobs: RefCell::default(),
            secrets: RefCell::default(),
            finish_log: format!("noise\n{}\n", result_line(result)),
            fail_job: false,
        }
    }
    fn note(&self, s: String) {
        self.log.borrow_mut().push(s);
    }
}

impl JobApi for Api {
    fn create_job(&self, manifest: &Value) -> Result<String, String> {
        self.note("create job".into());
        if self.fail_job {
            return Err("forbidden: exceeded quota".into());
        }
        self.jobs.borrow_mut().push(manifest.clone());
        Ok("uid-1".into())
    }
    fn create_secret(&self, manifest: &Value) -> Result<(), String> {
        self.note("create secret".into());
        self.secrets.borrow_mut().push(manifest.clone());
        Ok(())
    }
    fn job(&self, _namespace: &str, _name: &str) -> Result<Value, String> {
        Ok(json!({"status": {"conditions": [{"type": "Complete", "status": "True"}]}}))
    }
    fn pods(&self, _namespace: &str, selector: &str) -> Result<Vec<Value>, String> {
        Ok(if selector == crate::kube::LABEL {
            vec![]
        } else {
            vec![json!({"metadata": {"name": "the-pod"}})]
        })
    }
    fn log(&self, _ns: &str, _pod: &str, container: &str, _limit: usize) -> Result<String, String> {
        assert_eq!(container, "finish");
        Ok(self.finish_log.clone())
    }
    fn delete_job(&self, _namespace: &str, _name: &str) -> Result<(), String> {
        self.note("delete job".into());
        Ok(())
    }
    fn delete_secret(&self, _namespace: &str, _name: &str) -> Result<(), String> {
        self.note("delete secret".into());
        Ok(())
    }
}

struct Tokens(Log);

impl crate::app::ReadTokens for Tokens {
    fn read_token(&self, repo: &str, _now: i64) -> Result<String, String> {
        self.0.borrow_mut().push(format!("mint {repo}"));
        Ok(READ_TOKEN.into())
    }
}

/// A pass of the review over one pull request, with its Job answered by `api`; `None` for a
/// process that cannot reach the Kubernetes API.
fn pass_in_job(github: &Github, log: &Log, api: Option<&Api>) -> Result<Outcome, String> {
    let tokens = Tokens(log.clone());
    let sleep = |_| {};
    let clock = || T;
    let jobs = api.map(|api| Jobs {
        api,
        tokens: Some(&tokens),
        sleep: &sleep,
        clock: &clock,
    });
    // The model of this process is never run: the Job's is.
    let local = runner(log, "LINEWORKER: RESOLVED");
    pass(
        github,
        github,
        &Open(log.clone()),
        &local,
        &NoStore,
        "acme/shop",
        T,
        &Config::default(),
        &job_repair(),
        jobs.as_ref(),
        true,
        false,
    )
}

fn github() -> Github {
    Github {
        pulls: vec![pull(T - 600)],
        posted: RefCell::default(),
        reviews: RefCell::default(),
        refuses_reviews: false,
    }
}

#[test]
fn a_review_job_runs_no_commands_and_the_model_only_reads() {
    let task = crate::review_job::job_task(
        &pull(T),
        "acme/shop",
        "https://github.com/acme/shop.git",
        job_repair().model.as_ref().unwrap(),
        "the prompt".into(),
    )
    .unwrap();
    let m = manifest("lw-review-1", &job_config(), &task).unwrap();
    let pod = &m["spec"]["template"]["spec"];
    let names = |v: &Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap().to_string())
            .collect()
    };
    let container = |stage: &str| -> Value {
        [&pod["initContainers"], &pod["containers"]]
            .into_iter()
            .flat_map(|v| v.as_array().unwrap())
            .find(|c| c["name"] == stage)
            .unwrap()
            .clone()
    };
    // The pull request's code runs nowhere: no `commands` container, no scratch volume for it.
    assert_eq!(names(&pod["initContainers"]), ["fetch", "model"]);
    assert_eq!(names(&pod["containers"]), ["finish"]);
    assert!(!names(&pod["volumes"]).contains(&"scratch-commands".to_string()));
    let env = |stage: &str| -> Value {
        let c = container(stage);
        assert_eq!(c["env"][0]["name"], ENV[0]);
        serde_json::from_str(c["env"][0]["value"].as_str().unwrap()).unwrap()
    };
    // Each stage gets only what it reads: the prompt goes to the model, the review flag to the
    // stage that returns its answer, the remote's address to the fetch.
    assert_eq!(env("model")["prompt"], "the prompt");
    assert_eq!(env("fetch")["prompt"], "");
    assert_eq!(env("finish")["review"], true);
    assert_eq!(env("finish")["prompt"], "");
    assert_eq!(env("model")["url"], "");
    assert_eq!(env("fetch")["url"], "https://github.com/acme/shop.git");
    // The read credential is only in the fetch stage; the model gets its own.
    let mounts = |stage: &str| names(&container(stage)["volumeMounts"]);
    assert!(mounts("fetch").contains(&"fetch-credential".to_string()));
    assert!(!mounts("model").contains(&"fetch-credential".to_string()));
    assert!(!mounts("finish").contains(&"fetch-credential".to_string()));
    assert!(mounts("model").contains(&"model-credential".to_string()));
}

#[test]
fn a_remote_with_credentials_is_never_given_to_the_job_of_a_review() {
    let err = crate::review_job::job_task(
        &pull(T),
        "acme/shop",
        "https://x-access-token:ghs_x@github.com/acme/shop.git",
        job_repair().model.as_ref().unwrap(),
        String::new(),
    )
    .unwrap_err();
    assert!(err.contains("credentials"), "{err}");
}

#[test]
fn a_review_in_a_job_is_written_by_lineworker_and_the_job_never_gets_the_write_token() {
    let log: Log = Rc::default();
    let api = Api::new(&log, &answered(ANSWER));
    let github = github();
    let out = pass_in_job(&github, &log, Some(&api)).unwrap();
    assert_eq!(out.failures, 0, "{}", out.report);
    let posted = github.posted.borrow().clone();
    assert_eq!(posted.len(), 1, "{posted:?} {}", out.report);
    assert!(posted[0].contains("Off by one"), "{}", posted[0]);
    let steps = log.borrow().clone();
    // lineworker takes the diff in its own workspace, the model of this process never runs, the
    // Job's token is minted for the Job and deleted with it.
    assert!(steps.iter().any(|s| s.starts_with("run git")), "{steps:?}");
    assert!(!steps.contains(&"model".to_string()), "{steps:?}");
    let at = |s: &str| steps.iter().position(|l| l == s).unwrap_or(usize::MAX);
    assert!(at("create job") < at("create secret"), "{steps:?}");
    assert!(at("create secret") < at("delete secret"), "{steps:?}");
    assert!(at("delete secret") < at("delete job"), "{steps:?}");
    let jobs = api.jobs.borrow();
    let text = serde_json::to_string(&jobs[0]).unwrap();
    assert!(text.contains("src/lib.rs"), "the diff is in the prompt");
    assert!(!text.contains("ghs_x"), "the push token is not in the Job");
    assert!(text.contains("review"), "{text}");
}

#[test]
fn a_job_that_cannot_start_leaves_no_comment_and_the_next_pass_tries_again() {
    let log: Log = Rc::default();
    let mut api = Api::new(&log, &answered(ANSWER));
    api.fail_job = true;
    let github = github();
    let out = pass_in_job(&github, &log, Some(&api)).unwrap();
    assert_eq!(out.failures, 1, "{}", out.report);
    assert!(github.posted.borrow().is_empty());
    assert!(out.report.contains("cannot be created"), "{}", out.report);
}

#[test]
fn an_answer_with_the_read_token_is_discarded() {
    let log: Log = Rc::default();
    let leak = format!(
        "LINEWORKER: FINDING high src/lib.rs:1 uses {READ_TOKEN} here\nLINEWORKER: RESOLVED"
    );
    let api = Api::new(&log, &answered(&leak));
    let github = github();
    pass_in_job(&github, &log, Some(&api)).unwrap();
    let posted = github.posted.borrow().clone();
    assert_eq!(posted.len(), 1);
    assert!(posted[0].contains("why=failed"), "{}", posted[0]);
    assert!(!posted[0].contains(READ_TOKEN), "{}", posted[0]);
}

#[test]
fn what_the_job_could_not_do_is_the_outcome_of_the_attempt() {
    // Not through `pass`: a usage limit is noted in the process-wide gate.
    let attempt_of = |r: JobResult| {
        let log: Log = Rc::default();
        let api = Api::new(&log, &r);
        let tokens = Tokens(log.clone());
        let (sleep, clock) = (|_| {}, || T);
        let jobs = Jobs {
            api: &api,
            tokens: Some(&tokens),
            sleep: &sleep,
            clock: &clock,
        };
        let remote = Remote::new("https://example.invalid/acme/shop.git", None);
        crate::review_job::attempt(
            &jobs,
            &job_config(),
            &Open(log.clone()),
            "acme/shop",
            &remote,
            &pull(T - 600),
            job_repair().model.as_ref().unwrap(),
            T,
        )
    };
    let limit = JobOutcome::UsageLimit {
        until: T + 3600,
        read: true,
    };
    let a = attempt_of(result_of(limit, "limit"));
    assert_eq!(
        a.outcome,
        ModelOutcome::UsageLimit {
            until: T + 3600,
            read: true
        }
    );
    let no = JobOutcome::Unresolved {
        why: "too large".into(),
    };
    let a = attempt_of(result_of(no, "LINEWORKER: UNRESOLVED too large"));
    assert!(comment("h1", &a).contains("gave no review"));
    let boom = JobOutcome::Failed {
        stage: "model".into(),
        why: "timed out".into(),
    };
    let a = attempt_of(result_of(boom, ""));
    assert!(
        matches!(a.outcome, ModelOutcome::Failed { stage: "model", .. }),
        "{:?}",
        a.outcome
    );
    // A change is not a review.
    let ready = JobOutcome::Ready { commit: "c".into() };
    let a = attempt_of(result_of(ready, ""));
    assert!(matches!(
        a.outcome,
        ModelOutcome::Failed { stage: "job", .. }
    ));
}

#[test]
fn outside_a_cluster_a_review_in_a_job_is_a_configuration_problem() {
    let log: Log = Rc::default();
    let github = github();
    let e = pass_in_job(&github, &log, None).unwrap_err();
    assert!(e.contains("Kubernetes API"), "{e}");
    assert!(github.posted.borrow().is_empty());
    assert!(log.borrow().is_empty(), "nothing runs in this process");
}
