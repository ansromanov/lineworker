//! A repair in a Kubernetes Job (`[repository.repair.runner] kind = "kubernetes-job"`): the
//! controller's side. See "An isolated runner" in docs/design.md.
//!
//! 1. Jobs an earlier run left are deleted (by their label and age).
//! 2. The Job of the attempt is created, then the Secret of its read token (a GitHub App token
//!    for this one repository, `contents: read`), owned by the live Job. A Job or a Secret that
//!    cannot be created is not the pull request's problem: nothing is recorded.
//! 3. lineworker waits for the Job, with its deadline and a little more, and reads the result
//!    line of its `finish` container (bounded, [`parse_result`]). The Secret and the Job are
//!    deleted whatever happened.
//! 4. A ready result is checked again in lineworker's own working copy, where nothing of the
//!    repository runs: the same merge is prepared, the bundle's commit must sit on it
//!    ([`Workspace::adopt`]), and the change must keep to the regenerable files or the model's
//!    path policy, hold no symlink, submodule or conflict marker, and no token lineworker knows.
//!    Then lineworker commits it itself and claims, pushes and releases as in its process.
//!
//! Every failure fails closed: nothing is pushed. The result comment and the report line are
//! those of a repair in lineworker's process.

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::act::Writer;
use crate::app::ReadTokens;
use crate::kube::{JOB_NAME_LABEL, JobApi, JobState, LABEL, pod, secret_manifest, stale};
use crate::model::Time;
use crate::model_repair::{ModelAttempt, ModelOutcome};
use crate::model_repair_decide::{Case, Gate};
use crate::notify::Notifier;
use crate::repair::{Attempt, Outcome, Report, Task, may_change, push_with_claim, unfit};
use crate::repair_job::{
    JobConfig, JobTask, RepairRunner, TASK_VERSION, fetch_secret_name, job_name, job_task, manifest,
};
use crate::repair_stage::{JobOutcome, JobResult, MAX_RESULT_BYTES, parse_result};
use crate::workspace::{Remote, Workspaces};

/// How often lineworker asks how the Job is.
pub const POLL: Duration = Duration::from_secs(10);
/// How long lineworker waits past the Job's deadline (for Kubernetes to mark it).
const GRACE_SECS: u64 = 120;
/// A Job of the repair namespace this much older than its deadline was left by a run that
/// stopped before deleting it.
const STALE_SECS: u64 = 600;
/// How many failed reads of the Job in a row end the wait.
const READ_FAILURES: u32 = 3;

/// What runs a repair's Job.
pub struct Jobs<'a> {
    pub api: &'a dyn JobApi,
    /// Mints the read token of a repository with `fetch_token`; `None` without a GitHub App.
    pub tokens: Option<&'a dyn ReadTokens>,
    pub sleep: &'a dyn Fn(Duration),
    pub clock: &'a dyn Fn() -> Time,
}

fn failed_result(stage: &str, why: impl Into<String>) -> JobResult {
    JobResult {
        version: TASK_VERSION,
        outcome: JobOutcome::Failed {
            stage: stage.into(),
            why: why.into(),
        },
        files: vec![],
        check: None,
        report: None,
        bundle: None,
    }
}

/// Deletes the Jobs (and their Secrets) of `namespace` an earlier run left; what failed.
pub fn clean_stale(jobs: &Jobs, config: &JobConfig, now: Time) -> Vec<String> {
    let age = (config.deadline_secs + GRACE_SECS + STALE_SECS).min(i64::MAX as u64) as Time;
    let pods = match jobs.api.pods(&config.namespace, LABEL) {
        Ok(items) => items.iter().map(pod).collect::<Vec<_>>(),
        Err(e) => return vec![format!("listing the repair pods failed: {e}")],
    };
    let mut notes = vec![];
    for job in stale(&pods, now.saturating_sub(age)) {
        let _ = jobs
            .api
            .delete_secret(&config.namespace, &fetch_secret_name(&job));
        if let Err(e) = jobs.api.delete_job(&config.namespace, &job) {
            notes.push(format!("deleting the stale Job {job} failed: {e}"));
        }
    }
    notes
}

/// Runs the Job of `task` to its result; the read token minted is added to `secrets`. `Err`
/// when the Job could not start (nothing to record); the notes say what cleaning up failed.
pub fn run_job(
    jobs: &Jobs,
    config: &JobConfig,
    task: &JobTask,
    secrets: &mut Vec<String>,
) -> (Result<JobResult, String>, Vec<String>) {
    let now = (jobs.clock)();
    let name = job_name(&task.repo, task.number, now);
    let ns = config.namespace.as_str();
    let job = match manifest(&name, config, task) {
        Ok(m) => m,
        Err(e) => return (Err(e), vec![]),
    };
    let uid = match jobs.api.create_job(&job) {
        Ok(uid) => uid,
        Err(e) => {
            return (
                Err(format!("the repair Job cannot be created: {e}")),
                vec![],
            );
        }
    };
    let started = (|| {
        if config.fetch_token {
            let tokens = jobs
                .tokens
                .ok_or("fetch_token = true needs a GitHub App to mint the read token")?;
            let token = tokens.read_token(&task.repo, now)?;
            secrets.push(token.clone());
            jobs.api
                .create_secret(&secret_manifest(ns, &name, &uid, &token))
                .map_err(|e| format!("the read token's Secret cannot be created: {e}"))?;
        }
        Ok::<(), String>(())
    })();
    let result = started.map(|()| wait(jobs, config, &name));
    let mut notes = vec![];
    if config.fetch_token
        && let Err(e) = jobs.api.delete_secret(ns, &fetch_secret_name(&name))
    {
        notes.push(format!("deleting the read token's Secret failed: {e}"));
    }
    if let Err(e) = jobs.api.delete_job(ns, &name) {
        notes.push(format!("deleting the Job failed: {e}"));
    }
    (result, notes)
}

/// Waits for the Job `name` until its deadline (and [`GRACE_SECS`]) and reads its result.
fn wait(jobs: &Jobs, config: &JobConfig, name: &str) -> JobResult {
    let ns = config.namespace.as_str();
    let until = (jobs.clock)().saturating_add((config.deadline_secs + GRACE_SECS) as Time);
    let mut failures = 0;
    let state = loop {
        match jobs.api.job(ns, name) {
            Ok(job) => {
                failures = 0;
                match crate::kube::job_state(&job) {
                    JobState::Running => {}
                    done => break done,
                }
            }
            Err(e) => {
                failures += 1;
                if failures >= READ_FAILURES {
                    return failed_result("job", format!("the Job cannot be read: {e}"));
                }
            }
        }
        if (jobs.clock)() >= until {
            return failed_result(
                "job",
                format!(
                    "the Job did not finish within {} s",
                    config.deadline_secs + GRACE_SECS
                ),
            );
        }
        (jobs.sleep)(POLL);
    };
    let pods = match jobs.api.pods(ns, &format!("{JOB_NAME_LABEL}={name}")) {
        Ok(items) => items.iter().map(pod).collect::<Vec<_>>(),
        Err(e) => return failed_result("job", format!("the Job's pod cannot be read: {e}")),
    };
    if let JobState::Failed(why) = state {
        return match pods.iter().find_map(|p| p.failure.clone()) {
            Some((stage, why)) => failed_result(&stage, why),
            None => failed_result("job", why),
        };
    }
    let [p] = pods.as_slice() else {
        return failed_result("job", format!("the Job has {} pods, not one", pods.len()));
    };
    match jobs.api.log(ns, &p.name, "finish", MAX_RESULT_BYTES + 1) {
        Ok(log) => parse_result(&log, MAX_RESULT_BYTES).unwrap_or_else(|e| failed_result("job", e)),
        Err(e) => failed_result("job", format!("the Job's result cannot be read: {e}")),
    }
}

/// How a repair in a Job ended, before it is told as a repair with or without a model.
enum End {
    Pushed(String),
    Unfit(Vec<String>),
    Unresolved(String),
    UsageLimit(Time, bool),
    Unauthenticated(String),
    Failed(&'static str, String),
}

/// A stage of a Job's result as a stage of an attempt.
pub(crate) fn stage_of(stage: &str) -> &'static str {
    const KNOWN: &[&str] = &[
        "checkout",
        "merge",
        "model",
        "commands",
        "regenerate",
        "fast check",
        "commit",
        "finish",
        "fetch",
        "paths",
    ];
    KNOWN
        .iter()
        .find(|s| **s == stage)
        .copied()
        .unwrap_or("job")
}

/// What an attempt in a Job did, as the in-process attempts keep it.
struct Done {
    end: End,
    files: Vec<String>,
    check: Option<(bool, String)>,
    report: Option<crate::model_usage::ModelReport>,
    unreleased: Option<String>,
    notes: Vec<String>,
}

/// The attempt: the Job, then the check in lineworker's workspace and the push. `Err` when the
/// Job could not start.
#[allow(clippy::too_many_arguments)]
fn attempt(
    jobs: &Jobs,
    workspaces: &dyn Workspaces,
    writer: &dyn Writer,
    notifier: Option<&dyn Notifier>,
    remote: &Remote,
    task: &Task,
    agent: &str,
    now: Time,
    with_model: bool,
) -> Result<Done, String> {
    let RepairRunner::KubernetesJob(config) = &task.config.runner else {
        return Err("the repair's runner is not a Kubernetes Job".into());
    };
    let mut done = Done {
        end: End::Failed("checkout", "not started".into()),
        files: vec![],
        check: None,
        report: None,
        unreleased: None,
        notes: vec![],
    };
    if !may_change(task) {
        done.end = End::Failed("checkout", "the branch may not be changed".into());
        return Ok(done);
    }
    // The Job pulls from the remote's address alone: the push token stays here.
    let spec = job_task(task, &Remote::new(remote.url.clone(), None), with_model)?;
    done.notes = clean_stale(jobs, config, now);
    let mut secrets = vec![];
    let (result, notes) = run_job(jobs, config, &spec, &mut secrets);
    done.notes.extend(notes);
    let result = match result {
        Ok(r) => r,
        Err(e) => {
            let mut e = e;
            for n in &done.notes {
                e.push_str(&format!("; {n}"));
            }
            return Err(e);
        }
    };
    done.files = result.files.clone();
    done.check = result.check.clone();
    done.report = result.report.clone();
    done.end = match result.outcome {
        JobOutcome::Ready { .. } => match rejudged(task, &done, now).filter(|_| with_model) {
            Some(end) => end,
            None => {
                secrets.extend(remote.token().map(str::to_string));
                check_and_push(
                    &mut done, workspaces, writer, notifier, remote, task, agent, now, &result,
                    &secrets, with_model,
                )
            }
        },
        JobOutcome::Unfit { files } => End::Unfit(files),
        JobOutcome::Unresolved { why } => End::Unresolved(why),
        JobOutcome::UsageLimit { until, read } => End::UsageLimit(until, read),
        JobOutcome::Unauthenticated { why } => End::Unauthenticated(why),
        JobOutcome::Failed { stage, why } => End::Failed(stage_of(&stage), why),
        JobOutcome::Answered => {
            End::Failed("job", "the Job returned a review, not a repair".into())
        }
    };
    Ok(done)
}

/// The model's report of a ready result judged again as in lineworker's process (a usage
/// limit, a refused credential, an error, another model, no `RESOLVED`): `None` when it holds.
fn rejudged(task: &Task, done: &Done, now: Time) -> Option<End> {
    let Some(m) = &task.config.model else {
        return Some(End::Failed(
            "model",
            "the repository has no model repair".into(),
        ));
    };
    let Some(report) = &done.report else {
        return Some(End::Failed(
            "model",
            "the Job's result holds no model report".into(),
        ));
    };
    Some(match crate::model_repair::judge(&m.model, report, now)? {
        ModelOutcome::Unresolved { why } => End::Unresolved(why),
        ModelOutcome::UsageLimit { until, read } => End::UsageLimit(until, read),
        ModelOutcome::Unauthenticated { why } => End::Unauthenticated(why),
        ModelOutcome::Failed { stage, why } => End::Failed(stage, why),
        ModelOutcome::Pushed { .. } | ModelOutcome::Answered => {
            End::Failed("model", "an unexpected verdict".into())
        }
    })
}

/// Checks a ready result in lineworker's own workspace and pushes it.
#[allow(clippy::too_many_arguments)]
fn check_and_push(
    done: &mut Done,
    workspaces: &dyn Workspaces,
    writer: &dyn Writer,
    notifier: Option<&dyn Notifier>,
    remote: &Remote,
    task: &Task,
    agent: &str,
    now: Time,
    result: &JobResult,
    secrets: &[String],
    with_model: bool,
) -> End {
    let model = task.config.model.as_ref().filter(|_| with_model);
    if with_model && model.is_none() {
        return End::Failed("checkout", "the repository has no model repair".into());
    }
    let paths = |why: String| End::Failed("paths", why);
    let mut ws = match workspaces.open() {
        Ok(ws) => ws,
        Err(e) => return End::Failed("checkout", e),
    };
    if let Err(e) = ws.checkout(remote, &task.branch, &task.head, &task.base) {
        return End::Failed("checkout", e);
    }
    let mut conflicts = vec![];
    if task.case == Case::Conflict {
        conflicts = match ws.merge(&task.base) {
            Ok(c) if c.is_empty() => {
                return End::Failed(
                    "merge",
                    format!("{} merges without a conflict here", task.base),
                );
            }
            Ok(c) => c,
            Err(e) => return End::Failed("merge", e),
        };
        let prepared = if model.is_some() {
            ws.stage(&conflicts)
        } else {
            let outside = unfit(&conflicts, &task.config);
            if !outside.is_empty() {
                return End::Unfit(outside);
            }
            ws.take_theirs(&conflicts)
        };
        if let Err(e) = prepared {
            return End::Failed("merge", e);
        }
    }
    let seal = match ws.seal() {
        Ok(s) => s,
        Err(e) => return End::Failed("checkout", e),
    };
    let bundle = match result.bundle.as_deref().map(|b| STANDARD.decode(b)) {
        Some(Ok(b)) => b,
        _ => return End::Failed("finish", "the Job's result holds no readable bundle".into()),
    };
    if let Err(e) = ws.adopt(&bundle) {
        return paths(e);
    }
    let changed = match ws.changes(&seal) {
        Ok(c) => c,
        Err(e) => return paths(e),
    };
    match model {
        Some(m) => {
            let refused = m.refused(&changed);
            if !refused.is_empty() {
                return paths(format!(
                    "the change touches paths it may not: {}",
                    refused.join(", ")
                ));
            }
        }
        None => {
            let outside = unfit(&changed, &task.config);
            if !outside.is_empty() {
                return End::Unfit(outside);
            }
        }
    }
    let mut touched = conflicts.clone();
    touched.extend(changed.iter().filter(|p| !conflicts.contains(p)).cloned());
    match ws.special_paths(&touched) {
        Ok(odd) if odd.is_empty() => {}
        Ok(odd) => {
            return paths(format!(
                "the change holds a symlink or a submodule: {}",
                odd.join(", ")
            ));
        }
        Err(e) => return paths(e),
    }
    if task.case == Case::RedChecks && changed.is_empty() {
        return paths("the model changed nothing".into());
    }
    match ws.conflict_markers(&conflicts) {
        Ok(left) if left.is_empty() => {}
        Ok(left) => return paths(format!("conflict markers are left in {}", left.join(", "))),
        Err(e) => return paths(e),
    }
    let Some(dir) = ws.path() else {
        return paths("the workspace has no directory to search".into());
    };
    for secret in secrets {
        match crate::secret_scan::find(&dir, secret) {
            Ok(None) => {}
            Ok(Some(file)) => {
                // Said without the words a comment drops as a possible secret.
                return paths(format!(
                    "the change holds what lineworker reads or pushes this repository with \
                     ({file})"
                ));
            }
            Err(e) => return paths(e),
        }
    }
    if let Err(e) = ws.stage(&changed) {
        return End::Failed("commit", e);
    }
    let mut files = conflicts;
    files.extend(changed);
    files.sort();
    files.dedup();
    done.files = files;
    done.check = Some((true, String::new()));
    let message = match (model, &done.report) {
        (Some(_), Some(r)) => crate::model_repair::commit_message(task, &r.model, &done.files),
        _ => crate::repair::commit_message(task, &done.files),
    };
    match push_with_claim(
        ws.as_mut(),
        writer,
        notifier,
        task,
        agent,
        now,
        &message,
        &mut done.unreleased,
    ) {
        Ok(commit) => End::Pushed(commit),
        Err((stage, why)) => End::Failed(stage, why),
    }
}

/// `report` with what cleaning up failed.
fn with_notes(mut report: Report, notes: &[String]) -> Report {
    for n in notes {
        report.line.push_str(&format!("; {n}"));
    }
    report
}

/// A repair without a model in a Job; see the module's documentation.
#[allow(clippy::too_many_arguments)]
pub fn repair(
    jobs: &Jobs,
    workspaces: &dyn Workspaces,
    writer: &dyn Writer,
    notifier: Option<&dyn Notifier>,
    remote: &Remote,
    task: &Task,
    agent: &str,
    now: Time,
) -> Result<Report, String> {
    let d = attempt(
        jobs, workspaces, writer, notifier, remote, task, agent, now, false,
    )?;
    let outcome = match d.end {
        End::Pushed(commit) => Outcome::Pushed { commit },
        End::Unfit(files) => Outcome::Unfit { files },
        End::Failed(stage, why) => Outcome::Failed { stage, why },
        End::Unresolved(why) | End::Unauthenticated(why) => Outcome::Failed { stage: "job", why },
        End::UsageLimit(..) => Outcome::Failed {
            stage: "job",
            why: "a usage limit without a model".into(),
        },
    };
    let a = Attempt {
        outcome,
        files: d.files,
        check: d.check,
    };
    crate::repair::record(writer, task, &a, d.unreleased).map(|r| with_notes(r, &d.notes))
}

/// A repair with a model in a Job; see the module's documentation. A usage limit is noted in
/// `gate`.
#[allow(clippy::too_many_arguments)]
pub fn model_repair(
    jobs: &Jobs,
    workspaces: &dyn Workspaces,
    writer: &dyn Writer,
    notifier: Option<&dyn Notifier>,
    remote: &Remote,
    task: &Task,
    agent: &str,
    now: Time,
    gate: &Gate,
) -> Result<Report, String> {
    if let Some(until) = gate.until().filter(|t| *t > now) {
        return Ok(Report {
            pushed: None,
            line: format!(
                "left out the repair with a model: the model's usage limit holds until {}",
                crate::time::utc(until)
            ),
            spent: false,
            record: None,
        });
    }
    let held = match crate::repair::claim_before(writer, notifier, task, agent, now) {
        Ok(held) => held,
        Err(why) => {
            return Ok(Report {
                pushed: None,
                line: format!(
                    "left out the repair with a model: the claim was refused ({}); nothing was \
                     changed",
                    crate::repair::scrub(&crate::repair::last_lines(&why, 1))
                ),
                spent: false,
                record: None,
            });
        }
    };
    let d = attempt(
        jobs, workspaces, writer, notifier, remote, task, agent, now, true,
    );
    let mut d = match d {
        Ok(d) => d,
        Err(e) => {
            // Whatever the attempt came to, the claim made before it is given back.
            let mut late = None;
            let said = "the repair did not finish";
            crate::repair::release_after(writer, notifier, held, said, now, &mut late);
            return Err(e);
        }
    };
    let outcome = match d.end {
        End::Pushed(commit) => ModelOutcome::Pushed { commit },
        End::Unfit(files) => ModelOutcome::Failed {
            stage: "paths",
            why: format!("the change touches paths it may not: {}", files.join(", ")),
        },
        End::Unresolved(why) => ModelOutcome::Unresolved { why },
        End::UsageLimit(until, read) => ModelOutcome::UsageLimit { until, read },
        End::Unauthenticated(why) => ModelOutcome::Unauthenticated { why },
        End::Failed(stage, why) => ModelOutcome::Failed { stage, why },
    };
    let mut late = None;
    let said = crate::repair_log::said(&outcome);
    crate::repair::release_after(writer, notifier, held, &said, now, &mut late);
    d.unreleased = d.unreleased.or(late);
    let a = ModelAttempt {
        outcome,
        files: d.files,
        check: d.check,
        report: d.report,
        answers: vec![],
    };
    crate::model_repair::record(writer, task, gate, &a, d.unreleased)
        .map(|r| with_notes(r, &d.notes))
}

#[cfg(test)]
#[path = "repair_job_run_test.rs"]
mod tests;
