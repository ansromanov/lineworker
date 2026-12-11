//! One pass over a repository as planner, executor and state. See
//! docs/adr/0001-planner-executor-state.md.
//!
//! [`plan`] reads and decides: it returns the [`Item`]s of work, writes nothing and, apart from
//! asking the notifier who works on a branch (a read), touches nothing. [`run`] prints the plan
//! (a dry run) or hands each item to an [`Executor`], and records what was done in a [`Store`].

use crate::act::{Abilities, Outcome, after_refusal, describe, plan as plan_writes};
use crate::decide::{Config, decide};
use crate::executor::Executor;
use crate::forge::Forge;
use crate::mainline::assess;
use crate::model::{PullRequest, Time};
use crate::notify::{Notice, Notifier};
use crate::scan;
use crate::store::Store;

/// One unit of work found by the planner.
#[derive(Clone, Debug)]
pub enum Item {
    /// The default branch is red: one notice about the merge it followed (or why there is none).
    MainRed {
        branch: String,
        notice: Result<Notice, String>,
    },
    /// Writes for one pull request.
    Pull {
        pr: Box<PullRequest>,
        writes: Vec<crate::act::Write>,
    },
    /// A pull request left alone because who works on its branch is not known.
    Skipped { number: u64, why: String },
}

/// What [`plan`] found.
pub struct Planned {
    pub repo: String,
    /// The scan report.
    pub report: String,
    pub items: Vec<Item>,
}

/// Reads `repo`, decides and plans; writes nothing.
pub fn plan(
    forge: &dyn Forge,
    notifier: Option<&dyn Notifier>,
    repo: &str,
    now: Time,
    config: &Config,
    writer_can_rerun: bool,
) -> Result<Planned, String> {
    let snapshot = scan::prepare(forge, repo, config)?;
    let can = Abilities {
        queue: snapshot.can_queue,
        rerun: writer_can_rerun,
    };
    let report = scan::report(&snapshot, now, config);
    let main = assess(&snapshot.main, &config.direct_pushes);
    let mut items = Vec::new();
    if let (Some(_), Some(to), Some(_)) = (notifier, &config.notify, &main.red) {
        items.push(Item::MainRed {
            branch: snapshot.default_branch.clone(),
            notice: crate::notify::main_red(&snapshot.main, &main, &snapshot.default_branch, to),
        });
    }
    for pr in &snapshot.pulls {
        let mut decision = decide(pr, &main, now, config);
        let mut told = None;
        // Asked only about a pull request lineworker would write about by itself.
        if let (Some(n), Some(to)) = (notifier, &config.notify)
            && !plan_writes(pr, &decision, can, config, now).is_empty()
            // A fork's branch name says nothing about who works on it here.
            && !pr.from_fork(&snapshot.repo)
        {
            match n.working_session(&to.project, &pr.head_branch) {
                Ok(None) => {}
                Ok(session) => {
                    let pr = told.insert(PullRequest {
                        author_session: session,
                        ..pr.clone()
                    });
                    decision = decide(pr, &main, now, config);
                }
                Err(e) => {
                    // Never act on a branch somebody may be working on.
                    items.push(Item::Skipped {
                        number: pr.number,
                        why: format!("who works on its branch is not known ({e})"),
                    });
                    continue;
                }
            }
        }
        let pr = told.as_ref().unwrap_or(pr);
        let writes = plan_writes(pr, &decision, can, config, now);
        if !writes.is_empty() {
            items.push(Item::Pull {
                pr: Box::new(pr.clone()),
                writes,
            });
        }
    }
    Ok(Planned {
        repo: snapshot.repo.clone(),
        report,
        items,
    })
}

/// A key for the store: one use of `kind` on a pull request.
fn key(repo: &str, number: u64, kind: &str) -> String {
    format!("{repo}#{number}:{kind}")
}

/// Plans, then (with `apply`) executes each item and records the writes done in `store`.
#[allow(clippy::too_many_arguments)]
pub fn run(
    forge: &dyn Forge,
    executor: &dyn Executor,
    notifier: Option<&dyn Notifier>,
    store: &dyn Store,
    apply: bool,
    repo: &str,
    now: Time,
    config: &Config,
) -> Result<Outcome, String> {
    let planned = plan(forge, notifier, repo, now, config, executor.can_rerun())?;
    let mut report = planned.report;
    let mut failures = 0;
    let mut lines = String::new();
    for item in &planned.items {
        match item {
            Item::MainRed { branch, notice } => {
                let what = format!("tell whoever works on {branch} (or the owner) that it is red");
                let line = match notice {
                    Err(e) => format!("not told: {e}"),
                    Ok(_) if !apply => format!("would {what}"),
                    Ok(notice) => match executor.notice(notice) {
                        Ok(sent) => format!("did {what} ({})", sent.describe()),
                        Err(e) => {
                            failures += 1;
                            format!("tried to {what} and failed: {e}")
                        }
                    },
                };
                lines.push_str(&format!("{branch}: {line}\n"));
            }
            Item::Skipped { number, why } => {
                failures += 1;
                lines.push_str(&format!("#{number}: left alone: {why}\n"));
            }
            Item::Pull { pr, writes } => {
                let what = |writes: &[crate::act::Write]| {
                    writes.iter().map(describe).collect::<Vec<_>>().join("; ")
                };
                let line = if !apply {
                    format!("would {}", what(writes))
                } else {
                    match executor.run(&planned.repo, writes) {
                        Ok((done, failed)) => {
                            failures += failed;
                            store.record(&key(&planned.repo, pr.number, "writes"), now);
                            format!("did {}", done.join("; "))
                        }
                        Err((refused, e)) => {
                            failures += 1;
                            let mut line = format!("tried to {} and failed: {e}", what(writes));
                            if let Some(fallback) = after_refusal(pr, refused, &e, config, now)
                                && !fallback.is_empty()
                            {
                                match executor.run(&planned.repo, &fallback) {
                                    Ok((done, failed)) => {
                                        failures += failed;
                                        line.push_str(&format!("; then did {}", done.join("; ")));
                                    }
                                    Err((_, e2)) => {
                                        failures += 1;
                                        line.push_str(&format!(
                                            "; then failed to hand it over: {e2}"
                                        ));
                                    }
                                }
                            }
                            line
                        }
                    }
                };
                lines.push_str(&format!("#{}: {line}\n", pr.number));
            }
        }
    }
    report.push_str(if lines.is_empty() {
        "nothing to write\n"
    } else {
        &lines
    });
    Ok(Outcome { report, failures })
}

#[cfg(test)]
#[path = "pass_test.rs"]
mod tests;
