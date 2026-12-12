//! Where a repair runs: in lineworker's process ([`RepairRunner::Local`], the default) or in a
//! Kubernetes Job of its own ([`RepairRunner::KubernetesJob`]), configured per repository in
//! `[repository.repair.runner]`. See "An isolated runner" in docs/design.md.
//!
//! A repair runs the pull request's code (the regeneration and the fast check). In a Job, the
//! whole attempt runs in a pod of the repository's own image, one container per stage, through
//! `lineworker repair-job <stage>`:
//!
//! 1. `fetch` clones the branch and the base and prepares the merge, with the repository's read
//!    credential when it is private (`fetch_secret`); no code of the pull request runs here;
//! 2. `model` (only with `[repository.repair.model]`) runs Claude Code with the model's
//!    credential (`model_secret`) and no shell;
//! 3. `commands` runs the regeneration and the fast check with **no credential at all** and
//!    without the volume where the earlier stages keep their state;
//! 4. `finish` reports the result. It holds no credential and pushes nothing: lineworker checks
//!    the result again in its own process and pushes it, as it does today.
//!
//! This module is pure: the configuration, the task a Job is given ([`JobTask`]) and the Job's
//! manifest ([`manifest`]). Starting a Job, the `repair-job` stages and reading the result are
//! not built yet (#154): a repository that names a Job fails closed, as a configuration
//! problem, and nothing of its repair runs in lineworker's process.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::model_repair_decide::{Case, FailedLog};
use crate::repair::Task;
use crate::workspace::Remote;

/// The version of [`JobTask`]: a stage refuses a task of another version.
pub const TASK_VERSION: u32 = 1;

/// The most a task may take in the Job's environment: one variable must stay below Linux's
/// limit of one argument or variable (128 KiB).
pub const MAX_TASK_BYTES: usize = 120 * 1024;

/// The variables every stage gets, and nothing else: the task, a home and a temporary directory
/// in the stage's own scratch volume. Credentials are files in a mounted Secret, never variables.
pub const ENV: &[&str] = &["LINEWORKER_TASK", "HOME", "TMPDIR"];

/// Where the stages find the credentials of their Secrets (the key `token` of each).
pub const FETCH_CREDENTIAL_DIR: &str = "/var/run/lineworker/fetch";
pub const MODEL_CREDENTIAL_DIR: &str = "/var/run/lineworker/model";

/// Where a repair runs, with the defaults filled in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RepairRunner {
    /// In lineworker's process, as its own user (see the residual risk in docs/design.md).
    #[default]
    Local,
    /// In a Kubernetes Job of its own.
    KubernetesJob(JobConfig),
}

/// The kinds of runner `kind` names.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub enum RunnerKind {
    #[serde(rename = "local")]
    Local,
    #[serde(rename = "kubernetes-job")]
    KubernetesJob,
}

/// The `[repository.repair.runner]` section as written.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RunnerSection {
    pub kind: RunnerKind,
    /// The image of the Job: the repository's CI toolchain, git, `claude` and `lineworker`.
    pub image: Option<String>,
    /// The namespace the Job runs in.
    pub namespace: Option<String>,
    /// The Secret with the model's credential (key `token`); required with a model.
    pub model_secret: Option<String>,
    /// The Secret with a credential that can read the repository (key `token`); a public
    /// repository needs none.
    pub fetch_secret: Option<String>,
    /// The time the whole Job may take (default: the commands' and the model's timeouts plus
    /// 600 seconds).
    pub deadline_secs: Option<u64>,
    /// The CPU, the memory and the size of the working copy of the Job (defaults 2, 4Gi, 10Gi).
    pub cpu: Option<String>,
    pub memory: Option<String>,
    pub work_size: Option<String>,
    /// How long a finished Job is kept before Kubernetes deletes it (default 600, at least 60).
    pub ttl_secs: Option<u64>,
    /// The user and group the Job runs as (default 65532, never 0).
    pub uid: Option<u32>,
}

/// A Job runner with the defaults filled in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobConfig {
    pub image: String,
    pub namespace: String,
    pub model_secret: Option<String>,
    pub fetch_secret: Option<String>,
    pub deadline_secs: u64,
    pub cpu: String,
    pub memory: String,
    pub work_size: String,
    pub ttl_secs: u64,
    pub uid: u32,
}

/// Time for git and the start of the pod, beside the commands and the model.
const SLACK_SECS: u64 = 600;

/// A DNS-1123 label (a namespace): lower-case letters, digits and `-`, at most 63.
fn dns_label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}

/// A DNS-1123 subdomain (a Secret's name): labels joined by `.`, at most 253.
fn dns_subdomain(s: &str) -> bool {
    s.len() <= 253 && s.split('.').all(dns_label)
}

/// A Kubernetes quantity as people write it: `2`, `500m`, `4Gi`, `1.5G`.
fn quantity(s: &str) -> bool {
    let digits = s.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let suffix = &s[digits.len()..];
    let number = !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit() || c == '.')
        && digits.matches('.').count() <= 1
        && !digits.starts_with('.')
        && !digits.ends_with('.');
    number && ["", "m", "k", "M", "G", "T", "Ki", "Mi", "Gi", "Ti"].contains(&suffix)
}

impl RunnerSection {
    /// The section checked and with its defaults; the error names `repo`. `with_model` says
    /// whether the repository repairs with a model, `budget_secs` how long its commands and its
    /// model run may take together.
    pub fn config(
        &self,
        repo: &str,
        with_model: bool,
        budget_secs: u64,
    ) -> Result<RepairRunner, String> {
        let bad = |what: String| Err(format!("the repair runner of {repo:?} {what}"));
        if self.kind == RunnerKind::Local {
            let only_kind = RunnerSection {
                kind: RunnerKind::Local,
                image: None,
                namespace: None,
                model_secret: None,
                fetch_secret: None,
                deadline_secs: None,
                cpu: None,
                memory: None,
                work_size: None,
                ttl_secs: None,
                uid: None,
            };
            if *self != only_kind {
                return bad("is local; its other keys belong to kind = \"kubernetes-job\"".into());
            }
            return Ok(RepairRunner::Local);
        }
        let image = self.image.clone().unwrap_or_default();
        if image.is_empty()
            || image.starts_with('-')
            || image.contains(char::is_whitespace)
            || image.ends_with(":latest")
        {
            return bad(
                "needs an image, pinned by a digest or a tag other than latest (image)".into(),
            );
        }
        let namespace = self.namespace.clone().unwrap_or_default();
        if !dns_label(&namespace) {
            return bad(format!(
                "needs a namespace Kubernetes accepts, not {namespace:?}"
            ));
        }
        for (key, value) in [
            ("model_secret", &self.model_secret),
            ("fetch_secret", &self.fetch_secret),
        ] {
            if let Some(v) = value
                && !dns_subdomain(v)
            {
                return bad(format!("has a {key} Kubernetes does not accept: {v:?}"));
            }
        }
        match (with_model, &self.model_secret) {
            (true, None) => return bad("needs a model_secret for the repair with a model".into()),
            (false, Some(_)) => {
                return bad("has a model_secret but the repair has no model section".into());
            }
            _ => {}
        }
        let deadline_secs = self.deadline_secs.unwrap_or(budget_secs + SLACK_SECS);
        if deadline_secs <= budget_secs {
            return bad(format!(
                "has deadline_secs {deadline_secs}, not more than its commands and model may \
                 take ({budget_secs} s)"
            ));
        }
        let ttl_secs = self.ttl_secs.unwrap_or(600);
        if ttl_secs < 60 {
            return bad("has ttl_secs below 60: the result could not be read".into());
        }
        let uid = self.uid.unwrap_or(65532);
        if uid == 0 {
            return bad("has uid 0: a Job never runs as root".into());
        }
        let mut sizes = Vec::new();
        for (key, value, default) in [
            ("cpu", &self.cpu, "2"),
            ("memory", &self.memory, "4Gi"),
            ("work_size", &self.work_size, "10Gi"),
        ] {
            let v = value.clone().unwrap_or_else(|| default.into());
            if !quantity(&v) {
                return bad(format!("has a {key} Kubernetes cannot read: {v:?}"));
            }
            sizes.push(v);
        }
        let [cpu, memory, work_size] = <[String; 3]>::try_from(sizes).expect("three sizes");
        Ok(RepairRunner::KubernetesJob(JobConfig {
            image,
            namespace,
            model_secret: self.model_secret.clone(),
            fetch_secret: self.fetch_secret.clone(),
            deadline_secs,
            cpu,
            memory,
            work_size,
            ttl_secs,
            uid,
        }))
    }
}

/// What the model stage of a Job needs: the limits and the paths policy of
/// `[repository.repair.model]`, and the variable the credential is given in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobModel {
    pub model: String,
    pub max_turns: u32,
    pub timeout_secs: u64,
    pub max_diff_bytes: usize,
    pub allowed_paths: Vec<String>,
    pub deny_paths: Vec<String>,
    /// `ANTHROPIC_API_KEY` or `CLAUDE_CODE_OAUTH_TOKEN`; the value is the model Secret's file.
    pub credential_var: String,
}

/// The task a Job is given (in `LINEWORKER_TASK`): the pull request, the repository's commands
/// and limits. It holds no credential: the remote's address only, and the model's credential
/// by the variable it goes in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobTask {
    pub version: u32,
    pub repo: String,
    pub number: u64,
    /// The remote's address, without credentials.
    pub url: String,
    pub branch: String,
    pub head: String,
    pub base: String,
    pub case: Case,
    pub regenerable: Vec<String>,
    pub regenerate: Vec<String>,
    pub fast_check: Vec<String>,
    pub timeout_secs: u64,
    pub model: Option<JobModel>,
    /// The failed checks' logs, for red checks.
    pub logs: Vec<FailedLog>,
}

/// The task of a Job for `task`, pulled from `remote`. Only the remote's address is taken; one
/// with credentials in it is refused.
pub fn job_task(task: &Task, remote: &Remote) -> Result<JobTask, String> {
    let authority = remote
        .url
        .split_once("://")
        .map_or("", |(_, rest)| rest.split('/').next().unwrap_or(""));
    if authority.contains('@') {
        return Err("the remote's address holds credentials; a Job is never given them".into());
    }
    let c = &task.config;
    let model = c.model.as_ref().map(|m| JobModel {
        model: m.model.clone(),
        max_turns: m.max_turns,
        timeout_secs: m.timeout_secs,
        max_diff_bytes: m.max_diff_bytes,
        allowed_paths: m.allowed_paths.clone(),
        deny_paths: m.deny_paths.clone(),
        credential_var: match m.access.auth {
            crate::model_access::Auth::ApiKey => "ANTHROPIC_API_KEY",
            crate::model_access::Auth::Subscription => "CLAUDE_CODE_OAUTH_TOKEN",
        }
        .into(),
    });
    Ok(JobTask {
        version: TASK_VERSION,
        repo: task.repo.clone(),
        number: task.number,
        url: remote.url.clone(),
        branch: task.branch.clone(),
        head: task.head.clone(),
        base: task.base.clone(),
        case: task.case,
        regenerable: c.regenerable.clone(),
        regenerate: c.regenerate.clone(),
        fast_check: c.fast_check.clone(),
        timeout_secs: c.timeout_secs,
        model,
        logs: task.logs.clone(),
    })
}

/// FNV-1a of `text`: a short, stable tag of a repository's name in a Job's name.
fn tag(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5, |h: u32, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    })
}

/// The name of the Job of one attempt: `lineworker-repair-<repository tag>-<number>-<time>`
/// (the number and the time in hexadecimal), a Kubernetes name of at most 63 characters, unique
/// per repository, pull request and second. The Job's annotations name them for people.
pub fn job_name(repo: &str, number: u64, now: crate::model::Time) -> String {
    format!(
        "lineworker-repair-{:08x}-{number:x}-{:x}",
        tag(&repo.to_ascii_lowercase()),
        now.max(0)
    )
}

/// A volume mount.
fn mount(name: &str, path: &str, read_only: bool) -> Value {
    json!({"name": name, "mountPath": path, "readOnly": read_only})
}

/// A Secret volume with only its `token` key, readable by the Job's group.
fn secret_volume(name: &str, secret: &str) -> Value {
    json!({
        "name": name,
        "secret": {
            "secretName": secret,
            "items": [{"key": "token", "path": "token"}],
            "defaultMode": 0o440,
        },
    })
}

/// The manifest of the Job `name` that runs `task` (see the module's documentation). `Err` when
/// the task is too large for the Job's environment.
pub fn manifest(name: &str, config: &JobConfig, task: &JobTask) -> Result<Value, String> {
    let task_json = serde_json::to_string(task).map_err(|e| e.to_string())?;
    if task_json.len() > MAX_TASK_BYTES {
        return Err(format!(
            "the task of the Job is too large ({} bytes, at most {MAX_TASK_BYTES})",
            task_json.len()
        ));
    }
    let resources = json!({"cpu": config.cpu, "memory": config.memory});
    let container = |stage: &str, mut mounts: Vec<Value>| {
        mounts.push(mount(&format!("scratch-{stage}"), "/scratch", false));
        json!({
            "name": stage,
            "image": config.image,
            "command": ["lineworker", "repair-job", stage],
            "env": [
                {"name": ENV[0], "value": task_json},
                {"name": ENV[1], "value": "/scratch"},
                {"name": ENV[2], "value": "/scratch"},
            ],
            "workingDir": "/work",
            "volumeMounts": mounts,
            "resources": {"limits": resources, "requests": resources},
            "terminationMessagePolicy": "FallbackToLogsOnError",
            "securityContext": {
                "runAsNonRoot": true,
                "allowPrivilegeEscalation": false,
                "readOnlyRootFilesystem": true,
                "privileged": false,
                "capabilities": {"drop": ["ALL"]},
            },
        })
    };
    let (work, state, out) = (
        mount("work", "/work", false),
        mount("state", "/state", false),
        mount("out", "/out", false),
    );
    let mut fetch = vec![work.clone(), state.clone()];
    if config.fetch_secret.is_some() {
        fetch.push(mount("fetch-credential", FETCH_CREDENTIAL_DIR, true));
    }
    let mut init = vec![container("fetch", fetch)];
    let mut stages = vec!["fetch"];
    if task.model.is_some() {
        init.push(container(
            "model",
            vec![
                work.clone(),
                state.clone(),
                mount("model-credential", MODEL_CREDENTIAL_DIR, true),
            ],
        ));
        stages.push("model");
    }
    // The pull request's code runs here: no credential, and not the earlier stages' state.
    init.push(container("commands", vec![work.clone(), out.clone()]));
    stages.extend(["commands", "finish"]);
    let finish = container(
        "finish",
        vec![
            work,
            mount("state", "/state", true),
            mount("out", "/out", true),
        ],
    );
    let mut volumes = vec![
        json!({"name": "work", "emptyDir": {"sizeLimit": config.work_size}}),
        json!({"name": "state", "emptyDir": {}}),
        json!({"name": "out", "emptyDir": {}}),
    ];
    volumes.extend(
        stages
            .iter()
            .map(|s| json!({"name": format!("scratch-{s}"), "emptyDir": {}})),
    );
    if let Some(s) = &config.fetch_secret {
        volumes.push(secret_volume("fetch-credential", s));
    }
    if task.model.is_some()
        && let Some(s) = &config.model_secret
    {
        volumes.push(secret_volume("model-credential", s));
    }
    let labels = json!({
        "app.kubernetes.io/name": "lineworker-repair",
        "app.kubernetes.io/managed-by": "lineworker",
    });
    Ok(json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": name,
            "namespace": config.namespace,
            "labels": labels,
            "annotations": {
                "lineworker/repository": task.repo,
                "lineworker/pull": task.number.to_string(),
                "lineworker/head": task.head,
            },
        },
        "spec": {
            "backoffLimit": 0,
            "activeDeadlineSeconds": config.deadline_secs,
            "ttlSecondsAfterFinished": config.ttl_secs,
            "template": {
                "metadata": {"labels": labels},
                "spec": {
                    "restartPolicy": "Never",
                    "automountServiceAccountToken": false,
                    "enableServiceLinks": false,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": config.uid,
                        "runAsGroup": config.uid,
                        "fsGroup": config.uid,
                        "seccompProfile": {"type": "RuntimeDefault"},
                    },
                    "initContainers": init,
                    "containers": [finish],
                    "volumes": volumes,
                },
            },
        },
    }))
}

/// What a dry run adds about where the repair runs.
pub fn describe(runner: &RepairRunner) -> String {
    match runner {
        RepairRunner::Local => String::new(),
        RepairRunner::KubernetesJob(c) => format!(
            " (in a Kubernetes Job of image {} in namespace {}, which this version cannot start \
             yet: the repair fails as a configuration problem)",
            c.image, c.namespace
        ),
    }
}

#[cfg(test)]
#[path = "repair_job_test.rs"]
mod tests;
