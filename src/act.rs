//! Act mode: what lineworker writes about a pull request, and writing it.
//!
//! [`plan`] turns a decision into writes without touching the network; a [`Writer`] performs
//! them. Without `--apply` the plan is only printed. The writes that need no model are:
//! putting a green pull request into the merge queue, rerunning an infrastructure failure once
//! per head, and handing a pull request to a person with one label and one comment. Every
//! comment starts with a marker (see [`crate::markers`]), so a later run reads back what was
//! done and writes nothing more for the same head.
//!
//! Telling the author's working session goes through a [`Notifier`] (chappe), as a
//! [`Write::Notice`] followed by the marked record that starts the wait; without a notifier
//! nothing is told and lineworker acts alone.
//!
//! lineworker never merges, approves, resolves a review thread, changes branch protection or
//! force-pushes; no [`Write`] can express any of that.

use crate::classify::{Class, State, classify};
use crate::decide::{Action, Config, Decision, HandReason, NotifyTo, decide};
use crate::forge::Forge;
use crate::mainline::assess;
use crate::markers::marker;
use crate::model::{CheckState, PullRequest, Time};
use crate::notify::{Notice, Notifier, Reason, Sent, To};
use crate::scan;
use crate::time::{clock, human};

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
    /// Tell someone through the notifier (not the forge). When a `required` notice fails, the
    /// writes after it are not made; any other notice failing is reported and the rest go on.
    Notice {
        number: u64,
        notice: Notice,
        required: bool,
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
    /// Queueing or a rerun was refused by the forge.
    WriteFailed(String),
}

/// The writes for one pull request, from its decision.
pub fn plan(
    pr: &PullRequest,
    decision: &Decision,
    can: Abilities,
    config: &Config,
    now: Time,
) -> Vec<Write> {
    // After a hand-off nothing more is written about this head while it stays in the same
    // class, not even a queue or a rerun; a new push or a new class starts over.
    if let State::Stuck { class, .. } = classify(pr, &config.rules)
        && handed_in(pr, class)
    {
        return vec![];
    }
    let number = pr.number;
    let hand = |class: Class, why: Handoff| handoff(pr, class, why, config, now);
    match decision {
        Decision::Act(Action::Queue) if pr.merge_ready => {
            hand(Class::NotQueued, Handoff::MergeReady)
        }
        Decision::Act(Action::Queue) if can.queue && config.queue_enabled => vec![Write::Queue {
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
        Decision::Act(Action::NotifyAuthor { class, then }) => {
            match (&config.notify, &pr.author_session) {
                (Some(to), Some(session)) => {
                    let then = plan(pr, then, can, config, now);
                    // Nothing left to do (handed at this head already): nothing to tell.
                    if then.is_empty() {
                        return vec![];
                    }
                    notify_author(pr, *class, session, &then, to, config, now)
                }
                // Without a notifier nobody is told.
                _ => vec![],
            }
        }
        // Skipped, waiting and moving pull requests get nothing.
        Decision::Skip(_) | Decision::Nothing | Decision::Wait { .. } => vec![],
    }
}

/// The class the pull request is in (not only the one the action implies), and for how long,
/// for people: `conflict for 2 h`.
fn stuck(pr: &PullRequest, class: Class, config: &Config, now: Time) -> (Class, String) {
    match classify(pr, &config.rules) {
        State::Stuck { class, since } => (
            class,
            format!("{} for {}", scan::class_name(class), human(now - since)),
        ),
        _ => (class, scan::class_name(class).to_string()),
    }
}

/// The notice to the author's working session, then the record that starts the wait. `then`
/// is what lineworker writes itself once the wait is over, to say so.
fn notify_author(
    pr: &PullRequest,
    class: Class,
    session: &str,
    then: &[Write],
    to: &NotifyTo,
    config: &Config,
    now: Time,
) -> Vec<Write> {
    let (class, stuck) = stuck(pr, class, config, now);
    let until = clock(now + config.author_wait_secs);
    let intent = if then.iter().any(|w| matches!(w, Write::Queue { .. })) {
        "put it into the merge queue".to_string()
    } else if let Some(Write::Rerun { checks, .. }) =
        then.iter().find(|w| matches!(w, Write::Rerun { .. }))
    {
        let names: Vec<String> = checks.iter().map(|c| c.name.clone()).collect();
        format!("rerun {} once", quoted(&names))
    } else if then.iter().any(|w| matches!(w, Write::Label { .. })) {
        "hand it to a person".to_string()
    } else {
        "look at it again".to_string()
    };
    vec![
        Write::Notice {
            number: pr.number,
            notice: Notice {
                project: to.project.clone(),
                to: To::Session(session.to_string()),
                pull: format!("{}#{}", to.repo, pr.number),
                head: pr.head.clone(),
                reason: Reason::of(class),
                what: format!("pull request #{} {:?}: {stuck}", pr.number, pr.title),
                why: format!(
                    "you work on its branch `{}`; lineworker leaves it alone until {until}, then \
                     it will {intent} unless something changes",
                    pr.head_branch
                ),
                link: (!pr.url.is_empty()).then(|| pr.url.clone()),
            },
            required: true,
        },
        // The record after the notice: chappe takes a notice once per head and reason, so a
        // record that failed is written on the next run, and a notice that failed leaves no
        // record that would make lineworker wait for nobody.
        Write::Comment {
            number: pr.number,
            body: format!(
                "{}\n**lineworker** told the author's working session ({stuck}) and leaves this \
                 pull request alone until {until}.",
                marker("notified", &[("head", &pr.head)]),
            ),
        },
    ]
}

/// One label and one comment, once per head.
fn handoff(pr: &PullRequest, class: Class, why: Handoff, config: &Config, now: Time) -> Vec<Write> {
    let (class, stuck) = stuck(pr, class, config, now);
    if handed_in(pr, class) {
        return vec![];
    }
    let why = match why {
        Handoff::Decided(HandReason::RepairFailed) => {
            format!("{stuck}, and a repair from this head did not fix it")
        }
        Handoff::Decided(HandReason::BudgetSpent) => {
            format!("{stuck}, and the repairs of the day are spent")
        }
        Handoff::Decided(HandReason::NoAutomaticFix) => {
            format!("{stuck}; lineworker cannot fix this itself yet")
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
        Handoff::WriteFailed(error) => format!("{stuck}, and the forge refused: {error}"),
    };
    let short = &pr.head[..pr.head.len().min(7)];
    // One message: to whoever works on the branch now, or the owner when nobody does. A fork's
    // branch is nobody's here, so the forge comment alone tells about it.
    let message = config
        .notify
        .as_ref()
        .filter(|to| !pr.from_fork(&to.repo))
        .map(|to| Write::Notice {
            number: pr.number,
            notice: Notice {
                project: to.project.clone(),
                to: To::Branch(pr.head_branch.clone()),
                pull: format!("{}#{}", to.repo, pr.number),
                head: pr.head.clone(),
                reason: Reason::NotMerging,
                what: format!(
                    "pull request #{} {:?} needs a person: {why}",
                    pr.number, pr.title
                ),
                why: format!(
                    "lineworker gives up on it: it commented and is adding the label {:?}, and \
                     will not write again about head {short}",
                    config.label
                ),
                link: (!pr.url.is_empty()).then(|| pr.url.clone()),
            },
            required: false,
        });
    let mut writes = vec![
        // The record first: a label the forge refuses must not keep the person from being told,
        // nor repeat the comment on every run.
        Write::Comment {
            number: pr.number,
            body: format!(
                "{}\n**lineworker** needs a person here: {why}.\n\nIt will not write again about \
                 head `{short}`; a new push starts over.",
                marker("handed", &[("head", &pr.head), ("class", class.slug())]),
            ),
        },
        Write::Label {
            number: pr.number,
            label: config.label.clone(),
        },
    ];
    // After the record and before the label, so that a refused label does not keep the
    // message back.
    if let Some(m) = message {
        writes.insert(1, m);
    }
    writes
}

/// The hand-off after the forge refused a queue or a rerun, so that a refusal is said once
/// instead of being retried on every run; `None` for other writes.
pub fn after_refusal(
    pr: &PullRequest,
    refused: &Write,
    error: &str,
    config: &Config,
    now: Time,
) -> Option<Vec<Write>> {
    let class = match refused {
        Write::Queue { .. } => Class::NotQueued,
        Write::Rerun { .. } => Class::Red,
        Write::Label { .. } | Write::Comment { .. } | Write::Notice { .. } => return None,
    };
    Some(handoff(
        pr,
        class,
        Handoff::WriteFailed(error.to_string()),
        config,
        now,
    ))
}

/// Whether lineworker already handed this head to a person while it was in `class`.
fn handed_in(pr: &PullRequest, class: Class) -> bool {
    pr.history
        .handed
        .iter()
        .any(|h| h.head == pr.head && h.class.as_deref().is_none_or(|c| c == class.slug()))
}

fn quoted(names: &[String]) -> String {
    names
        .iter()
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Performs the writes of one pull request in order and stops at the first that fails: the
/// write that failed and the error. A notice that did not reach the session it was for stops the writes
/// after it too (its record must not start a wait for nobody), without failing. On success,
/// a line about each write performed and the number of notices that failed without stopping
/// the writes.
pub fn execute<'a>(
    writer: &dyn Writer,
    notifier: Option<&dyn Notifier>,
    repo: &str,
    writes: &'a [Write],
) -> Result<(Vec<String>, usize), (&'a Write, String)> {
    let mut done = Vec::new();
    let mut failed = 0;
    for w in writes {
        let Write::Notice {
            notice, required, ..
        } = w
        else {
            writer.write(repo, w).map_err(|e| (w, e))?;
            done.push(describe(w));
            continue;
        };
        let sent = match notifier
            .ok_or_else(|| "no notifier is configured".to_string())
            .and_then(|n| n.notice(notice))
        {
            Ok(sent) => sent,
            Err(e) if !required => {
                failed += 1;
                done.push(format!("failed to {}: {e}", describe(w)));
                continue;
            }
            Err(e) => return Err((w, e)),
        };
        done.push(format!("{} ({})", describe(w), sent.describe()));
        // A session that did not get a required notice must not be waited for; a message that
        // nobody took keeps nothing else back.
        let missed = *required
            && (sent == Sent::Nobody
                || (sent == Sent::Owner && matches!(notice.to, To::Session(_))));
        if missed {
            break;
        }
    }
    Ok((done, failed))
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
        Write::Notice { notice, .. } => match &notice.to {
            To::Session(handle) => format!("tell its author's session {handle}"),
            To::Branch(branch) => format!("tell whoever works on {branch} (or the owner)"),
        },
    }
}

/// What a run of act mode did for one repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// The scan report followed by what was (or would be) written.
    pub report: String,
    /// Writes the forge refused, notices the notifier refused, and pull requests left alone
    /// because the notifier could not be read.
    pub failures: usize,
}

/// Reads `repo`, decides and plans; with `apply`, performs the plan through `writer` and
/// `notifier`. Before acting on a pull request it asks the notifier (a read, also in a dry run)
/// whether a session works on its head branch.
pub fn run(
    forge: &dyn Forge,
    writer: &dyn Writer,
    notifier: Option<&dyn Notifier>,
    apply: bool,
    repo: &str,
    now: Time,
    config: &Config,
) -> Result<Outcome, String> {
    let snapshot = scan::prepare(forge, repo, config)?;
    let can = Abilities {
        queue: snapshot.can_queue,
        rerun: writer.can_rerun(),
    };
    let mut report = scan::report(&snapshot, now, config);
    let main = assess(&snapshot.main, &config.direct_pushes);
    let mut failures = 0;
    let mut lines = String::new();
    // A red default branch: one message about the merge it followed, through the notifier.
    if let (Some(n), Some(to), Some(_)) = (notifier, &config.notify, &main.red) {
        let branch = &snapshot.default_branch;
        let what = format!("tell whoever works on {branch} (or the owner) that it is red");
        let line = match crate::notify::main_red(&snapshot.main, &main, branch, to) {
            Err(e) => format!("not told: {e}"),
            Ok(_) if !apply => format!("would {what}"),
            Ok(notice) => match n.notice(&notice) {
                Ok(sent) => format!("did {what} ({})", sent.describe()),
                Err(e) => {
                    failures += 1;
                    format!("tried to {what} and failed: {e}")
                }
            },
        };
        lines.push_str(&format!("{branch}: {line}\n"));
    }
    for pr in &snapshot.pulls {
        let mut decision = decide(pr, &main, now, config);
        let mut told = None;
        // Asked only about a pull request lineworker would write about by itself.
        if let (Some(n), Some(to)) = (notifier, &config.notify)
            && !plan(pr, &decision, can, config, now).is_empty()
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
                    failures += 1;
                    lines.push_str(&format!(
                        "#{}: left alone: who works on its branch is not known ({e})\n",
                        pr.number
                    ));
                    continue;
                }
            }
        }
        let pr = told.as_ref().unwrap_or(pr);
        let writes = plan(pr, &decision, can, config, now);
        if writes.is_empty() {
            continue;
        }
        let what = |writes: &[Write]| writes.iter().map(describe).collect::<Vec<_>>().join("; ");
        let line = if !apply {
            format!("would {}", what(&writes))
        } else {
            match execute(writer, notifier, &snapshot.repo, &writes) {
                Ok((done, failed)) => {
                    failures += failed;
                    format!("did {}", done.join("; "))
                }
                Err((refused, e)) => {
                    failures += 1;
                    let mut line = format!("tried to {} and failed: {e}", what(&writes));
                    if let Some(fallback) = after_refusal(pr, refused, &e, config, now)
                        && !fallback.is_empty()
                    {
                        match execute(writer, notifier, &snapshot.repo, &fallback) {
                            Ok((done, failed)) => {
                                failures += failed;
                                line.push_str(&format!("; then did {}", done.join("; ")));
                            }
                            Err((_, e2)) => {
                                failures += 1;
                                line.push_str(&format!("; then failed to hand it over: {e2}"));
                            }
                        }
                    }
                    line
                }
            }
        };
        lines.push_str(&format!("#{}: {line}\n", pr.number));
    }
    report.push_str(if lines.is_empty() {
        "nothing to write\n"
    } else {
        &lines
    });
    Ok(Outcome { report, failures })
}

#[cfg(test)]
#[path = "act_test.rs"]
mod tests;
