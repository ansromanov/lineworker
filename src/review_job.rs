//! The review in a Kubernetes Job (`[repository.repair.runner] kind = "kubernetes-job"`): the
//! controller's side. See "An isolated runner" and "Review" in docs/design.md.
//!
//! It is the Job of a repair, run read-only: lineworker takes the diff of the pull request in its
//! own workspace (nothing of the repository runs there; a denied file is left out), builds the
//! prompt, and the Job gets the branch at its head, the prompt and the model's credential. Its
//! `model` stage runs `claude` with the read-only tools of a review ([`crate::review::TOOLS`]) and
//! searches the working copy for the credential; there is no `commands` stage, nothing is
//! committed or bundled, and the result is the model's report. The Job gets no token that writes:
//! lineworker reads the answer, judges it again as in its own process, and writes the one comment
//! itself.
//!
//! Every failure fails closed: a Job that cannot start leaves no trace (the next pass tries
//! again); one that ran and failed is the head's note, as in lineworker's process.

use crate::model::{PullRequest, Time};
use crate::model_repair::{ModelOutcome, judge};
use crate::model_repair_decide::{Case, ModelRepairConfig};
use crate::repair_job::{JobConfig, JobModel, JobTask, TASK_VERSION, credential_free};
use crate::repair_job_run::{Jobs, clean_stale, run_job, stage_of};
use crate::repair_stage::JobOutcome;
use crate::review::{ReviewAttempt, concluded, failed, pr_diff, prompt, without_denied};
use crate::review_diff::DiffLines;
use crate::workspace::{Remote, Workspaces};

/// The task of the Job that reviews `pr`, given `text` as its prompt. Only the remote's address
/// goes in; one with credentials in it is refused.
pub fn job_task(
    pr: &PullRequest,
    repo: &str,
    url: &str,
    config: &ModelRepairConfig,
    text: String,
) -> Result<JobTask, String> {
    credential_free(url)?;
    Ok(JobTask {
        version: TASK_VERSION,
        repo: repo.to_string(),
        number: pr.number,
        url: url.to_string(),
        branch: pr.head_branch.clone(),
        head: pr.head.clone(),
        base: pr.base_branch.clone(),
        // The branch alone is checked out: no merge.
        case: Case::RedChecks,
        regenerable: vec![],
        regenerate: vec![],
        fast_check: vec![],
        timeout_secs: 0,
        model: Some(JobModel::of(config)),
        logs: vec![],
        review: true,
        prompt: text,
    })
}

/// Reviews `pr` of `repo` in a Job; see the module's documentation.
#[allow(clippy::too_many_arguments)]
pub fn attempt(
    jobs: &Jobs,
    job: &JobConfig,
    workspaces: &dyn Workspaces,
    repo: &str,
    remote: &Remote,
    pr: &PullRequest,
    config: &ModelRepairConfig,
    now: Time,
) -> ReviewAttempt {
    let diff = match workspaces.open() {
        Ok(mut ws) => match pr_diff(ws.as_mut(), remote, pr) {
            Ok(d) => d,
            Err((stage, why)) => return failed(stage, why),
        },
        Err(e) => return failed("checkout", e),
    };
    let shown = without_denied(&diff, &config.deny_paths);
    let task = match job_task(pr, repo, &remote.url, config, prompt(pr, &shown, config)) {
        Ok(t) => t,
        Err(e) => return failed("start", e),
    };
    let mut notes = clean_stale(jobs, job, now);
    let mut secrets: Vec<String> = remote.token().map(str::to_string).into_iter().collect();
    let (result, more) = run_job(jobs, job, &task, &mut secrets);
    notes.extend(more);
    let result = match result {
        Ok(r) => r,
        Err(e) => return failed("start", notes.iter().fold(e, |e, n| format!("{e}; {n}"))),
    };
    let outcome = match result.outcome {
        JobOutcome::Answered => ModelOutcome::Answered,
        JobOutcome::Unresolved { why } => ModelOutcome::Unresolved { why },
        JobOutcome::UsageLimit { until, read } => ModelOutcome::UsageLimit { until, read },
        JobOutcome::Unauthenticated { why } => ModelOutcome::Unauthenticated { why },
        JobOutcome::Failed { stage, why } => ModelOutcome::Failed {
            stage: stage_of(&stage),
            why,
        },
        JobOutcome::Ready { .. } | JobOutcome::Unfit { .. } => ModelOutcome::Failed {
            stage: "job",
            why: "the Job of a review returned a change".into(),
        },
    };
    let (Some(report), ModelOutcome::Answered) = (result.report.clone(), &outcome) else {
        return match (result.report, outcome) {
            (Some(report), o @ ModelOutcome::Unresolved { .. }) => {
                concluded(&shown, config, report, Some(o))
            }
            (_, ModelOutcome::Answered) => failed("model", "the Job's result holds no report"),
            (report, outcome) => ReviewAttempt {
                outcome,
                findings: vec![],
                diff_lines: DiffLines::new(),
                report,
            },
        };
    };
    // The Job judged the answer; lineworker judges it again, and the answer must not hold a token
    // lineworker reads or pushes this repository with.
    let leaked = secrets
        .iter()
        .any(|s| !s.is_empty() && report.result.contains(s));
    let verdict = judge(&config.model, &report, now).or(leaked.then(|| ModelOutcome::Failed {
        stage: "model",
        why: "the answer holds what lineworker reads or pushes this repository with".into(),
    }));
    concluded(&shown, config, report, verdict)
}
