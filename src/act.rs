//! Act mode: what lineworker writes about a pull request, and writing it.
//!
//! [`plan`] turns a decision into writes without touching the network; a [`Writer`] performs
//! them. Without `--apply` the plan is only printed. The writes that need no model are:
//! putting a green pull request into the merge queue, rerunning an infrastructure failure once
//! per head, and handing a pull request to a person with one label and one comment. Every
//! comment starts with a marker (see [`crate::markers`]), so a later run reads back what was
//! done and writes nothing more for the same head.
//!
//! lineworker never merges, approves, resolves a review thread, changes branch protection or
//! force-pushes; no [`Write`] can express any of that.

use crate::classify::{Class, State, classify};
use crate::decide::{Action, Config, Decision, HandReason, decide};
use crate::forge::{Forge, Snapshot};
use crate::mainline::assess;
use crate::markers::marker;
use crate::model::{CheckState, PullRequest, Time};
use crate::scan;
use crate::time::human;

/// One change lineworker makes on the forge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Write {
    /// Put the pull request into the merge queue (GitHub auto-merge, a scheduled merge that
    /// `gitea-mq` picks up) with merge method `method`, only while its head is still `head`.
    Queue {
        number: u64,
        head: String,
        method: String,
    },
    /// Rerun the checks of `head` that failed because of the infrastructure.
    Rerun {
        number: u64,
        head: String,
        checks: Vec<Rerun>,
    },
    Label {
        number: u64,
        label: String,
    },
    Comment {
        number: u64,
        body: String,
    },
}

/// A check to rerun: its name and what the forge needs to rerun it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rerun {
    pub name: String,
    pub log_ref: String,
}

/// What the forge lets lineworker do safely here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Abilities {
    /// Queueing cannot merge at once (GitHub refuses auto-merge on a pull request that is
    /// ready to merge; on Gitea the queue's own check is required).
    pub queue: bool,
    /// Checks can be rerun through the API.
    pub rerun: bool,
}

/// Changes on the forge; every write of lineworker goes through this, so tests use a fake.
pub trait Writer {
    fn write(&self, repo: &str, write: &Write) -> Result<(), String>;
    /// Whether [`Write::Rerun`] is supported.
    fn can_rerun(&self) -> bool;
}

/// Why lineworker gives a pull request to a person.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Handoff {
    Decided(HandReason),
    /// A repair needs a model, which this version does not run.
    RepairUnavailable,
    CannotQueue,
    /// The forge would merge it now; lineworker does not merge.
    MergeReady,
    CannotRerun(Vec<String>),
}

/// The writes for one pull request, from its decision.
pub fn plan(
    pr: &PullRequest,
    decision: &Decision,
    can: Abilities,
    config: &Config,
    now: Time,
) -> Vec<Write> {
    let number = pr.number;
    let hand = |class: Class, why: Handoff| handoff(pr, class, why, config, now);
    match decision {
        Decision::Act(Action::Queue) if pr.merge_ready => {
            hand(Class::NotQueued, Handoff::MergeReady)
        }
        Decision::Act(Action::Queue) if can.queue => vec![Write::Queue {
            number,
            head: pr.head.clone(),
            method: config.merge_method.clone(),
        }],
        Decision::Act(Action::Queue) => hand(Class::NotQueued, Handoff::CannotQueue),
        Decision::Act(Action::RerunInfrastructure { checks }) => {
            let reruns: Option<Vec<Rerun>> = checks
                .iter()
                .map(|name| {
                    pr.checks
                        .iter()
                        .find(|c| &c.name == name && c.state == CheckState::Failure)
                        .and_then(|c| c.log_ref.clone())
                        .map(|log_ref| Rerun {
                            name: name.clone(),
                            log_ref,
                        })
                })
                .collect();
            match reruns {
                Some(reruns) if can.rerun && !reruns.is_empty() => vec![
                    // The record first: if the rerun fails, it is not tried again.
                    Write::Comment {
                        number,
                        body: format!(
                            "{}\n**lineworker** asks the forge to rerun {} once: {} before the \
                             repository's own commands ran. If this head fails again, that is the \
                             change's failure (or the rerun could not start: see the checks).",
                            marker("rerun", &[("head", &pr.head)]),
                            quoted(checks),
                            if checks.len() == 1 {
                                "it failed"
                            } else {
                                "they failed"
                            },
                        ),
                    },
                    Write::Rerun {
                        number,
                        head: pr.head.clone(),
                        checks: reruns,
                    },
                ],
                _ => hand(Class::Red, Handoff::CannotRerun(checks.clone())),
            }
        }
        Decision::Act(Action::RepairConflict) => hand(Class::Conflict, Handoff::RepairUnavailable),
        Decision::Act(Action::RepairFailure { class }) => hand(*class, Handoff::RepairUnavailable),
        Decision::HandToOwner { class, why } => hand(*class, Handoff::Decided(*why)),
        // The notifier is `none` in this version; skipped, waiting and moving pull requests get
        // nothing.
        Decision::Act(Action::NotifyAuthor { .. })
        | Decision::Skip(_)
        | Decision::Nothing
        | Decision::Wait { .. } => vec![],
    }
}

/// One label and one comment, once per head.
fn handoff(pr: &PullRequest, class: Class, why: Handoff, config: &Config, now: Time) -> Vec<Write> {
    if pr.history.handed.contains(&pr.head) {
        return vec![];
    }
    // The class the pull request is in, not only the one the action implies.
    let stuck = match classify(pr, &config.rules) {
        State::Stuck { class, since } => {
            format!("{} for {}", scan::class_name(class), human(now - since))
        }
        _ => scan::class_name(class).to_string(),
    };
    let why = match why {
        Handoff::Decided(HandReason::RepairFailed) => {
            format!("{stuck}, and a repair from this head did not fix it")
        }
        Handoff::Decided(HandReason::BudgetSpent) => {
            format!("{stuck}, and the repairs of the day are spent")
        }
        Handoff::RepairUnavailable => {
            format!(
                "{stuck}; repairing it needs a model, which this version of lineworker does not run"
            )
        }
        Handoff::CannotQueue => {
            format!("{stuck}, and lineworker cannot put it into a merge queue on this repository")
        }
        Handoff::MergeReady => {
            format!("{stuck}; it can be merged as it is, and lineworker does not merge")
        }
        Handoff::CannotRerun(checks) => format!(
            "{stuck}: {} failed because of the infrastructure, and lineworker cannot rerun it here",
            quoted(&checks)
        ),
    };
    let short = &pr.head[..pr.head.len().min(7)];
    vec![
        Write::Label {
            number: pr.number,
            label: config.label.clone(),
        },
        // The record last: if the label fails, both are tried again on the next run.
        Write::Comment {
            number: pr.number,
            body: format!(
                "{}\n**lineworker** needs a person here: {why}.\n\nIt will not write again about \
                 head `{short}`; a new push starts over.",
                marker("handed", &[("head", &pr.head)]),
            ),
        },
    ]
}

fn quoted(names: &[String]) -> String {
    names
        .iter()
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Performs the writes of one pull request in order and stops at the first that fails.
pub fn execute(writer: &dyn Writer, repo: &str, writes: &[Write]) -> Result<(), String> {
    writes.iter().try_for_each(|w| writer.write(repo, w))
}

/// A line about a write, for the report.
pub fn describe(write: &Write) -> String {
    match write {
        Write::Queue { .. } => "put it into the merge queue".into(),
        Write::Rerun { checks, .. } => format!(
            "rerun {}",
            checks
                .iter()
                .map(|c| format!("{:?}", c.name))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Write::Label { label, .. } => format!("add the label {label:?}"),
        Write::Comment { body, .. } => format!(
            "comment {:?}",
            body.lines().nth(1).unwrap_or_default().trim()
        ),
    }
}

/// Reads `repo`, decides and plans; with `apply`, performs the plan through `writer`. Returns
/// the scan report followed by what was (or would be) written.
pub fn run(
    forge: &dyn Forge,
    writer: &dyn Writer,
    apply: bool,
    repo: &str,
    now: Time,
    config: &Config,
) -> Result<String, String> {
    let snapshot = scan::prepare(forge, repo, config)?;
    let can = Abilities {
        queue: snapshot.can_queue,
        rerun: writer.can_rerun(),
    };
    let mut out = scan::report(&snapshot, now, config);
    out.push_str(&actions(
        &snapshot,
        apply.then_some(writer),
        can,
        now,
        config,
    ));
    Ok(out)
}

fn actions(
    snapshot: &Snapshot,
    writer: Option<&dyn Writer>,
    can: Abilities,
    now: Time,
    config: &Config,
) -> String {
    let main = assess(&snapshot.main, &config.direct_pushes);
    let mut out = String::new();
    for pr in &snapshot.pulls {
        let writes = plan(pr, &decide(pr, &main, now, config), can, config, now);
        if writes.is_empty() {
            continue;
        }
        let what: Vec<String> = writes.iter().map(describe).collect();
        let line = match writer {
            None => format!("would {}", what.join("; ")),
            Some(w) => match execute(w, &snapshot.repo, &writes) {
                Ok(()) => format!("did {}", what.join("; ")),
                Err(e) => format!("tried to {} and failed: {e}", what.join("; ")),
            },
        };
        out.push_str(&format!("#{}: {line}\n", pr.number));
    }
    if out.is_empty() {
        "nothing to write\n".into()
    } else {
        out
    }
}

#[cfg(test)]
#[path = "act_test.rs"]
mod tests;
