//! Where a repair runs: in lineworker's process ([`RepairRunner::Local`], the default) or in a
//! Kubernetes Job of its own ([`RepairRunner::KubernetesJob`]), configured per repository in
//! `[repository.repair.runner]`. See "An isolated runner" in docs/design.md.
//!
//! A repair runs the pull request's code (the regeneration and the fast check). In a Job, the
//! whole attempt runs in a pod of the repository's own image, one container per stage, through
//! `lineworker repair-job <stage>`:
//!
//! 1. `fetch` clones the branch and the base and prepares the merge, with the repository's read
//!    credential when it is private (`fetch_token`: a token of this attempt in a Secret the Job
//!    owns); no code of the pull request runs here;
//! 2. `model` (only with `[repository.repair.model]`) runs Claude Code with the model's
//!    credential (`model_secret`) and no shell;
//! 3. `commands` runs the regeneration and the fast check with **no credential at all** and
//!    without the volume where the earlier stages keep their state;
//! 4. `finish` reports the result. It holds no credential and pushes nothing: lineworker checks
//!    the result again in its own process and pushes it, as it does today.
//!
//! This module is pure: the configuration, the task a Job is given ([`JobTask`]) and the Job's
//! manifest ([`manifest`]). The stages are [`crate::repair_stage`]; starting the Job, reading its
//! result and pushing it are [`crate::repair_job_run`]. Where lineworker cannot reach the
//! Kubernetes API, a repository that names a Job fails closed, as a configuration problem, and
//! nothing of its repair runs in lineworker's process.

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
/// in the stage's own scratch volume, and git's trust in `/work` (`safe.directory`: the volume
/// is not owned by the stage's user). Credentials are files in a mounted Secret, never
/// variables. lineworker's own git commands set the same trust themselves.
pub const ENV: &[&str] = &[
    "LINEWORKER_TASK",
    "HOME",
    "TMPDIR",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_KEY_0",
    "GIT_CONFIG_VALUE_0",
];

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
    /// Whether the Job needs a credential to read the repository (a private one): lineworker
    /// then writes a GitHub App installation token for this repository alone into a Secret of
    /// the attempt, `<job name>-fetch`, owned by the Job (default false: a public repository).
    pub fetch_token: Option<bool>,
    /// The time the whole Job may take (default: the commands' and the model's timeouts plus
    /// 600 seconds).
    pub deadline_secs: Option<u64>,
    /// The CPU, the memory and the size of the working copy of the Job (defaults 2, 4Gi, 10Gi).
    pub cpu: Option<String>,
    pub memory: Option<String>,
    pub work_size: Option<String>,
    /// The size of each stage's scratch volume: its home and caches (default 2Gi).
    pub scratch_size: Option<String>,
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
    pub fetch_token: bool,
    pub deadline_secs: u64,
    pub cpu: String,
    pub memory: String,
    pub work_size: String,
    pub scratch_size: String,
    /// The ephemeral storage of every container, in bytes: every emptyDir of the pod together,
    /// and [`LOG_BYTES`] for its logs.
    pub ephemeral_bytes: u64,
    pub ttl_secs: u64,
    pub uid: u32,
}

/// Time for git and the start of the pod, beside the commands and the model.
const SLACK_SECS: u64 = 600;

/// The size of the small volumes: the earlier stages' state, and the commands' results.
pub const SMALL_VOLUME: &str = "64Mi";
const SMALL_BYTES: u64 = 64 * 1024 * 1024;

/// Room for the containers' logs in their ephemeral storage, beside the volumes.
pub const LOG_BYTES: u64 = 1024 * 1024 * 1024;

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

/// The bytes of a size as people write it for Kubernetes, whole: `10Gi`, `512Mi`, `1G`, `4096`.
/// `None` for anything else, or a size too large to count.
fn bytes(s: &str) -> Option<u64> {
    let digits = s.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit: u64 = match &s[digits.len()..] {
        "" => 1,
        "k" => 1000,
        "M" => 1000_u64.pow(2),
        "G" => 1000_u64.pow(3),
        "T" => 1000_u64.pow(4),
        "Ki" => 1 << 10,
        "Mi" => 1 << 20,
        "Gi" => 1 << 30,
        "Ti" => 1 << 40,
        _ => return None,
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok()?.checked_mul(unit)
}

/// Whether `image` is a reference a registry accepts and is pinned: by a digest (`@sha256:` and
/// 64 lower-case hexadecimal digits, a tag before it allowed), or by a tag other than `latest`.
/// The grammar of the distribution project's references: an optional registry host (a name with
/// a `.` or a port, or `localhost`), then path components of lower-case letters and digits
/// joined by `.`, `_`, `__` or dashes, then `:tag` (`[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}`). The
/// tag is after the last `/`, so the port of a registry is no tag. A bracketed IPv6 registry
/// host (`[::1]:5000`) is not supported: it is refused.
fn pinned(image: &str) -> bool {
    let (rest, digest) = match image.split_once('@') {
        Some((rest, digest)) => (rest, Some(digest)),
        None => (image, None),
    };
    if let Some(d) = digest {
        let hex = d.strip_prefix("sha256:").unwrap_or("");
        if hex.len() != 64
            || !hex
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
        {
            return false;
        }
    }
    let slash = rest.rfind('/').map_or(0, |i| i + 1);
    let (name, tag) = match rest[slash..].find(':') {
        Some(k) => (&rest[..slash + k], Some(&rest[slash + k + 1..])),
        None => (rest, None),
    };
    let tag_ok = |t: &str| {
        t.len() <= 128
            && t.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            && t.chars()
                .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
    };
    match (tag, digest) {
        (Some(t), _) if !tag_ok(t) => return false,
        (Some("latest"), None) | (None, None) => return false,
        _ => {}
    }
    let mut parts: Vec<&str> = name.split('/').collect();
    let host = parts.len() > 1 && (parts[0].contains(['.', ':']) || parts[0] == "localhost");
    if host && !registry(parts.remove(0)) {
        return false;
    }
    parts.iter().all(|p| component(p))
}

/// A registry host as a reference names it: DNS-like labels joined by `.`, an optional port.
fn registry(host: &str) -> bool {
    let (name, port) = match host.split_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (host, None),
    };
    let label = |l: &str| {
        !l.is_empty()
            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    name.split('.').all(label)
        && port.is_none_or(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// One path component of a reference: `[a-z0-9]+` joined by `.`, `_`, `__` or dashes.
fn component(part: &str) -> bool {
    let alnum = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    let mut runs = Vec::new();
    let mut sep = String::new();
    let mut word = false;
    for c in part.chars() {
        if alnum(c) {
            if !word {
                runs.push(std::mem::take(&mut sep));
            }
            word = true;
        } else if "._-".contains(c) {
            word = false;
            sep.push(c);
        } else {
            return false;
        }
    }
    // The first separator is what came before the first word: nothing.
    word && runs.first().is_some_and(String::is_empty)
        && runs[1..].iter().all(|s| {
            s == "." || s == "_" || s == "__" || (!s.is_empty() && s.chars().all(|c| c == '-'))
        })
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
        budget_secs: Option<u64>,
    ) -> Result<RepairRunner, String> {
        let bad = |what: String| Err(format!("the repair runner of {repo:?} {what}"));
        if self.kind == RunnerKind::Local {
            let only_kind = RunnerSection {
                kind: RunnerKind::Local,
                image: None,
                namespace: None,
                model_secret: None,
                fetch_token: None,
                deadline_secs: None,
                cpu: None,
                memory: None,
                work_size: None,
                scratch_size: None,
                ttl_secs: None,
                uid: None,
            };
            if *self != only_kind {
                return bad("is local; its other keys belong to kind = \"kubernetes-job\"".into());
            }
            return Ok(RepairRunner::Local);
        }
        let image = self.image.clone().unwrap_or_default();
        if !pinned(&image) {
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
        if let Some(v) = &self.model_secret
            && !dns_subdomain(v)
        {
            return bad(format!(
                "has a model_secret Kubernetes does not accept: {v:?}"
            ));
        }
        match (with_model, &self.model_secret) {
            (true, None) => return bad("needs a model_secret for the repair with a model".into()),
            (false, Some(_)) => {
                return bad("has a model_secret but the repair has no model section".into());
            }
            _ => {}
        }
        let Some(budget_secs) = budget_secs else {
            return bad(
                "has timeouts (timeout_secs, the model's timeout_secs) too large to add up".into(),
            );
        };
        let Some(deadline_secs) = self
            .deadline_secs
            .or_else(|| budget_secs.checked_add(SLACK_SECS))
        else {
            return bad("has timeouts too large for a default deadline_secs".into());
        };
        // activeDeadlineSeconds and ttlSecondsAfterFinished are an int64 and an int32.
        if i64::try_from(deadline_secs).is_err() {
            return bad(format!(
                "has deadline_secs {deadline_secs}, more than Kubernetes reads"
            ));
        }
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
        if i32::try_from(ttl_secs).is_err() {
            return bad(format!(
                "has ttl_secs {ttl_secs}, more than Kubernetes reads"
            ));
        }
        let uid = self.uid.unwrap_or(65532);
        if uid == 0 {
            return bad("has uid 0: a Job never runs as root".into());
        }
        let mut sizes = Vec::new();
        for (key, value, default) in [("cpu", &self.cpu, "2"), ("memory", &self.memory, "4Gi")] {
            let v = value.clone().unwrap_or_else(|| default.into());
            if !quantity(&v) {
                return bad(format!("has a {key} Kubernetes cannot read: {v:?}"));
            }
            sizes.push(v);
        }
        let [cpu, memory] = <[String; 2]>::try_from(sizes).expect("two sizes");
        let mut disks = Vec::new();
        for (key, value, default) in [
            ("work_size", &self.work_size, "10Gi"),
            ("scratch_size", &self.scratch_size, "2Gi"),
        ] {
            let v = value.clone().unwrap_or_else(|| default.into());
            let Some(n) = bytes(&v) else {
                return bad(format!(
                    "has a {key} that is not a whole size Kubernetes can read: {v:?}"
                ));
            };
            disks.push((key, v, n));
        }
        let [(_, work_size, work), (_, scratch_size, scratch)] =
            <[(&str, String, u64); 2]>::try_from(disks).expect("two disks");
        // fetch, model, commands, finish: a scratch volume each; the state and the results.
        let stages: u64 = if with_model { 4 } else { 3 };
        let Some(ephemeral_bytes) = scratch
            .checked_mul(stages)
            .and_then(|s| s.checked_add(work))
            .and_then(|s| s.checked_add(2 * SMALL_BYTES + LOG_BYTES))
        else {
            return bad("has a work_size or scratch_size too large to add up".into());
        };
        Ok(RepairRunner::KubernetesJob(JobConfig {
            image,
            namespace,
            model_secret: self.model_secret.clone(),
            fetch_token: self.fetch_token.unwrap_or(false),
            deadline_secs,
            cpu,
            memory,
            work_size,
            scratch_size,
            ephemeral_bytes,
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

/// The task of a Job for `task`, pulled from `remote`: a repair with a model when `with_model`
/// (the stages then run the model and only the fast check), else the repair without one (the
/// regeneration and the fast check). Only the remote's address is taken; one with credentials in
/// it is refused.
pub fn job_task(task: &Task, remote: &Remote, with_model: bool) -> Result<JobTask, String> {
    let authority = remote
        .url
        .split_once("://")
        .map_or("", |(_, rest)| rest.split('/').next().unwrap_or(""));
    if authority.contains('@') {
        return Err("the remote's address holds credentials; a Job is never given them".into());
    }
    let c = &task.config;
    // A repair without a model in a repository that also repairs with one carries no model.
    let model = c.model.as_ref().filter(|_| with_model).map(|m| JobModel {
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

/// The part of `task` the container of `stage` is given: each stage gets only what it reads, so
/// that the pull request's code, which runs in `commands` and can read that container's
/// environment, sees no log, nothing of the model's prompt and no remote.
///
/// - `fetch`: the remote, the refs, the regenerable files and the model (whether there is one);
/// - `model`: the refs, the failed checks' logs, the fast check and the model;
/// - `commands`: the regeneration (without a model), the fast check and their limit;
/// - `finish`: the refs it bundles against.
pub fn stage_task(task: &JobTask, stage: &str) -> JobTask {
    let mut t = JobTask {
        version: task.version,
        repo: String::new(),
        number: 0,
        url: String::new(),
        branch: String::new(),
        head: String::new(),
        base: String::new(),
        case: task.case,
        regenerable: vec![],
        regenerate: vec![],
        fast_check: vec![],
        timeout_secs: 0,
        model: None,
        logs: vec![],
    };
    match stage {
        "fetch" => {
            (t.repo, t.number, t.url) = (task.repo.clone(), task.number, task.url.clone());
            (t.branch, t.head, t.base) =
                (task.branch.clone(), task.head.clone(), task.base.clone());
            (t.regenerable, t.model) = (task.regenerable.clone(), task.model.clone());
        }
        "model" => {
            (t.branch, t.base) = (task.branch.clone(), task.base.clone());
            (t.logs, t.fast_check) = (task.logs.clone(), task.fast_check.clone());
            t.model = task.model.clone();
        }
        "commands" => {
            if task.model.is_none() {
                t.regenerate = task.regenerate.clone();
            }
            (t.fast_check, t.timeout_secs) = (task.fast_check.clone(), task.timeout_secs);
        }
        _ => (t.head, t.base) = (task.head.clone(), task.base.clone()),
    }
    t
}

/// FNV-1a (64 bits) of `text`: a stable tag of a repository's name in a Job's name.
fn tag(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h: u64, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// `n` in base 36, lower case: at most 13 characters for a `u64`.
fn base36(mut n: u64) -> String {
    let mut digits = Vec::new();
    loop {
        digits.push(char::from_digit((n % 36) as u32, 36).expect("a digit below 36"));
        n /= 36;
        if n == 0 {
            break;
        }
    }
    digits.iter().rev().collect()
}

/// The name of the Job of one attempt: `lw-repair-<repository tag>-<number>-<time>`, each in base
/// 36 (the tag a 64-bit hash of the repository's name in lower case, the time in seconds). Two
/// attempts of one repository and pull request in different seconds differ; two repositories get
/// the same name only if their tags collide (a 64-bit hash) and the number and the second are the
/// same too. At most 51 characters, so that the Secret of its read token
/// ([`fetch_secret_name`]) is a DNS label too. The Job's annotations name them for people.
pub fn job_name(repo: &str, number: u64, now: crate::model::Time) -> String {
    format!(
        "lw-repair-{}-{}-{}",
        base36(tag(&repo.to_ascii_lowercase())),
        base36(number),
        base36(now.max(0).unsigned_abs())
    )
}

/// The Secret of an attempt's read credential: lineworker creates it after the Job `job`, owned
/// by that Job (so Kubernetes deletes it with the Job), and deletes it after the attempt. The pod
/// cannot start before it exists: a Secret volume that is not optional holds the pod until it
/// can be mounted.
pub fn fetch_secret_name(job: &str) -> String {
    format!("{job}-fetch")
}

/// The forge rules of a Job runner, checked at start: never on Gitea, whose tokens cannot yet be
/// scoped to one repository for a Job; a read credential only from a GitHub App, which can mint
/// a token for this repository alone.
pub fn check_forge(
    runner: &RepairRunner,
    repo: &str,
    on_gitea: bool,
    github_app: bool,
) -> Result<(), String> {
    let RepairRunner::KubernetesJob(c) = runner else {
        return Ok(());
    };
    if on_gitea {
        return Err(format!(
            "the repair runner of {repo:?} is a Kubernetes Job, which is not available on Gitea"
        ));
    }
    if c.fetch_token && !github_app {
        return Err(format!(
            "the repair runner of {repo:?} has fetch_token = true, which needs a GitHub App"
        ));
    }
    Ok(())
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
    let mut tasks = std::collections::HashMap::new();
    for stage in ["fetch", "model", "commands", "finish"] {
        let text = serde_json::to_string(&stage_task(task, stage)).map_err(|e| e.to_string())?;
        if text.len() > MAX_TASK_BYTES {
            return Err(format!(
                "the task of the Job is too large ({} bytes, at most {MAX_TASK_BYTES})",
                text.len()
            ));
        }
        tasks.insert(stage, text);
    }
    let resources = json!({
        "cpu": config.cpu,
        "memory": config.memory,
        "ephemeral-storage": config.ephemeral_bytes.to_string(),
    });
    let container = |stage: &str, mut mounts: Vec<Value>| {
        mounts.push(mount(&format!("scratch-{stage}"), "/scratch", false));
        json!({
            "name": stage,
            "image": config.image,
            "command": ["lineworker", "repair-job", stage],
            "env": [
                {"name": ENV[0], "value": tasks[stage]},
                {"name": ENV[1], "value": "/scratch"},
                {"name": ENV[2], "value": "/scratch"},
                {"name": ENV[3], "value": "1"},
                {"name": ENV[4], "value": "safe.directory"},
                {"name": ENV[5], "value": "/work"},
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
    if config.fetch_token {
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
        json!({"name": "state", "emptyDir": {"sizeLimit": SMALL_VOLUME}}),
        json!({"name": "out", "emptyDir": {"sizeLimit": SMALL_VOLUME}}),
    ];
    volumes.extend(stages.iter().map(
        |s| json!({"name": format!("scratch-{s}"), "emptyDir": {"sizeLimit": config.scratch_size}}),
    ));
    if config.fetch_token {
        volumes.push(secret_volume("fetch-credential", &fetch_secret_name(name)));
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
            " (in a Kubernetes Job of image {} in namespace {}; lineworker checks the result \
             again and pushes it itself; outside a cluster the repair fails as a configuration \
             problem)",
            c.image, c.namespace
        ),
    }
}

#[cfg(test)]
#[path = "repair_job_test.rs"]
mod tests;
