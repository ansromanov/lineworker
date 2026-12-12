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
use crate::claim::{Target, claim, release};
use crate::markers::marker;
use crate::model::Time;
use crate::notify::Notifier;
use crate::repair_decide::{RepairConfig, safe_branch};
use crate::workspace::{Ran, Remote, Workspace, Workspaces};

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
    /// The notifier's project, for the claim; `None` without one.
    pub project: Option<String>,
    pub config: RepairConfig,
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub pushed: Option<String>,
    /// One line for the report: `did …` or `tried … and …`.
    pub line: String,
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
         the branch, push one merge commit and comment",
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

fn ran_ok(ran: &Ran) -> Result<(), String> {
    if ran.ok {
        Ok(())
    } else if ran.timed_out {
        Err("it timed out".into())
    } else {
        Err(format!("it failed: {}", last_lines(&ran.output, 20)))
    }
}

/// The last `n` lines of `text`.
fn last_lines(text: &str, n: usize) -> String {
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
    ws.run(&c.regenerate, timeout)
        .and_then(|r| ran_ok(&r))
        .map_err(|e| fail("regenerate", e, &conflicts, None))?;
    let changed = ws
        .changed()
        .map_err(|e| fail("regenerate", e, &conflicts, None))?;
    let outside = unfit(&changed, c);
    if !outside.is_empty() {
        return Err(fail(
            "regenerate",
            format!(
                "it changed files that are not regenerable: {}",
                outside.join(", ")
            ),
            &conflicts,
            None,
        ));
    }
    ws.stage(&changed)
        .map_err(|e| fail("regenerate", e, &conflicts, None))?;
    let mut files = conflicts;
    files.extend(changed);
    files.sort();
    files.dedup();
    let check = ws
        .run(&c.fast_check, timeout)
        .map_err(|e| fail("fast check", e, &files, None))?;
    if let Err(why) = ran_ok(&check) {
        let tail = last_lines(&check.output, 20);
        return Err(fail("fast check", why, &files, Some((false, tail))));
    }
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
    let pushed = match &attempt.outcome {
        Outcome::Pushed { commit } => Some(commit.clone()),
        _ => None,
    };
    let body = comment(task, &attempt);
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
            last_lines(why, 1)
        ),
    };
    let line = match unreleased {
        Some(e) => format!("{line}; releasing the claim failed: {e}"),
        None => line,
    };
    Ok(Report { pushed, line })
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
    if task.branch == task.base || !safe_branch(&task.branch) || !safe_branch(&task.base) {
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
    let failed = |stage, why| Attempt {
        outcome: Outcome::Failed { stage, why },
        files: files.clone(),
        check: passed.clone(),
    };
    let commit = match ws.commit(&commit_message(task, &files)) {
        Ok(commit) => commit,
        Err(why) => return failed("commit", why),
    };
    let target = Target {
        repo: task.repo.clone(),
        number: task.number,
        branch: task.branch.clone(),
        agent: agent.to_string(),
        project: task.project.clone(),
    };
    // Only a notifier that holds branches registers a session for the claim.
    let holder = notifier.filter(|n| n.can_hold());
    let held = match claim(writer, holder, target, now) {
        Ok(held) => held,
        Err(why) => return failed("claim", why),
    };
    let pushed = ws.push(&task.branch);
    let outcome = match &pushed {
        Ok(()) => format!("pushed {}", short(&commit)),
        Err(_) => "the push failed; nothing was changed".to_string(),
    };
    // A release that fails is reported; the push stands either way.
    *unreleased = release(writer, holder, held, &outcome, now).err();
    match pushed {
        Ok(()) => Attempt {
            outcome: Outcome::Pushed { commit },
            files,
            check: passed,
        },
        Err(why) => failed("push", why),
    }
}

fn short(sha: &str) -> &str {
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
             regenerates, so it needs a person or a model. Nothing was pushed.",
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
                last_lines(why, 1)
            );
            if let Some((false, out)) = &a.check
                && !out.trim().is_empty()
            {
                s.push_str(&format!(
                    "\n\nThe end of the fast check's output:\n\n```\n{out}\n```"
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
