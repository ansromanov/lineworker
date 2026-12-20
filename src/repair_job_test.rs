use serde_json::Value;

use super::*;

const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
use crate::config::File;
use crate::model_repair_decide::{Case, FailedLog};
use crate::repair::Task;
use crate::workspace::Remote;

const MODEL_KEY: &str = "sk-ant-canary-model-key-0123456789abcdef";
const FORGE_TOKEN: &str = "ghs_canaryforgetoken0123456789abcdef";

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
    [repository.repair.runner]
    kind = "kubernetes-job"
    image = "registry.example/acme/shop-repair@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    namespace = "lineworker-repair"
    model_secret = "shop-model"
    fetch_token = true

    [[repository]]
    name = "acme/web"
    [repository.repair]
    regenerable = ["package-lock.json"]
    regenerate = ["npm", "install", "--package-lock-only"]
    fast_check = ["npm", "test"]
    "#;

fn job_config(toml: &str) -> JobConfig {
    match File::parse(toml)
        .unwrap()
        .repair_for("acme/shop")
        .unwrap()
        .runner
    {
        RepairRunner::KubernetesJob(c) => c,
        RepairRunner::Local => panic!("not a Kubernetes Job"),
    }
}

fn error(toml: &str) -> String {
    File::parse(toml).unwrap_err()
}

#[test]
fn the_runner_is_local_unless_a_repository_names_another() {
    let file = File::parse(TOML).unwrap();
    assert_eq!(
        file.repair_for("acme/web").unwrap().runner,
        RepairRunner::Local
    );
    let explicit = TOML.replace(
        "fast_check = [\"npm\", \"test\"]",
        "fast_check = [\"npm\", \"test\"]\n    [repository.repair.runner]\n    kind = \"local\"",
    );
    assert_eq!(
        File::parse(&explicit)
            .unwrap()
            .repair_for("acme/web")
            .unwrap()
            .runner,
        RepairRunner::Local
    );
}

#[test]
fn a_kubernetes_job_runner_is_read_with_its_defaults() {
    let c = job_config(TOML);
    assert_eq!(
        c.image,
        "registry.example/acme/shop-repair@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    );
    assert_eq!(c.namespace, "lineworker-repair");
    assert_eq!(c.model_secret.as_deref(), Some("shop-model"));
    assert!(c.fetch_token);
    // Two commands of 600 s, a model run of 900 s, and ten minutes for git and the start.
    assert_eq!(c.deadline_secs, 600 + 600 + 900 + 600);
    assert_eq!(
        (c.cpu.as_str(), c.memory.as_str(), c.work_size.as_str()),
        ("2", "4Gi", "10Gi")
    );
    assert_eq!((c.ttl_secs, c.uid), (600, 65532));
}

#[test]
fn a_runner_that_is_mistyped_or_incomplete_is_a_configuration_error() {
    let cases: &[(&str, &str, &str)] = &[
        // An unknown kind, an unknown key, a missing kind.
        (
            "kind = \"kubernetes-job\"",
            "kind = \"docker\"",
            "unknown variant",
        ),
        ("fetch_token", "fetch_tokens", "unknown field"),
        ("kind = \"kubernetes-job\"\n", "", "kind"),
        // A Job without an image or a namespace, or with names Kubernetes refuses.
        (
            "image = \"registry.example/acme/shop-repair@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\"\n",
            "",
            "image",
        ),
        ("namespace = \"lineworker-repair\"\n", "", "namespace"),
        (
            "namespace = \"lineworker-repair\"",
            "namespace = \"Lineworker_Repair\"",
            "namespace",
        ),
        (
            "model_secret = \"shop-model\"",
            "model_secret = \"shop model\"",
            "model_secret",
        ),
        (
            "image = \"registry.example/acme/shop-repair@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\"",
            "image = \"registry.example/acme/shop-repair:latest\"",
            "image",
        ),
        (
            "image = \"registry.example/acme/shop-repair@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\"",
            "image = \"registry.example/acme/shop repair\"",
            "image",
        ),
        // A repair with a model needs the model's Secret.
        ("model_secret = \"shop-model\"\n", "", "model_secret"),
        // Limits: a deadline shorter than the commands, a TTL too short to read the result,
        // root, quantities Kubernetes cannot read.
        (
            "fetch_token = true",
            "fetch_token = true\n    deadline_secs = 1000",
            "deadline_secs",
        ),
        (
            "fetch_token = true",
            "fetch_token = true\n    ttl_secs = 5",
            "ttl_secs",
        ),
        (
            "fetch_token = true",
            "fetch_token = true\n    uid = 0",
            "uid",
        ),
        (
            "fetch_token = true",
            "fetch_token = true\n    memory = \"lots\"",
            "memory",
        ),
        (
            "fetch_token = true",
            "fetch_token = true\n    cpu = \"2 cores\"",
            "cpu",
        ),
    ];
    for (from, to, says) in cases {
        assert!(TOML.contains(from), "{from}");
        let e = error(&TOML.replacen(from, to, 1));
        assert!(e.contains(says), "{from} -> {to}: {e}");
    }
}

#[test]
fn a_subscription_share_cannot_guard_a_job_runner() {
    let shared = TOML.replace(
        "api_key_file = \"/etc/lineworker/anthropic-key\"",
        "auth = \"subscription\"\n    personal_use = true\n    subscription_authors = [\"me\"]\n    subscription_max_share_5h = 0.8",
    );
    assert!(shared != TOML);
    let e = error(&shared);
    assert!(
        e.contains("subscription_max_share") && e.contains("kubernetes-job"),
        "{e}"
    );
}

#[test]
fn a_local_runner_takes_no_job_keys_and_a_model_secret_needs_a_model() {
    let local = TOML.replace("kind = \"kubernetes-job\"", "kind = \"local\"");
    assert!(
        error(&local).contains("kubernetes-job"),
        "{}",
        error(&local)
    );
    let no_model = TOML.replace(
        "[repository.repair.model]\n    cases = [\"conflict\", \"red\"]\n",
        "",
    );
    assert!(no_model != TOML);
    let e = error(&no_model);
    assert!(e.contains("model_secret"), "{e}");
}

fn task(case: Case) -> Task {
    let mut config = File::parse(TOML).unwrap().repair_for("acme/shop").unwrap();
    // A model section as `repair_for` fills it from `[model]`.
    config.model.as_mut().unwrap().access.api_key_file = Some(MODEL_KEY.into());
    Task {
        repo: "acme/shop".into(),
        number: 42,
        head: "0123456789abcdef0123456789abcdef01234567".into(),
        branch: "fix/login".into(),
        base: "main".into(),
        default_branch: "main".into(),
        project: Some("shop".into()),
        config,
        case,
        logs: if case == Case::RedChecks {
            vec![FailedLog {
                check: "test".into(),
                log: "error[E0308]: mismatched types".into(),
            }]
        } else {
            vec![]
        },
        threads: vec![],
        claim_first: false,
        proposal: false,
    }
}

fn remote() -> Remote {
    Remote::new("https://github.com/acme/shop.git", Some(FORGE_TOKEN.into()))
}

fn job(case: Case) -> Value {
    let t = task(case);
    let config = match &t.config.runner {
        RepairRunner::KubernetesJob(c) => c.clone(),
        RepairRunner::Local => panic!("local"),
    };
    let spec = job_task(&t, &remote(), true).unwrap();
    manifest(&job_name(&t.repo, t.number, 1_800_000_000), &config, &spec).unwrap()
}

fn containers(job: &Value) -> Vec<&Value> {
    let pod = &job["spec"]["template"]["spec"];
    let mut all: Vec<&Value> = pod["initContainers"].as_array().unwrap().iter().collect();
    all.extend(pod["containers"].as_array().unwrap());
    all
}

fn named<'a>(job: &'a Value, name: &str) -> &'a Value {
    containers(job)
        .into_iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no container {name}"))
}

fn mounts(container: &Value) -> Vec<String> {
    container["volumeMounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn the_job_runs_the_attempt_in_stages_and_only_the_last_one_reports() {
    let j = job(Case::Conflict);
    assert_eq!(
        (j["apiVersion"].as_str(), j["kind"].as_str()),
        (Some("batch/v1"), Some("Job"))
    );
    let names: Vec<&str> = containers(&j)
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["fetch", "model", "commands", "finish"]);
    for c in containers(&j) {
        assert_eq!(
            c["image"],
            "registry.example/acme/shop-repair@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        );
        assert_eq!(c["command"][0], "lineworker");
        assert_eq!(c["command"][1], "repair-job");
        assert_eq!(c["command"][2], c["name"]);
        assert_eq!(c["terminationMessagePolicy"], "FallbackToLogsOnError");
    }
    // A repair without a model, in a repository that also repairs with one: no model stage and
    // no model credential.
    let t = task(Case::Conflict);
    assert!(t.config.model.is_some());
    let RepairRunner::KubernetesJob(config) = t.config.runner.clone() else {
        panic!("local")
    };
    let spec = job_task(&t, &remote(), false).unwrap();
    assert!(spec.model.is_none());
    let j = manifest("n", &config, &spec).unwrap();
    let names: Vec<&str> = containers(&j)
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["fetch", "commands", "finish"]);
    assert!(!j.to_string().contains("model-credential"));
}

#[test]
fn the_job_gets_no_service_account_token_no_root_no_host_and_bounded_resources() {
    let j = job(Case::Conflict);
    let spec = &j["spec"];
    assert_eq!(spec["backoffLimit"], 0);
    assert_eq!(spec["activeDeadlineSeconds"], 600 + 600 + 900 + 600);
    assert_eq!(spec["ttlSecondsAfterFinished"], 600);
    let pod = &spec["template"]["spec"];
    assert_eq!(pod["automountServiceAccountToken"], false);
    assert_eq!(pod["enableServiceLinks"], false);
    assert_eq!(pod["restartPolicy"], "Never");
    for key in [
        "hostNetwork",
        "hostPID",
        "hostIPC",
        "serviceAccountName",
        "nodeName",
    ] {
        assert!(pod.get(key).is_none(), "{key}");
    }
    let psc = &pod["securityContext"];
    assert_eq!(psc["runAsNonRoot"], true);
    assert_eq!(psc["runAsUser"], 65532);
    assert_eq!(psc["fsGroup"], 65532);
    assert_eq!(psc["seccompProfile"]["type"], "RuntimeDefault");
    for c in containers(&j) {
        let sc = &c["securityContext"];
        assert_eq!(sc["runAsNonRoot"], true, "{}", c["name"]);
        assert_eq!(sc["allowPrivilegeEscalation"], false);
        assert_eq!(sc["readOnlyRootFilesystem"], true);
        assert_eq!(sc["privileged"], false);
        assert_eq!(sc["capabilities"]["drop"][0], "ALL");
        let r = &c["resources"];
        assert_eq!(r["limits"]["cpu"], "2");
        assert_eq!(r["limits"]["memory"], "4Gi");
        assert_eq!(r["requests"], r["limits"]);
    }
    // Every volume is an emptyDir (the working copy's is bounded) or a named Secret: no host
    // path, no lineworker configuration, no projected service-account token.
    for v in pod["volumes"].as_array().unwrap() {
        let keys: Vec<&String> = v
            .as_object()
            .unwrap()
            .keys()
            .filter(|k| *k != "name")
            .collect();
        assert!(keys == ["emptyDir"] || keys == ["secret"], "{v}");
    }
    let work = pod["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "work")
        .unwrap();
    assert_eq!(work["emptyDir"]["sizeLimit"], "10Gi");
}

#[test]
fn secrets_are_referenced_by_name_and_mounted_only_where_they_are_needed() {
    let j = job(Case::Conflict);
    let pod = &j["spec"]["template"]["spec"];
    let secret = |name: &str| {
        pod["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == name)
            .unwrap()["secret"]
            .clone()
    };
    assert_eq!(secret("model-credential")["secretName"], "shop-model");
    // The read credential is the attempt's own Secret, named after its Job.
    let job_name = j["metadata"]["name"].as_str().unwrap();
    assert_eq!(
        secret("fetch-credential")["secretName"],
        fetch_secret_name(job_name)
    );
    assert_eq!(fetch_secret_name(job_name), format!("{job_name}-fetch"));
    for s in [secret("model-credential"), secret("fetch-credential")] {
        assert!(s.get("optional").is_none(), "the pod must wait for it: {s}");
    }
    // Only the `token` key, read-only, nothing optional.
    for s in [secret("model-credential"), secret("fetch-credential")] {
        assert_eq!(s["items"][0]["key"], "token");
        assert_eq!(s["items"].as_array().unwrap().len(), 1);
        assert_eq!(s["defaultMode"], 0o440);
    }
    assert!(mounts(named(&j, "fetch")).contains(&"fetch-credential".into()));
    assert!(mounts(named(&j, "model")).contains(&"model-credential".into()));
    // The stages that run the pull request's code or read what it left hold no credential,
    // and the commands cannot reach the state the later stage checks.
    for stage in ["commands", "finish"] {
        let m = mounts(named(&j, stage));
        assert!(
            !m.iter().any(|v| v.ends_with("credential")),
            "{stage}: {m:?}"
        );
    }
    assert!(!mounts(named(&j, "commands")).contains(&"state".into()));
    assert!(!mounts(named(&j, "fetch")).contains(&"model-credential".into()));
    assert!(!mounts(named(&j, "model")).contains(&"fetch-credential".into()));
    for c in containers(&j) {
        for m in c["volumeMounts"].as_array().unwrap() {
            if m["name"].as_str().unwrap().ends_with("credential") {
                assert_eq!(m["readOnly"], true);
            }
        }
    }
}

#[test]
fn the_job_receives_no_credential_and_only_the_allowed_environment() {
    for case in [Case::Conflict, Case::RedChecks] {
        let j = job(case);
        let text = j.to_string();
        // Neither the forge token (in the remote) nor the model key (in the task's config)
        // nor their header forms reach the Job; nor lineworker's own environment.
        for secret in [MODEL_KEY, FORGE_TOKEN, "x-access-token", "Authorization"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        for c in containers(&j) {
            let env = c["env"].as_array().unwrap();
            let names: Vec<&str> = env.iter().map(|e| e["name"].as_str().unwrap()).collect();
            assert_eq!(names, ENV, "{}", c["name"]);
            for e in env {
                assert!(e.get("valueFrom").is_none(), "{e}");
            }
            assert!(c.get("envFrom").is_none());
            assert!(c.get("args").is_none());
        }
    }
}

#[test]
fn every_container_trusts_the_work_path_in_git() {
    // The volume is not owned by the stage's user: git refuses it as "dubious ownership"
    // unless the work path is a safe directory, given in git's command-scope configuration.
    for case in [Case::Conflict, Case::RedChecks] {
        let j = job(case);
        for c in containers(&j) {
            let value = |name: &str| {
                c["env"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|e| e["name"] == name)
                    .and_then(|e| e["value"].as_str())
                    .map(str::to_string)
            };
            assert_eq!(
                value("GIT_CONFIG_COUNT").as_deref(),
                Some("1"),
                "{}",
                c["name"]
            );
            assert_eq!(value("GIT_CONFIG_KEY_0").as_deref(), Some("safe.directory"));
            assert_eq!(value("GIT_CONFIG_VALUE_0").as_deref(), Some("/work"));
            assert_eq!(c["workingDir"], "/work");
        }
    }
}

#[test]
fn the_task_carries_what_the_stages_need_and_no_credential() {
    let t = task(Case::RedChecks);
    let spec = job_task(&t, &remote(), true).unwrap();
    assert_eq!(spec.version, TASK_VERSION);
    assert_eq!(spec.url, "https://github.com/acme/shop.git");
    assert_eq!(
        (spec.number, spec.branch.as_str(), spec.base.as_str()),
        (42, "fix/login", "main")
    );
    assert_eq!(spec.case, Case::RedChecks);
    assert_eq!(spec.fast_check, ["cargo", "check", "--locked"]);
    assert_eq!(spec.logs[0].check, "test");
    let m = spec.model.as_ref().unwrap();
    assert_eq!(
        (m.model.as_str(), m.credential_var.as_str()),
        ("haiku", "ANTHROPIC_API_KEY")
    );
    let text = serde_json::to_string(&spec).unwrap();
    assert!(
        !text.contains(MODEL_KEY) && !text.contains(FORGE_TOKEN),
        "{text}"
    );
    // The task reads back as written (the stages parse it).
    let back: JobTask = serde_json::from_str(&text).unwrap();
    assert_eq!(back, spec);
}

/// The task each container of `job` is given, as it reads it.
fn task_of(job: &Value, stage: &str) -> (String, JobTask) {
    let text = named(job, stage)["env"][0]["value"]
        .as_str()
        .unwrap()
        .to_string();
    let task = serde_json::from_str(&text).unwrap();
    (text, task)
}

#[test]
fn each_container_is_given_only_its_own_part_of_the_task() {
    const LOG: &str = "CANARY-LOG-of-a-failed-check";
    const HOST: &str = "canary-remote.example.com";
    let mut t = task(Case::RedChecks);
    t.logs[0].log = LOG.into();
    t.config.model.as_mut().unwrap().deny_paths = vec!["CANARY-DENY/**".into()];
    let RepairRunner::KubernetesJob(config) = t.config.runner.clone() else {
        panic!("local")
    };
    let remote = Remote::new(format!("https://{HOST}/acme/shop.git"), None);
    let spec = job_task(&t, &remote, true).unwrap();
    let j = manifest("n", &config, &spec).unwrap();
    // The pull request's code runs in `commands` and may read its environment: the commands
    // and their limit only, no log, nothing of the model's prompt, no remote.
    let (text, commands) = task_of(&j, "commands");
    for canary in [LOG, HOST, "CANARY-DENY", "fix/login", "acme/shop", "haiku"] {
        assert!(!text.contains(canary), "{canary} in {text}");
    }
    assert_eq!(commands.fast_check, spec.fast_check);
    assert_eq!(commands.timeout_secs, spec.timeout_secs);
    assert!(commands.model.is_none() && commands.regenerate.is_empty());
    // `fetch` gets the remote and the refs, no log.
    let (text, fetch) = task_of(&j, "fetch");
    assert!(!text.contains(LOG), "{text}");
    assert_eq!(
        (
            fetch.url.as_str(),
            fetch.branch.as_str(),
            fetch.head.as_str()
        ),
        (spec.url.as_str(), "fix/login", spec.head.as_str())
    );
    assert!(fetch.model.is_some() && fetch.fast_check.is_empty());
    // `model` gets the log and what its prompt names, not the remote.
    let (text, model) = task_of(&j, "model");
    assert!(text.contains(LOG) && !text.contains(HOST), "{text}");
    assert_eq!(model.fast_check, spec.fast_check);
    assert!(model.regenerate.is_empty());
    // `finish` gets the refs it bundles against.
    let (text, finish) = task_of(&j, "finish");
    assert!(!text.contains(LOG) && !text.contains(HOST), "{text}");
    assert_eq!(
        (finish.head, finish.base),
        (spec.head.clone(), spec.base.clone())
    );
    // Without a model, the commands get the regeneration and no model.
    let spec = job_task(&t, &remote, false).unwrap();
    let j = manifest("n", &config, &spec).unwrap();
    let (_, commands) = task_of(&j, "commands");
    assert_eq!(commands.regenerate, spec.regenerate);
    assert!(commands.model.is_none());
}

#[test]
fn a_remote_with_credentials_in_its_address_or_a_task_too_large_is_refused() {
    let t = task(Case::Conflict);
    let leaky = Remote::new("https://x-access-token:abc@github.com/acme/shop.git", None);
    assert!(
        job_task(&t, &leaky, true)
            .unwrap_err()
            .contains("credentials")
    );
    let mut big = task(Case::RedChecks);
    big.logs[0].log = "x".repeat(MAX_TASK_BYTES);
    let spec = job_task(&big, &remote(), true).unwrap();
    let RepairRunner::KubernetesJob(config) = big.config.runner.clone() else {
        panic!("local")
    };
    assert!(
        manifest("n", &config, &spec)
            .unwrap_err()
            .contains("too large")
    );
}

#[test]
fn a_job_name_is_a_kubernetes_name_unique_per_attempt() {
    let a = job_name("acme/shop", 42, 1_800_000_000);
    let b = job_name("acme/shop", 42, 1_800_000_001);
    let c = job_name("acme/web", 42, 1_800_000_000);
    assert!(a != b && a != c);
    for n in [
        &a,
        &b,
        &c,
        &job_name("A-Very_Long/Name.With.Dots", u64::MAX, i64::MAX),
    ] {
        assert!(n.starts_with("lw-repair-"), "{n}");
        assert!(n.len() <= 52, "{n}");
        // The Job's name and its read token's Secret are both DNS labels.
        for name in [n.clone(), fetch_secret_name(n)] {
            assert!(name.len() <= 63, "{name}");
            assert!(
                name.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "{name}"
            );
            assert!(!name.ends_with('-') && !name.starts_with('-'), "{name}");
        }
    }
    // The repository and the pull request are in annotations, for people.
    let j = job(Case::Conflict);
    let ann = &j["metadata"]["annotations"];
    assert_eq!(ann["lineworker/repository"], "acme/shop");
    assert_eq!(ann["lineworker/pull"], "42");
    assert_eq!(j["metadata"]["namespace"], "lineworker-repair");
    assert_eq!(
        j["metadata"]["labels"]["app.kubernetes.io/managed-by"],
        "lineworker"
    );
}

/// Workspaces that must never be opened: nothing of a repair may run in this process.
struct NoWorkspaces;

impl crate::workspace::Workspaces for NoWorkspaces {
    fn open(&self) -> Result<Box<dyn crate::workspace::Workspace>, String> {
        panic!("a repair with an isolating runner opened a workspace in-process");
    }
}

/// A model runner that must never run, nor even read its credential.
struct NoModel;

impl crate::model_run::ModelRunner for NoModel {
    fn scan(&self, _dir: &std::path::Path) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn ready(&self) -> Result<(), String> {
        panic!("a repair with an isolating runner read the model credential in-process");
    }
    fn run(
        &self,
        _run: &crate::model_run::ModelRun<'_>,
    ) -> Result<crate::model_usage::ModelReport, String> {
        panic!("a repair with an isolating runner ran the model in-process");
    }
}

#[derive(Default)]
struct Writes(std::cell::RefCell<Vec<crate::act::Write>>);

impl crate::act::Writer for Writes {
    fn write(&self, _repo: &str, write: &crate::act::Write) -> Result<(), String> {
        self.0.borrow_mut().push(write.clone());
        Ok(())
    }
    fn can_rerun(&self) -> bool {
        false
    }
    fn git_remote(&self, _repo: &str) -> Option<Remote> {
        Some(remote())
    }
}

#[test]
fn with_an_isolating_runner_no_command_and_no_model_runs_in_process() {
    use crate::executor::Executor;
    let writer = Writes::default();
    let reported = crate::store::Reported::new();
    let executor = crate::executor::InProcess {
        writer: &writer,
        notifier: None,
        reported: &reported,
        workspaces: Some(&NoWorkspaces),
        runner: Some(&NoModel),
        jobs: None,
    };
    let t = task(Case::Conflict);
    // Where lineworker cannot start a Job (outside a cluster), the repair fails closed: a
    // configuration problem, said once per repository, never a fallback to this process.
    let e = executor.repair("acme/shop", &t, 1_800_000_000).unwrap_err();
    assert!(
        e.starts_with(crate::act::CONFIG) && e.contains("kubernetes-job"),
        "{e}"
    );
    let again = executor.repair("acme/shop", &t, 1_800_000_000).unwrap();
    assert!(again.pushed.is_none());
    assert!(again.line.starts_with("left out "), "{}", again.line);
    let quiet = executor
        .model_repair("acme/shop", &t, 1_800_000_000)
        .unwrap();
    assert!(quiet.line.starts_with("left out "), "{}", quiet.line);
    // Nothing recorded, nothing handed over: no attempt was spent.
    assert!(writer.0.borrow().is_empty(), "{:?}", writer.0.borrow());
}

/// A Kubernetes API that refuses every Job.
struct Refuses(std::cell::RefCell<Vec<String>>);

impl crate::kube::JobApi for Refuses {
    fn create_job(&self, manifest: &Value) -> Result<String, String> {
        self.0.borrow_mut().push(manifest["kind"].to_string());
        Err("exceeded quota".into())
    }
    fn create_secret(&self, _: &Value) -> Result<(), String> {
        panic!("no Secret without a Job")
    }
    fn job(&self, _: &str, _: &str) -> Result<Value, String> {
        panic!("no Job")
    }
    fn pods(&self, _: &str, _: &str) -> Result<Vec<Value>, String> {
        Ok(vec![])
    }
    fn log(&self, _: &str, _: &str, _: &str, _: usize) -> Result<String, String> {
        panic!("no Job")
    }
    fn delete_job(&self, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn delete_secret(&self, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn with_a_kubernetes_api_the_repair_runs_in_a_job_and_nothing_in_process() {
    use crate::executor::Executor;
    let writer = Writes::default();
    let reported = crate::store::Reported::new();
    let api = Refuses(std::cell::RefCell::default());
    let jobs = crate::repair_job_run::Jobs {
        api: &api,
        tokens: None,
        sleep: &|_| panic!("no wait"),
        clock: &|| 1_800_000_000,
    };
    let executor = crate::executor::InProcess {
        writer: &writer,
        notifier: None,
        reported: &reported,
        workspaces: Some(&NoWorkspaces),
        runner: Some(&NoModel),
        jobs: Some(&jobs),
    };
    let t = task(Case::Conflict);
    for e in [
        executor.repair("acme/shop", &t, 1_800_000_000).unwrap_err(),
        executor
            .model_repair("acme/shop", &t, 1_800_000_000)
            .unwrap_err(),
    ] {
        assert!(
            e.contains("quota") && !e.starts_with(crate::act::CONFIG),
            "{e}"
        );
    }
    assert_eq!(*api.0.borrow(), ["\"Job\"", "\"Job\""]);
    assert!(writer.0.borrow().is_empty(), "{:?}", writer.0.borrow());
}

#[test]
fn a_dry_run_says_where_the_repair_would_run() {
    let t = task(Case::Conflict);
    for line in [
        crate::repair::describe(&t),
        crate::model_repair::describe(&t),
    ] {
        assert!(
            line.contains("Kubernetes Job")
                && line.contains("lineworker-repair")
                && line.contains("checks the result again and pushes it itself"),
            "{line}"
        );
    }
    let mut local = t.clone();
    local.config.runner = RepairRunner::Local;
    assert!(!crate::repair::describe(&local).contains("Kubernetes"));
}

#[test]
fn an_image_must_be_pinned_by_a_digest_or_a_tag_other_than_latest() {
    let ok = [
        format!("registry.example/acme/shop-repair@{DIGEST}"),
        format!("registry.example/acme/shop-repair:1.2@{DIGEST}"),
        "registry.example/acme/shop-repair:1.2".to_string(),
        "host:5000/img:v1".to_string(),
        "img:2026-12-12".to_string(),
        "localhost:5000/team/img_x__y-z.w:V1_2.3-rc".to_string(),
        format!("img@{DIGEST}"),
        format!("img:{}", "t".repeat(128)),
        "a.b-c/d---e:_tag".to_string(),
    ];
    let bad = [
        "registry.example/acme/shop-repair",
        "registry.example/acme/shop-repair:latest",
        // The colon of a port is not a tag.
        "host:5000/img",
        "host:5000/img:latest",
        "img",
        "img:",
        "img@sha256:0123",
        "img@sha256:",
        "img@md5:0123456789abcdef0123456789abcdef",
        "",
        "-img:v1",
        "img:v 1",
        "img:one:two",
        "UPPER/img:v1",
        "acme/Img:v1",
        "acme//img:v1",
        "/img:v1",
        "img/:v1",
        ":v1",
        "img:-v1",
        "img:.v1",
        "acme/-img:v1",
        "acme/img-:v1",
        "acme/img..x:v1",
        "host:port/img:v1",
        "host:/img:v1",
        "-host:5000/img:v1",
        // Bracketed IPv6 registry hosts are not supported: refused, never guessed.
        "[::1]:5000/img:v1",
        "[fe80::1]/img:v1",
        "img:v1@sha256:0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF",
        "@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    ];
    let long_tag = format!("img:{}", "t".repeat(129));
    let with = |image: &str| {
        TOML.replacen(
            &format!("image = \"registry.example/acme/shop-repair@{DIGEST}\""),
            &format!("image = {image:?}"),
            1,
        )
    };
    for image in &ok {
        let toml = with(image);
        assert!(
            File::parse(&toml).is_ok(),
            "{image}: {:?}",
            File::parse(&toml).err()
        );
    }
    for image in bad.iter().copied().chain([long_tag.as_str()]) {
        let e = error(&with(image));
        assert!(e.contains("image"), "{image}: {e}");
    }
}

#[test]
fn every_volume_and_every_container_has_a_bounded_disk() {
    let j = job(Case::Conflict);
    let pod = &j["spec"]["template"]["spec"];
    for v in pod["volumes"].as_array().unwrap() {
        if v.get("emptyDir").is_some() {
            assert!(v["emptyDir"]["sizeLimit"].is_string(), "{v}");
        }
    }
    let scratch = pod["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "scratch-commands")
        .unwrap();
    assert_eq!(scratch["emptyDir"]["sizeLimit"], "2Gi");
    // At least every emptyDir together (they count toward the pod's ephemeral storage).
    let gi: u64 = 1024 * 1024 * 1024;
    let at_least = 10 * gi + 4 * 2 * gi + 2 * 64 * 1024 * 1024;
    for c in containers(&j) {
        let r = &c["resources"];
        let limit: u64 = r["limits"]["ephemeral-storage"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!(limit >= at_least, "{}: {limit}", c["name"]);
        assert_eq!(
            r["requests"]["ephemeral-storage"],
            r["limits"]["ephemeral-storage"]
        );
    }
    let small = job_config(&TOML.replace(
        "fetch_token = true",
        "fetch_token = true\n    scratch_size = \"512Mi\"\n    work_size = \"1G\"",
    ));
    assert_eq!(
        (small.scratch_size.as_str(), small.work_size.as_str()),
        ("512Mi", "1G")
    );
    for (key, value) in [
        ("scratch_size", "\"2.5Gi\""),
        ("work_size", "\"100m\""),
        ("scratch_size", "\"lots\""),
    ] {
        let e = error(&TOML.replace(
            "fetch_token = true",
            &format!("fetch_token = true\n    {key} = {value}"),
        ));
        assert!(e.contains(key), "{key} = {value}: {e}");
    }
    // Sizes whose sum overflows are a configuration error, not a wrap.
    let huge = TOML.replace(
        "fetch_token = true",
        "fetch_token = true\n    work_size = \"18446744073709551615Ti\"",
    );
    assert!(error(&huge).contains("work_size"), "{}", error(&huge));
}

#[test]
fn timeouts_that_overflow_are_a_configuration_error() {
    let max = u64::MAX;
    let cases = [
        format!("fast_check = [\"cargo\", \"check\", \"--locked\"]\n    timeout_secs = {max}"),
        format!("cases = [\"conflict\", \"red\"]\n    timeout_secs = {max}"),
    ];
    for (i, add) in cases.iter().enumerate() {
        let from = if i == 0 {
            "fast_check = [\"cargo\", \"check\", \"--locked\"]"
        } else {
            "cases = [\"conflict\", \"red\"]"
        };
        let e = error(&TOML.replacen(from, add, 1));
        assert!(e.contains("deadline_secs") || e.contains("timeout"), "{e}");
    }
    // An explicit deadline does not rescue a sum that overflows.
    let e = error(
        &TOML
            .replacen(
                "fast_check = [\"cargo\", \"check\", \"--locked\"]",
                &format!(
                    "fast_check = [\"cargo\", \"check\", \"--locked\"]\n    timeout_secs = {max}"
                ),
                1,
            )
            .replace(
                "fetch_token = true",
                &format!("fetch_token = true\n    deadline_secs = {max}"),
            ),
    );
    assert!(e.contains("timeout"), "{e}");
    // A local runner keeps what it accepted before.
    let local = format!(
        "[[repository]]\nname = \"a/b\"\n[repository.repair]\nregenerable = [\"x\"]\nregenerate = [\"r\"]\nfast_check = [\"c\"]\ntimeout_secs = {max}\n"
    );
    assert!(File::parse(&local).is_ok());
}

#[test]
fn a_job_runner_is_refused_on_gitea_and_a_read_token_needs_a_github_app() {
    let on_gitea = TOML.replacen(
        "name = \"acme/shop\"",
        "name = \"acme/shop\"\n    forge = \"gitea\"",
        1,
    );
    let e = error(&on_gitea);
    assert!(e.contains("Gitea"), "{e}");
    // Without the Job runner, the same repository on Gitea is accepted as before.
    let local = on_gitea.replace("kind = \"kubernetes-job\"", "kind = \"local\"");
    let local = local
        .lines()
        .filter(|l| {
            !["image =", "namespace =", "model_secret =", "fetch_token ="]
                .iter()
                .any(|k| l.trim_start().starts_with(k))
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        File::parse(&local).is_ok(),
        "{:?}",
        File::parse(&local).err()
    );
    let no_app = TOML.replace(
        "[github.app]\n    app_id = 1\n    private_key_file = \"/etc/lineworker/app.pem\"\n",
        "",
    );
    assert!(no_app != TOML);
    let e = error(&no_app);
    assert!(e.contains("fetch_token") && e.contains("GitHub App"), "{e}");
    // A public repository needs no read token, and so no App.
    assert!(File::parse(&no_app.replace("fetch_token = true", "")).is_ok());
}

#[test]
fn the_deadline_and_the_ttl_fit_the_integers_kubernetes_reads() {
    let with = |key: &str, value: u128| {
        TOML.replace(
            "fetch_token = true",
            &format!("fetch_token = true\n    {key} = {value}"),
        )
    };
    // activeDeadlineSeconds is an int64, ttlSecondsAfterFinished an int32.
    assert_eq!(
        job_config(&with("deadline_secs", i64::MAX as u128)).deadline_secs,
        i64::MAX as u64
    );
    let e = error(&with("deadline_secs", i64::MAX as u128 + 1));
    assert!(e.contains("deadline_secs"), "{e}");
    assert_eq!(
        job_config(&with("ttl_secs", i32::MAX as u128)).ttl_secs,
        i32::MAX as u64
    );
    let e = error(&with("ttl_secs", 2_147_483_648));
    assert!(e.contains("ttl_secs"), "{e}");
}

/// The 32-bit FNV-1a tag the first Job names used.
fn old_tag(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5, |h: u32, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    })
}

#[test]
fn repositories_whose_short_tags_collide_get_different_job_names() {
    let (a, b) = ("acme/repo-439599", "acme/repo-622382");
    assert_eq!(old_tag(a), old_tag(b));
    assert_ne!(job_name(a, 7, 1_800_000_000), job_name(b, 7, 1_800_000_000));
    // The longest inputs still fit.
    let n = job_name("x", u64::MAX, i64::MAX);
    assert!(n.len() <= 52, "{n}");
}
