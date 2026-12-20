//! Repairing a conflict without a model: merge the base into the pull request's branch in a
//! clean [`Workspace`], take the base's side of conflicts that are all in files the repository
//! regenerates, regenerate them with the configured command, run the configured fast check, and
//! push one merge commit only if it passes. The decision to try is
//! [`crate::repair_decide::repair_decision`]; this module does the attempt and writes its one
//! result comment, marked `repair from=HEAD pushed=SHA|none` so that later runs count it.
//!
//! The branch is claimed ([`crate::claim`]) only right before the push and released after it,
//! so an attempt that fails its check writes no claim. Nothing here force-pushes, amends or
//! rebases: the only commit is a merge on top of the head that was decided on.

use std::time::Duration;

use crate::act::{Write, Writer};
use crate::claim::{Held, Target, claim, release};
use crate::markers::marker;
use crate::model::Time;
use crate::notify::Notifier;
use crate::repair_decide::{RepairConfig, safe_branch};
use crate::workspace::{Ran, Remote, Workspace, Workspaces};

/// How many lines of a failed check's output a comment shows, at most, and how long each.
const SHOWN_LINES: usize = 10;
const SHOWN_WIDTH: usize = 200;

/// One repair to attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    /// `owner/name`.
    pub repo: String,
    pub number: u64,
    /// The head the repair was decided for; the branch must still be there.
    pub head: String,
    pub branch: String,
    /// The branch the pull request merges into, which is merged into `branch`.
    pub base: String,
    /// The repository's default branch as the plan read it; read again before the push.
    pub default_branch: String,
    /// The notifier's project, for the claim; `None` without one.
    pub project: Option<String>,
    pub config: RepairConfig,
    /// What a model repairs; a repair without a model is always of a conflict.
    pub case: crate::model_repair_decide::Case,
    /// With [`crate::model_repair_decide::Case::RedChecks`]: the failed checks' logs.
    pub logs: Vec<crate::model_repair_decide::FailedLog>,
    /// With [`crate::model_repair_decide::Case::Threads`]: the unresolved threads.
    pub threads: Vec<crate::model_repair_decide::ThreadTask>,
    /// The branch is claimed before the repair starts and released after it (a model repair
    /// under `repair_coordination`), not only around the push.
    pub claim_first: bool,
    /// This repair starts at the default branch and creates a proposal pull request.
    pub proposal: bool,
}

/// How an attempt ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// One merge commit was pushed.
    Pushed { commit: String },
    /// A conflict is outside the regenerable files: no retry on this head can help.
    Unfit { files: Vec<String> },
    /// Nothing was pushed: `stage` failed with `why`.
    Failed { stage: &'static str, why: String },
}

/// What an attempt did, for the comment and the report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempt {
    pub outcome: Outcome,
    /// The conflicting files resolved from the base and the files regeneration changed.
    pub files: Vec<String>,
    /// The fast check's result, when it ran: passed, and the end of its output.
    pub check: Option<(bool, String)>,
}

/// What [`run`] reports.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub pushed: Option<String>,
    /// One line for the report: `did …` or `tried … and …`.
    pub line: String,
    /// Whether a model ran (a failure before it spent nothing): it counts against
    /// `[model] repairs_per_day`. Never for a repair without a model.
    pub spent: bool,
    /// A model repair's attempt, for the repair log and the metrics: `None` without a model
    /// or when it was left out.
    pub record: Option<crate::repair_log::RepairRecord>,
}

/// `argv` as a reader would type it.
pub fn shown(argv: &[String]) -> String {
    argv.iter()
        .map(|a| {
            if a.is_empty() || a.contains(|c: char| c.is_whitespace() || "'\"$`\\".contains(c)) {
                format!("{a:?}")
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// What a dry run says it would do.
pub fn describe(task: &Task) -> String {
    let c = &task.config;
    format!(
        "repair the conflict without a model: fetch {branch} and {base} into a clean directory, \
         merge {base} into {branch}, and only if every conflict is in {globs}: take {base}'s \
         side, run `{regen}`, run the fast check `{check}` (each at most {secs} s), then claim \
         the branch, push one merge commit and comment{runner}",
        runner = crate::repair_job::describe(&c.runner),
        branch = task.branch,
        base = task.base,
        globs = c
            .regenerable
            .iter()
            .map(|g| format!("{g:?}"))
            .collect::<Vec<_>>()
            .join(", "),
        regen = shown(&c.regenerate),
        check = shown(&c.fast_check),
        secs = c.timeout_secs,
    )
}

/// The conflicting files that are not regenerable.
pub fn unfit(conflicts: &[String], config: &RepairConfig) -> Vec<String> {
    conflicts
        .iter()
        .filter(|f| !config.regenerable(f))
        .cloned()
        .collect()
}

pub(crate) fn ran_ok(ran: &Ran) -> Result<(), String> {
    match (ran.ok, ran.timed_out, ran.code) {
        (true, _, _) => Ok(()),
        (_, true, _) => Err("it timed out".into()),
        (_, _, Some(code)) => Err(format!("it exited with status {code}")),
        _ => Err("it was killed by a signal".into()),
    }
}

/// Whether a line of output may hold a secret: a token's prefix, an authorization header, a
/// key, or a long run of characters a token is made of.
pub(crate) fn sensitive(line: &str) -> bool {
    const MARKS: &[&str] = &[
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "bearer",
        "authorization",
        "-----begin",
        "private key",
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "credential",
        "x-access-token",
        "***",
    ];
    let lower = line.to_lowercase();
    if MARKS.iter().any(|m| lower.contains(m)) {
        return true;
    }
    let mut run = 0;
    for c in line.chars() {
        if c.is_ascii_alphanumeric() || "+/=_-".contains(c) {
            run += 1;
            if run >= 32 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

/// The end of a command's output that a public comment may show: lines that may hold a secret
/// are dropped, at most [`SHOWN_LINES`] lines of at most [`SHOWN_WIDTH`] characters.
pub fn scrub(text: &str) -> String {
    let kept: Vec<String> = text
        .lines()
        .filter(|l| !sensitive(l))
        .map(|l| l.chars().take(SHOWN_WIDTH).collect())
        .collect();
    kept[kept.len().saturating_sub(SHOWN_LINES)..].join("\n")
}

/// The last `n` lines of `text`.
pub(crate) fn last_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// The attempt up to the commit, in `ws`: checkout, merge, resolve, regenerate, check. `Ok`
/// with the files changed when the commit may be pushed; else the attempt as it ended.
fn prepare(ws: &mut dyn Workspace, remote: &Remote, task: &Task) -> Result<Vec<String>, Attempt> {
    let c = &task.config;
    let timeout = Duration::from_secs(c.timeout_secs);
    let fail = |stage, why: String, files: &[String], check| Attempt {
        outcome: Outcome::Failed { stage, why },
        files: files.to_vec(),
        check,
    };
    ws.checkout(remote, &task.branch, &task.head, &task.base)
        .map_err(|e| fail("checkout", e, &[], None))?;
    let conflicts = ws
        .merge(&task.base)
        .map_err(|e| fail("merge", e, &[], None))?;
    if conflicts.is_empty() {
        return Err(fail(
            "merge",
            format!(
                "{} merges into the branch without a conflict here",
                task.base
            ),
            &[],
            None,
        ));
    }
    let outside = unfit(&conflicts, c);
    if !outside.is_empty() {
        return Err(Attempt {
            outcome: Outcome::Unfit { files: outside },
            files: conflicts,
            check: None,
        });
    }
    ws.take_theirs(&conflicts)
        .map_err(|e| fail("resolve", e, &conflicts, None))?;
    let seal = ws
        .seal()
        .map_err(|e| fail("resolve", e, &conflicts, None))?;
    // The repository's commands run the pull request's code: what they leave is checked
    // afterwards, all of it, and only regenerable files are taken.
    ws.run(&c.regenerate, timeout)
        .and_then(|r| ran_ok(&r))
        .map_err(|e| fail("regenerate", e, &conflicts, None))?;
    let check = ws
        .run(&c.fast_check, timeout)
        .map_err(|e| fail("fast check", e, &conflicts, None))?;
    if let Err(why) = ran_ok(&check) {
        let tail = last_lines(&check.output, 50);
        return Err(fail("fast check", why, &conflicts, Some((false, tail))));
    }
    let changed = ws
        .changes(&seal)
        .map_err(|e| fail("fast check", e, &conflicts, None))?;
    let outside = unfit(&changed, c);
    if !outside.is_empty() {
        return Err(Attempt {
            outcome: Outcome::Unfit { files: outside },
            files: conflicts,
            check: Some((true, String::new())),
        });
    }
    ws.stage(&changed)
        .map_err(|e| fail("commit", e, &conflicts, None))?;
    let mut files = conflicts;
    files.extend(changed);
    files.sort();
    files.dedup();
    Ok(files)
}

/// The message of the merge commit.
pub fn commit_message(task: &Task, files: &[String]) -> String {
    format!(
        "Merge branch '{base}' into {branch}\n\nlineworker took {base}'s side of the conflicting \
         files and regenerated them with `{regen}`; `{check}` passed.\n\nFiles: {files}",
        base = task.base,
        branch = task.branch,
        regen = shown(&task.config.regenerate),
        check = shown(&task.config.fast_check),
        files = files.join(", "),
    )
}

/// Attempts the repair of `task` and writes its result comment. `agent` is who claims the
/// branch (`lineworker@<host>`). `Err` only when the result comment could not be written.
pub fn run(
    workspaces: &dyn Workspaces,
    writer: &dyn Writer,
    notifier: Option<&dyn Notifier>,
    remote: &Remote,
    task: &Task,
    agent: &str,
    now: Time,
) -> Result<Report, String> {
    let mut unreleased = None;
    let attempt = attempt(
        workspaces,
        writer,
        notifier,
        remote,
        task,
        agent,
        now,
        &mut unreleased,
    );
    record(writer, task, &attempt, unreleased)
}

/// Writes the result comment of `attempt` and makes its report line; `unreleased` is a claim
/// whose release failed. Shared with a repair in a Job ([`crate::repair_job_run`]).
pub(crate) fn record(
    writer: &dyn Writer,
    task: &Task,
    attempt: &Attempt,
    unreleased: Option<String>,
) -> Result<Report, String> {
    let pushed = match &attempt.outcome {
        Outcome::Pushed { commit } => Some(commit.clone()),
        _ => None,
    };
    let body = comment(task, attempt);
    writer.write(
        &task.repo,
        &Write::Comment {
            number: task.number,
            body,
        },
    )?;
    let line = match &attempt.outcome {
        Outcome::Pushed { commit } => format!(
            "did repair the conflict: pushed {} ({})",
            short(commit),
            attempt.files.join(", ")
        ),
        Outcome::Unfit { files } => format!(
            "tried to repair the conflict: {} is not regenerable; nothing was pushed",
            files.join(", ")
        ),
        Outcome::Failed { stage, why } => format!(
            "tried to repair the conflict: the {stage} failed ({}); nothing was pushed",
            scrub(&last_lines(why, 1))
        ),
    };
    let line = match unreleased {
        Some(e) => format!("{line}; releasing the claim failed: {e}"),
        None => line,
    };
    Ok(Report {
        pushed,
        line,
        spent: false,
        record: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn attempt(
    workspaces: &dyn Workspaces,
    writer: &dyn Writer,
    notifier: Option<&dyn Notifier>,
    remote: &Remote,
    task: &Task,
    agent: &str,
    now: Time,
    unreleased: &mut Option<String>,
) -> Attempt {
    // The decision refuses these; checked again where the push happens.
    if !may_change(task) {
        return Attempt {
            outcome: Outcome::Failed {
                stage: "checkout",
                why: "the branch may not be changed".into(),
            },
            files: vec![],
            check: None,
        };
    }
    let mut ws = match workspaces.open() {
        Ok(ws) => ws,
        Err(why) => {
            return Attempt {
                outcome: Outcome::Failed {
                    stage: "checkout",
                    why,
                },
                files: vec![],
                check: None,
            };
        }
    };
    let files = match prepare(ws.as_mut(), remote, task) {
        Ok(files) => files,
        Err(attempt) => return attempt,
    };
    let passed = Some((true, String::new()));
    let message = commit_message(task, &files);
    match push_with_claim(
        ws.as_mut(),
        writer,
        notifier,
        task,
        agent,
        now,
        &message,
        unreleased,
    ) {
        Ok(commit) => Attempt {
            outcome: Outcome::Pushed { commit },
            files,
            check: passed,
        },
        Err((stage, why)) => Attempt {
            outcome: Outcome::Failed { stage, why },
            files,
            check: passed,
        },
    }
}

/// Whether the decision's rules still let lineworker change `task`'s branch: not the base,
/// not the default branch, names git cannot misread. Checked again where the push happens.
pub(crate) fn may_change(task: &Task) -> bool {
    task.branch != task.base
        && !task.branch.eq_ignore_ascii_case(&task.default_branch)
        && safe_branch(&task.branch)
        && safe_branch(&task.base)
}

/// Commits what `ws` has staged with `message`, reads the default branch again, claims the
/// branch, pushes (never forced) and releases the claim. The commit pushed, or the stage that
/// failed and why. A release that fails is left in `unreleased`; the push stands either way.
#[allow(clippy::too_many_arguments)]
pub(crate) fn push_with_claim(
    ws: &mut dyn Workspace,
    writer: &dyn Writer,
    notifier: Option<&dyn Notifier>,
    task: &Task,
    agent: &str,
    now: Time,
    message: &str,
    unreleased: &mut Option<String>,
) -> Result<String, (&'static str, String)> {
    let commit = ws.commit(message).map_err(|why| ("commit", why))?;
    let target = target_of(task, agent);
    // The default branch may have changed since the plan read it: read it again, and push
    // nothing when it cannot be read (by any writer, so fail closed) or is this branch now.
    match writer.default_branch(&task.repo) {
        Some(Ok(d)) if d.eq_ignore_ascii_case(&task.branch) => {
            return Err((
                "claim",
                "the branch is the repository's default branch now".into(),
            ));
        }
        Some(Err(e)) => {
            return Err((
                "claim",
                format!("cannot read the default branch again: {e}"),
            ));
        }
        Some(Ok(_)) => {}
        None => {
            return Err((
                "claim",
                "this forge cannot read the default branch again".into(),
            ));
        }
    }
    // Only a notifier that holds branches registers a session for the claim. A repair that
    // claimed the branch before it started holds it already.
    let holder = notifier.filter(|n| n.can_hold());
    let held = if task.proposal || task.claim_first {
        None
    } else {
        Some(claim(writer, holder, target, now).map_err(|why| ("claim", why))?)
    };
    // Right before the push: a proposal starts from the default branch, otherwise from its PR.
    let unmoved = if task.proposal {
        match writer.branch_head(&task.repo, &task.default_branch) {
            Some(Ok(head)) if head == task.head => Ok(()),
            Some(Ok(_)) => Err(("superseded", "the default branch head moved".into())),
            Some(Err(e)) => Err((
                "superseded",
                format!("cannot read the default branch head: {e}"),
            )),
            None => Err((
                "superseded",
                "this forge cannot re-read the default branch head".into(),
            )),
        }
    } else {
        head_unmoved(writer, task)
    };
    let pushed = match unmoved {
        Ok(()) => ws.push(&task.branch).map_err(|why| ("push", why)),
        Err(e) => Err(e),
    };
    let outcome = match &pushed {
        Ok(()) => format!("pushed {}", short(&commit)),
        Err(("superseded", _)) => "the head moved; nothing was changed".to_string(),
        Err(_) => "the push failed; nothing was changed".to_string(),
    };
    if let Some(held) = held {
        *unreleased = release(writer, holder, held, &outcome, now).err();
    }
    pushed?;
    if task.proposal {
        writer
            .create_proposal(
                &task.repo,
                &task.branch,
                &task.default_branch,
                &format!("fix: repair red default branch at {}", short(&task.head)),
                &format!(
                    "Proposed repair for red default branch head `{}`.\n",
                    task.head
                ),
            )
            .map_err(|why| ("proposal", why))?;
    }
    Ok(commit)
}

/// Claims the branch before a repair that asks for it (`claim_first`) starts, so that nobody
/// else starts one on it; `Ok(None)` for a repair that claims around its push only. A refusal
/// means nothing may be changed.
pub(crate) fn claim_before(
    writer: &dyn Writer,
    notifier: Option<&dyn Notifier>,
    task: &Task,
    agent: &str,
    now: Time,
) -> Result<Option<Held>, String> {
    if !task.claim_first {
        return Ok(None);
    }
    let holder = notifier.filter(|n| n.can_hold());
    claim(writer, holder, target_of(task, agent), now).map(Some)
}

/// Releases a claim [`claim_before`] made, saying `outcome`; a release that fails is left in
/// `unreleased`.
pub(crate) fn release_after(
    writer: &dyn Writer,
    notifier: Option<&dyn Notifier>,
    held: Option<Held>,
    outcome: &str,
    now: Time,
    unreleased: &mut Option<String>,
) {
    if let Some(held) = held {
        let holder = notifier.filter(|n| n.can_hold());
        *unreleased = release(writer, holder, held, outcome, now).err();
    }
}

/// Whether the pull request still has the head `task` was decided for: `superseded` when it
/// moved (somebody pushed meanwhile; the repair's result is dropped), a failed read fails closed.
fn head_unmoved(writer: &dyn Writer, task: &Task) -> Result<(), (&'static str, String)> {
    match writer.pull_head(&task.repo, task.number) {
        Some(Ok(h)) if h != task.head => Err((
            "superseded",
            format!(
                "the pull request's head moved from {} to {} while the repair ran",
                short(&task.head),
                short(&h)
            ),
        )),
        Some(Err(e)) => Err((
            "claim",
            format!("cannot read the pull request's head again: {e}"),
        )),
        _ => Ok(()),
    }
}

/// The branch of `task` to claim.
pub(crate) fn target_of(task: &Task, agent: &str) -> Target {
    Target {
        repo: task.repo.clone(),
        number: task.number,
        branch: task.branch.clone(),
        agent: agent.to_string(),
        project: task.project.clone(),
    }
}

pub(crate) fn short(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

/// The one result comment of an attempt.
pub fn comment(task: &Task, a: &Attempt) -> String {
    let (pushed, why) = match &a.outcome {
        Outcome::Pushed { commit } => (commit.as_str(), None),
        Outcome::Unfit { .. } => ("none", Some("unfit")),
        Outcome::Failed { .. } => ("none", None),
    };
    let mut fields = vec![("from", task.head.as_str()), ("pushed", pushed)];
    if let Some(why) = why {
        fields.push(("why", why));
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
    let regen = shown(&task.config.regenerate);
    let check = shown(&task.config.fast_check);
    let what = match &a.outcome {
        Outcome::Pushed { commit } => format!(
            "**lineworker** repaired the conflict without a model: it merged `{}` into this \
             branch, took `{}`'s side of {files}, regenerated with `{regen}`, and pushed one merge \
             commit ({}) after the fast check `{check}` passed.",
            task.base,
            task.base,
            short(commit)
        ),
        Outcome::Unfit { files: outside } => format!(
            "**lineworker** did not repair the conflict: {} {} not in the files this repository \
             regenerates (a conflict, or a change the repository's commands left), so it needs a \
             person or a model. Nothing was pushed.",
            outside
                .iter()
                .map(|f| format!("`{f}`"))
                .collect::<Vec<_>>()
                .join(", "),
            if outside.len() == 1 { "is" } else { "are" }
        ),
        Outcome::Failed { stage, why } => {
            let mut s = format!(
                "**lineworker** tried to repair the conflict without a model (files: {files}; \
                 regeneration `{regen}`, fast check `{check}`), and the {stage} failed: {}. \
                 Nothing was pushed.",
                scrub(&last_lines(why, 1))
            );
            let shown = match &a.check {
                Some((false, out)) => scrub(out),
                _ => String::new(),
            };
            if !shown.trim().is_empty() {
                s.push_str(&format!(
                    "\n\nThe end of the fast check's output (lines that may hold a secret \
                     are left out):\n\n```\n{}\n```",
                    shown.replace("```", "'''")
                ));
            }
            s
        }
    };
    format!("{}\n{what}", marker("repair", &fields))
}

/// `lineworker@<host>`, the agent of a claim.
pub fn agent() -> String {
    let host = std::env::var("HOSTNAME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .unwrap_or_else(|| "local".into());
    format!("lineworker@{host}")
}

#[cfg(test)]
#[path = "repair_test.rs"]
mod tests;
