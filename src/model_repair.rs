//! Repairing with a model, in a clean [`Workspace`], one of two cases
//! ([`crate::model_repair_decide::Case`]):
//!
//! - a conflict: merge the base into the pull request's branch, let the model resolve the
//!   conflicting files ([`ModelRunner`]), run the repository's fast check, and push one merge
//!   commit;
//! - red checks: check out the head (nothing is merged), give the model the end of the failed
//!   required checks' logs as data, run the fast check, and push one ordinary commit on top of
//!   the head.
//!
//! Either is pushed only if the fast check passes and the change keeps to the allowed paths.
//! The decision to try is [`crate::model_repair_decide::model_repair_decision`]; this module
//! does the attempt and writes its one result comment, marked `model-repair [case=red]
//! from=HEAD pushed=SHA|none` so that later runs count it, with the usage line of the run.
//!
//! The model never runs the fast check itself: a shell would run the pull request's code with
//! the model's credential in its environment. lineworker runs it afterwards, with the cleaned
//! environment the repository's commands always get.

use std::time::Duration;

use crate::act::{Write, Writer};
use crate::markers::marker;
use crate::model::Time;
use crate::model_prompt::{
    PromptInput, TOOLS, ThreadAnswer, Verdict, prompt, thread_answers, verdict,
};
use crate::model_repair_decide::{Case, Gate, ModelRepairConfig};
use crate::model_run::{ModelRun, ModelRunner};
use crate::model_threads::{left_open, resolve_threads};
use crate::model_usage::{
    LIMIT_BACKOFF, Limit, ModelReport, PRICES_UPDATED, estimate, limit_of, model_matches,
    usage_line,
};
use crate::notify::Notifier;
use crate::repair::{
    Report, Task, claim_before, last_lines, may_change, push_with_claim, ran_ok, release_after,
    scrub, short, shown,
};
use crate::workspace::{Remote, Workspace, Workspaces};

/// How an attempt ended.
#[derive(Clone, Debug, PartialEq)]
pub enum ModelOutcome {
    Pushed {
        commit: String,
    },
    /// Review threads only: the model changed nothing, and answered the threads it thinks are no
    /// problem.
    Answered,
    /// The model said it could not resolve the conflict: a person must.
    Unresolved {
        why: String,
    },
    /// The model's usage limit: nothing starts before `until`; `read` says whether the reset
    /// was read from the answer (else it is a fixed back-off).
    UsageLimit {
        until: Time,
        read: bool,
    },
    /// The credential was refused (see [`crate::model_usage::auth_failure`]): a problem of the
    /// configuration, so no record is written.
    Unauthenticated {
        why: String,
    },
    /// Nothing was pushed: `stage` failed with `why`.
    Failed {
        stage: &'static str,
        why: String,
    },
}

/// What an attempt did, for the comment and the report.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelAttempt {
    pub outcome: ModelOutcome,
    /// The conflicting files, then the files the change touched.
    pub files: Vec<String>,
    /// The fast check's result, when it ran: passed, and the end of its output.
    pub check: Option<(bool, String)>,
    /// What the model run reported, when it ran and reported.
    pub report: Option<ModelReport>,
    /// Review threads: what the model said about each, by its lines in the answer.
    pub answers: Vec<ThreadAnswer>,
}

/// The model config of `task`; the decision plans a model repair only with one.
fn model_of(task: &Task) -> Result<&ModelRepairConfig, String> {
    task.config
        .model
        .as_ref()
        .ok_or_else(|| "the repository has no model repair".to_string())
}

/// What a dry run says it would do: the model, its tools and limits, the size of the prompt
/// (never its text) and an estimate of the cost.
pub fn describe(task: &Task) -> String {
    let what = what(task);
    let Ok(m) = model_of(task) else {
        return format!("{what} (not configured)");
    };
    let template = prompt(&PromptInput {
        base: &task.base,
        branch: &task.branch,
        case: task.case,
        conflicts: &[],
        logs: &task.logs,
        threads: &task.threads,
        diff: "",
        max_diff_bytes: m.max_diff_bytes,
        fast_check: &task.config.fast_check,
        deny: &m.deny_paths,
    })
    .len();
    let cost = match estimate(&m.model, m.max_turns) {
        Some((low, high)) => format!(
            "estimate ${low:.2}–${high:.2} at list price (prices of {PRICES_UPDATED}; \
             assumes every turn reads 40k tokens, cached or not, and writes 2k)"
        ),
        None => format!(
            "no price estimate for {:?}; budget {} turns",
            m.model, m.max_turns
        ),
    };
    let (data, commit) = match task.case {
        Case::Conflict => ("the conflict diff".to_string(), "one merge commit"),
        Case::RedChecks => (
            format!("the end of the logs of {}", checks(task)),
            "one commit on the head",
        ),
        Case::Threads => (
            "the text of the review threads".to_string(),
            "one commit on the head if the model changed anything, then reply to and resolve \
             the threads it addressed",
        ),
    };
    format!(
        "{what}: claude -p with {model}, tools {tools}, at most {turns} turns and {secs} s, a \
         prompt of about {template} bytes plus at most {diff} bytes of {data}; then the fast \
         check `{check}`, and only if it passes and every changed path is allowed: claim the \
         branch, push {commit} and comment ({cost}){runner}",
        runner = crate::repair_job::describe(&task.config.runner),
        model = m.model,
        tools = TOOLS.join(", "),
        turns = m.max_turns,
        secs = m.timeout_secs,
        diff = m.max_diff_bytes,
        check = shown(&task.config.fast_check),
    )
}

/// What the repair of `task` is, for people.
fn what(task: &Task) -> &'static str {
    task.case.repair_label()
}

/// The failed checks of `task`, quoted.
fn checks(task: &Task) -> String {
    // A check's name comes from the pull request's workflow: it cannot break out of its quote.
    let names: Vec<String> = task
        .logs
        .iter()
        .map(|l| format!("`{}`", l.check.replace('`', "'")))
        .collect();
    if names.is_empty() {
        "the failed checks".into()
    } else {
        names.join(", ")
    }
}

fn failed(stage: &'static str, why: impl Into<String>) -> ModelOutcome {
    ModelOutcome::Failed {
        stage,
        why: why.into(),
    }
}

/// Up to the model run, in the clean workspace. A conflict: checkout, merge, the diff, the
/// conflicting files staged as they are and sealed. Red checks: the head checked out and
/// sealed, nothing merged. The conflicting files (none for red checks), the diff and the seal.
fn prepare(
    ws: &mut dyn Workspace,
    remote: &Remote,
    task: &Task,
) -> Result<(Vec<String>, String, crate::workspace::Seal), ModelOutcome> {
    ws.checkout(remote, &task.branch, &task.head, &task.base)
        .map_err(|e| failed("checkout", e))?;
    if task.case != Case::Conflict {
        let seal = ws.seal().map_err(|e| failed("checkout", e))?;
        return Ok((vec![], String::new(), seal));
    }
    let conflicts = ws.merge(&task.base).map_err(|e| failed("merge", e))?;
    if conflicts.is_empty() {
        return Err(failed(
            "merge",
            format!(
                "{} merges into the branch without a conflict here",
                task.base
            ),
        ));
    }
    let diff = ws.conflict_diff().map_err(|e| failed("merge", e))?;
    // The conflicting files go into the index as they are (markers and all), so the merge can
    // be sealed; the model's change is then whatever differs from that.
    ws.stage(&conflicts).map_err(|e| failed("merge", e))?;
    let seal = ws.seal().map_err(|e| failed("merge", e))?;
    Ok((conflicts, diff, seal))
}

/// Attempts the repair of `task` with a model and writes its result comment. A usage limit
/// is noted in `gate`. `Err` only when the result comment could not be written.
#[allow(clippy::too_many_arguments)]
pub fn run(
    workspaces: &dyn Workspaces,
    runner: &dyn ModelRunner,
    writer: &dyn Writer,
    notifier: Option<&dyn Notifier>,
    remote: &Remote,
    task: &Task,
    agent: &str,
    now: Time,
    gate: &Gate,
) -> Result<Report, String> {
    // A run of this pass may have hit the usage limit after this one was planned.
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
    if let Some(left_out) = crate::model_share::hold(runner, task.config.model.as_ref()) {
        return Ok(left_out);
    }
    let held = match claim_before(writer, notifier, task, agent, now) {
        Ok(held) => held,
        Err(why) => {
            return Ok(Report {
                pushed: None,
                line: format!(
                    "left out the repair with a model: the claim was refused ({}); nothing was \
                     changed",
                    scrub(&last_lines(&why, 1))
                ),
                spent: false,
                record: None,
            });
        }
    };
    let mut unreleased = None;
    let a = attempt(
        workspaces,
        runner,
        writer,
        notifier,
        remote,
        task,
        agent,
        now,
        &mut unreleased,
    );
    let outcome = crate::repair_log::said(&a.outcome);
    release_after(writer, notifier, held, &outcome, now, &mut unreleased);
    record(writer, task, gate, &a, unreleased)
}

/// Whether attempt `a` ran the model: not when it failed fetching, checking out or merging and
/// no model reported (in a Job, lineworker checks out again after the model ran).
pub(crate) fn spent(a: &ModelAttempt) -> bool {
    !(a.report.is_none()
        && matches!(
            a.outcome,
            ModelOutcome::Failed {
                stage: "fetch" | "checkout" | "merge",
                ..
            }
        ))
}

/// Notes a usage limit in `gate`, counts the run, and writes the result comment of `a` and makes
/// its report line (a refused credential is a configuration problem instead, with no comment);
/// `unreleased` is a claim whose release failed. Shared with a repair in a Job
/// ([`crate::repair_job_run`]).
pub(crate) fn record(
    writer: &dyn Writer,
    task: &Task,
    gate: &Gate,
    a: &ModelAttempt,
    unreleased: Option<String>,
) -> Result<Report, String> {
    if let ModelOutcome::UsageLimit { until, .. } = &a.outcome {
        gate.note(*until);
    }
    crate::metrics::model_run("repair", outcome_label(&a.outcome), a.report.as_ref());
    // Not the pull request's problem: no record, so no attempt is spent and no person is asked.
    if let ModelOutcome::Unauthenticated { why } = &a.outcome {
        return Err(crate::act::config_problem(&format!(
            "the model cannot run: {why}"
        )));
    }
    writer.write(
        &task.repo,
        &Write::Comment {
            number: task.number,
            body: comment(task, a),
        },
    )?;
    let pushed = match &a.outcome {
        ModelOutcome::Pushed { commit } => Some(commit.clone()),
        _ => None,
    };
    let what = what(task);
    let resolved = resolve_threads(writer, task, a);
    let line = match &a.outcome {
        ModelOutcome::Pushed { commit } => format!(
            "did {what}: pushed {} ({}){resolved}",
            short(commit),
            a.files.join(", ")
        ),
        ModelOutcome::Answered => format!("did {what}: nothing was pushed{resolved}"),
        ModelOutcome::Unresolved { .. } => {
            format!("tried to {what}: the model could not do it; nothing was pushed")
        }
        ModelOutcome::UsageLimit { until, .. } => format!(
            "tried to {what}: the model's usage limit holds model runs until {}; nothing was \
             pushed",
            crate::time::utc(*until)
        ),
        ModelOutcome::Failed { stage, why } => format!(
            "tried to {what}: the {stage} failed ({}); nothing was pushed",
            scrub(&last_lines(why, 1))
        ),
        // Returned as a configuration problem before this line is made.
        ModelOutcome::Unauthenticated { why } => format!(
            "tried to {what}: the model's credential was refused ({}); nothing was pushed",
            scrub(why)
        ),
    };
    let line = match unreleased {
        Some(e) => format!("{line}; releasing the claim failed: {e}"),
        None => line,
    };
    Ok(Report {
        pushed,
        line,
        spent: spent(a),
        record: Some(crate::repair_log::record_of(task, a)),
    })
}

/// The `outcome` label of the metrics.
fn outcome_label(o: &ModelOutcome) -> &'static str {
    match o {
        ModelOutcome::Pushed { .. } => "pushed",
        ModelOutcome::Answered => "answered",
        ModelOutcome::Unresolved { .. } => "unresolved",
        ModelOutcome::UsageLimit { .. } => "usage_limit",
        ModelOutcome::Unauthenticated { .. } => "unauthenticated",
        ModelOutcome::Failed {
            stage: "superseded",
            ..
        } => "superseded",
        ModelOutcome::Failed { .. } => "failed",
    }
}

#[allow(clippy::too_many_arguments)]
fn attempt(
    workspaces: &dyn Workspaces,
    runner: &dyn ModelRunner,
    writer: &dyn Writer,
    notifier: Option<&dyn Notifier>,
    remote: &Remote,
    task: &Task,
    agent: &str,
    now: Time,
    unreleased: &mut Option<String>,
) -> ModelAttempt {
    let mut a = ModelAttempt {
        outcome: failed("checkout", "not started"),
        files: vec![],
        check: None,
        report: None,
        answers: vec![],
    };
    let m = match model_of(task) {
        Ok(m) => m,
        Err(e) => {
            a.outcome = failed("checkout", e);
            return a;
        }
    };
    if !may_change(task) {
        a.outcome = failed("checkout", "the branch may not be changed");
        return a;
    }
    let mut ws = match workspaces.open() {
        Ok(ws) => ws,
        Err(e) => {
            a.outcome = failed("checkout", e);
            return a;
        }
    };
    let (conflicts, diff, seal) = match prepare(ws.as_mut(), remote, task) {
        Ok(p) => p,
        Err(o) => {
            a.outcome = o;
            return a;
        }
    };
    a.files = conflicts.clone();
    let Some(dir) = ws.path() else {
        a.outcome = failed("model", "the workspace has no directory to run a model in");
        return a;
    };
    let prompt = prompt(&PromptInput {
        base: &task.base,
        branch: &task.branch,
        case: task.case,
        conflicts: &conflicts,
        logs: &task.logs,
        threads: &task.threads,
        diff: &diff,
        max_diff_bytes: m.max_diff_bytes,
        fast_check: &task.config.fast_check,
        deny: &m.deny_paths,
    });
    let ran = runner.run(&ModelRun {
        dir: &dir,
        prompt: &prompt,
        model: &m.model,
        tools: TOOLS,
        max_turns: m.max_turns,
        timeout: Duration::from_secs(m.timeout_secs),
    });
    let report = match ran {
        Ok(r) => r,
        Err(e) => {
            a.outcome = failed("model", e);
            return a;
        }
    };
    a.report = Some(report.clone());
    if let Some(o) = judge_scanned(runner.scan(&dir), &m.model, &report, now) {
        a.outcome = o;
        return a;
    }
    if task.case == Case::Threads {
        a.answers = thread_answers(&report.result, task.threads.len());
        // Nothing changed: only answers that need no change can count, and nothing needs the
        // fast check or a push.
        match ws.changes(&seal) {
            Ok(c) if c.is_empty() => {
                a.outcome = ModelOutcome::Answered;
                return a;
            }
            Ok(_) => {}
            Err(e) => {
                a.outcome = failed("fast check", e);
                return a;
            }
        }
    }
    // The repository's command runs the pull request's code: with the cleaned environment,
    // never the model's credential.
    let timeout = Duration::from_secs(task.config.timeout_secs);
    let check = match ws.run(&task.config.fast_check, timeout) {
        Ok(c) => c,
        Err(e) => {
            a.outcome = failed("fast check", e);
            return a;
        }
    };
    if let Err(why) = ran_ok(&check) {
        a.check = Some((false, last_lines(&check.output, 50)));
        a.outcome = failed("fast check", why);
        return a;
    }
    a.check = Some((true, String::new()));
    let changed = match ws.changes(&seal) {
        Ok(c) => c,
        Err(e) => {
            a.outcome = failed("fast check", e);
            return a;
        }
    };
    let refused = m.refused(&changed);
    if !refused.is_empty() {
        a.outcome = failed(
            "paths",
            format!(
                "the change touches paths it may not: {}",
                refused.join(", ")
            ),
        );
        return a;
    }
    // Fails closed: a symlink can point a harmless path at a denied one, a gitlink swaps code
    // the path policy cannot see.
    let mut touched = conflicts.clone();
    touched.extend(changed.iter().filter(|p| !conflicts.contains(p)).cloned());
    match ws.special_paths(&touched) {
        Ok(odd) if odd.is_empty() => {}
        Ok(odd) => {
            a.outcome = failed(
                "paths",
                format!(
                    "the change holds a symlink or a submodule: {}",
                    odd.join(", ")
                ),
            );
            return a;
        }
        Err(e) => {
            a.outcome = failed("paths", e);
            return a;
        }
    }
    if task.case == Case::RedChecks && changed.is_empty() {
        a.outcome = failed("paths", "the model changed nothing");
        return a;
    }
    // Only a conflict leaves markers to check.
    let left = if conflicts.is_empty() {
        Ok(vec![])
    } else {
        ws.conflict_markers(&conflicts)
    };
    match left {
        Ok(left) if left.is_empty() => {}
        Ok(left) => {
            a.outcome = failed(
                "paths",
                format!("conflict markers are left in {}", left.join(", ")),
            );
            return a;
        }
        Err(e) => {
            a.outcome = failed("paths", e);
            return a;
        }
    }
    if let Err(e) = ws.stage(&changed) {
        a.outcome = failed("commit", e);
        return a;
    }
    let mut files = conflicts;
    files.extend(changed);
    files.sort();
    files.dedup();
    a.files = files;
    let message = commit_message(task, &report.model, &a.files);
    a.outcome = match push_with_claim(
        ws.as_mut(),
        writer,
        notifier,
        task,
        agent,
        now,
        &message,
        unreleased,
    ) {
        Ok(commit) => ModelOutcome::Pushed { commit },
        Err((stage, why)) => failed(stage, why),
    };
    a
}

/// The message of the commit of a repair with `model` that changed `files`. Shared with a repair
/// in a Job.
pub(crate) fn commit_message(task: &Task, model: &str, files: &[String]) -> String {
    let (check, files) = (shown(&task.config.fast_check), files.join(", "));
    match task.case {
        Case::Conflict => format!(
            "Merge branch '{base}' into {branch}\n\nlineworker resolved the conflicts with a \
             model ({model}); `{check}` passed.\n\nFiles: {files}",
            base = task.base,
            branch = task.branch,
        ),
        Case::RedChecks => format!(
            "Fix the failed checks of {branch}\n\nlineworker fixed what {checks} reported \
             with a model ({model}); `{check}` passed.\n\nFiles: {files}",
            branch = task.branch,
            checks = checks(task).replace('`', ""),
        ),
        Case::Threads => format!(
            "Address the review comments of {branch}\n\nlineworker fixed what the review bot's \
             threads asked with a model ({model}); `{check}` passed.\n\nFiles: {files}",
            branch = task.branch,
        ),
    }
}

/// [`judge`] after searching the working copy for the model's credential (`scan`, see
/// [`crate::model_run::ModelRunner::scan`]): a file that holds it ends the attempt as unresolved
/// whatever the model answered, a search that fails ends it as failed. Shared with the model
/// stage of a Job.
pub(crate) fn judge_scanned(
    scan: Result<Option<String>, String>,
    model: &str,
    report: &ModelReport,
    now: Time,
) -> Option<ModelOutcome> {
    match scan {
        Ok(None) => judge(model, report, now),
        Ok(Some(file)) => Some(ModelOutcome::Unresolved {
            // Said without the words a comment drops as a possible secret.
            why: format!("the model wrote what it signs in with into the working copy ({file})"),
        }),
        Err(e) => Some(failed(
            "model",
            format!("the working copy cannot be searched for what the model signs in with: {e}"),
        )),
    }
}

/// What the report of a model run means for the attempt: `None` when the run reports that the
/// configured model resolved it, so the attempt goes on; else how it ends (a usage limit, a
/// refused credential, an error, another model, or the model's own `UNRESOLVED`). Shared with
/// the model stage of a Job ([`crate::repair_stage`]).
pub(crate) fn judge(model: &str, report: &ModelReport, now: Time) -> Option<ModelOutcome> {
    if let Some(limit) = limit_of(report) {
        return Some(match limit {
            Limit::Until(t) => ModelOutcome::UsageLimit {
                until: t.max(now),
                read: true,
            },
            Limit::Unknown => ModelOutcome::UsageLimit {
                until: now + LIMIT_BACKOFF,
                read: false,
            },
        });
    }
    if crate::model_usage::auth_failure(report) {
        return Some(ModelOutcome::Unauthenticated {
            why: last_lines(report.result.trim(), 1),
        });
    }
    if report.is_error {
        // Claude Code marks some failures (a failed login) with the subtype "success": the
        // answer is what says what went wrong.
        let answer = last_lines(report.result.trim(), 1);
        let why = match (report.subtype.as_str(), answer.is_empty()) {
            ("" | "success", true) => "the run ended in an error".to_string(),
            ("" | "success", false) => format!("the run ended in an error: {answer}"),
            (sub, true) => format!("the run ended with {sub}"),
            (sub, false) => format!("the run ended with {sub}: {answer}"),
        };
        return Some(failed("model", why));
    }
    if !model_matches(model, &report.model) {
        return Some(failed(
            "model",
            format!(
                "the run used {:?}, not the configured {model:?}",
                report.model
            ),
        ));
    }
    match verdict(&report.result) {
        Verdict::Resolved => None,
        Verdict::Unresolved(why) => Some(ModelOutcome::Unresolved { why }),
        Verdict::Silent => Some(failed("model", "the model did not say it was done")),
    }
}

/// The one result comment of an attempt.
pub fn comment(task: &Task, a: &ModelAttempt) -> String {
    let until;
    // A conflict's marker has no case, as before red checks were built.
    let mut fields = match task.case {
        Case::Conflict => vec![],
        Case::RedChecks => vec![("case", "red")],
        Case::Threads => vec![("case", "threads")],
    };
    fields.push(("from", task.head.as_str()));
    match &a.outcome {
        ModelOutcome::Pushed { commit } => fields.push(("pushed", commit.as_str())),
        ModelOutcome::Unresolved { .. } => {
            fields.extend([("pushed", "none"), ("why", "unresolved")]);
        }
        ModelOutcome::UsageLimit { until: t, .. } => {
            until = t.to_string();
            fields.extend([
                ("pushed", "none"),
                ("why", "usage-limit"),
                ("until", &until),
            ]);
        }
        ModelOutcome::Answered
        | ModelOutcome::Failed { .. }
        | ModelOutcome::Unauthenticated { .. } => fields.push(("pushed", "none")),
    }
    let files = if a.files.is_empty() {
        "none".to_string()
    } else {
        a.files
            .iter()
            .map(|f| format!("`{f}`"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let check = shown(&task.config.fast_check);
    let subject = match task.case {
        Case::Conflict => "the conflict".to_string(),
        Case::RedChecks => format!("the failed checks {}", checks(task)),
        Case::Threads => "the review threads".to_string(),
    };
    let mut what = match &a.outcome {
        ModelOutcome::Pushed { commit } if task.case == Case::Threads => format!(
            "**lineworker** answered {subject} with a model: it changed {files}, and one commit \
             ({}) was pushed on top of this branch's head after the fast check `{check}` passed.",
            short(commit)
        ),
        ModelOutcome::Answered => format!(
            "**lineworker** asked a model about {subject}: it changed nothing, so nothing was \
             pushed."
        ),
        ModelOutcome::Pushed { commit } if task.case == Case::RedChecks => format!(
            "**lineworker** repaired {subject} with a model: the model changed {files}, and one \
             commit ({}) was pushed on top of this branch's head after the fast check `{check}` \
             passed.",
            short(commit)
        ),
        ModelOutcome::Pushed { commit } => format!(
            "**lineworker** repaired the conflict with a model: it merged `{}` into this branch, \
             the model resolved {files}, and one merge commit ({}) was pushed after the fast \
             check `{check}` passed.",
            task.base,
            short(commit)
        ),
        ModelOutcome::Unresolved { why } if task.case == Case::RedChecks => format!(
            "**lineworker** asked a model to fix {subject}, and it could not: {}. Nothing was \
             pushed; this needs a person.",
            scrub(&last_lines(why, 1))
        ),
        ModelOutcome::Unresolved { why } => format!(
            "**lineworker** asked a model to resolve the conflict in {files}, and it could not: \
             {}. Nothing was pushed; this needs a person.",
            scrub(&last_lines(why, 1))
        ),
        ModelOutcome::UsageLimit { until, read } => format!(
            "**lineworker** did not repair {subject}: the model's usage limit was reached. No \
             model run starts before {}{}. Nothing was pushed.",
            crate::time::utc(*until),
            if *read {
                ""
            } else {
                " (the reset time could not be read, so lineworker waits a fixed hour)"
            }
        ),
        ModelOutcome::Failed { stage, why } => format!(
            "**lineworker** tried to repair {subject} with a model (files: {files}; fast check \
             `{check}`), and the {stage} failed: {}. Nothing was pushed.",
            scrub(&last_lines(why, 1))
        ),
        ModelOutcome::Unauthenticated { why } => format!(
            "**lineworker** could not run the model: its credential was refused ({}). Nothing \
             was pushed.",
            scrub(why)
        ),
    };
    let left = left_open(task, a);
    if !left.is_empty() && task.case == Case::Threads {
        what.push_str("\n\nLeft open for a person:");
        for t in left {
            let at = t.line.map_or(t.path.clone(), |l| format!("{}:{l}", t.path));
            what.push_str(&format!(
                "\n- `{}`: {}",
                at.replace('`', "'"),
                scrub(&last_lines(&t.text, 3)).replace('\n', " ")
            ));
        }
    }
    if let Some((false, out)) = &a.check {
        let shown = scrub(out);
        if !shown.trim().is_empty() {
            what.push_str(&format!(
                "\n\nThe end of the fast check's output (lines that may hold a secret are left \
                 out):\n\n```\n{}\n```",
                shown.replace("```", "'''")
            ));
        }
    }
    if let Some(r) = &a.report {
        what.push_str(&format!("\n\n{}", usage_line(r)));
    }
    format!("{}\n{what}", marker("model-repair", &fields))
}

#[cfg(test)]
#[path = "model_repair_test.rs"]
mod tests;
