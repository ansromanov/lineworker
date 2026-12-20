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
//! [`Write::Notice`] followed by the marked record that starts the wait. Owner-stage work becomes
//! a [`Write::OwnerDigest`] entry for the pass-wide digest.
//!
//! lineworker never merges, approves, resolves a review thread, changes branch protection or
//! force-pushes; no [`Write`] can express any of that.

use crate::classify::{Class, State, classify};
use crate::decide::{
    Action, BeforeHandover, Config, Decision, HandReason, NotifyTo, before_handover,
};
use crate::executor::{Done, Refused};
use crate::forge::Forge;
use crate::markers::marker;
use crate::model::{CheckState, PullRequest, Time};
use crate::notify::{Notice, Notifier, Reason, Sent, To};
use crate::scan;
use crate::time::{clock, human};

/// One change lineworker makes on the forge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Write {
    /// Put the pull request into the merge queue (GitHub auto-merge, a scheduled merge that
    /// `gitea-mq` picks up) with merge method `method`, only while its head is still `head`. A
    /// label queue is fed with a record and a [`Write::Label`] instead.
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
    /// Take `label` off the pull request (nothing happens when it is not there).
    Unlabel {
        number: u64,
        label: String,
    },
    Comment {
        number: u64,
        body: String,
    },
    /// A pull request review of `head` that only comments (never approves, never requests
    /// changes): `body` and one inline comment per entry of `comments`, each on a line of the
    /// diff. GitHub only; a forge without it writes a [`Write::Comment`] that holds the inline
    /// comments in its text.
    Review {
        number: u64,
        head: String,
        body: String,
        comments: Vec<InlineComment>,
    },
    /// Reply to a review thread with `body` and resolve it (GitHub only: Gitea has no threads).
    ResolveThread {
        number: u64,
        thread_id: String,
        body: String,
    },
    /// Tell someone through the notifier (not the forge). When a `required` notice fails, the
    /// writes after it are not made; any other notice failing is reported and the rest go on.
    Notice {
        number: u64,
        notice: Notice,
        required: bool,
    },
    /// Add an owner-stage pull request to the next batched owner digest.
    OwnerDigest(crate::owner_digest::Entry),
}

/// A comment on one line of the new side of a pull request's diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineComment {
    pub path: String,
    pub line: u64,
    pub body: String,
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
    /// The git remote of `repo` with the token that writes to it, for a repair's push; `None`
    /// where the writer cannot push.
    fn git_remote(&self, _repo: &str) -> Option<crate::workspace::Remote> {
        None
    }
    /// The repository's default branch, read now, right before a repair's push; `None` where
    /// the writer cannot read it, and then a repair pushes nothing.
    fn default_branch(&self, _repo: &str) -> Option<Result<String, String>> {
        None
    }
    /// The head commit of pull request `number`, read now, right before a repair's push; `None`
    /// where the writer cannot read it (the push then rests on git refusing a branch that moved).
    fn pull_head(&self, _repo: &str, _number: u64) -> Option<Result<String, String>> {
        None
    }
}

/// Why lineworker gives a pull request to a person.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Handoff {
    Decided(HandReason),
    /// A repair needs a model, and the repository has none set up.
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
        && crate::owner_stage::handed_in(pr, class)
    {
        return vec![];
    }
    let number = pr.number;
    let hand = |class: Class, why: Handoff| handoff(pr, class, why, config, now);
    match decision {
        // A label merges nothing: the label queue takes a pull request the forge could merge.
        Decision::Act(Action::Queue) if pr.merge_ready && config.queue_label.is_none() => {
            hand(Class::NotQueued, Handoff::MergeReady)
        }
        Decision::Act(Action::Queue) if can.queue && config.queue_enabled => {
            match &config.queue_label {
                Some(label) => queue_by_label(pr, label),
                None => vec![Write::Queue {
                    number,
                    head: pr.head.clone(),
                    method: config.merge_method.clone(),
                }],
            }
        }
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
        // Only the review marker is missing: tell the branch at once, with no quiet window and
        // no record. chappe takes one notice per pull request, head and reason (a repeat is
        // `AlreadyTold`), routes it to the branch, the developers, then the coordinator, never
        // the owner. A failed notice is sent again on the next pass.
        Decision::AwaitingReview { .. } => awaiting_review_notice(pr, config, now),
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

/// How many characters of the title a notice carries; the link has the rest.
const NOTICE_TITLE: usize = 60;

/// The title cut short, so that chappe's limit cuts the text after it, not the reason.
fn title_of(pr: &PullRequest) -> String {
    crate::chappe::shorten(&pr.title, NOTICE_TITLE)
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
    let queues = |w: &Write| match w {
        Write::Queue { .. } => true,
        Write::Label { label, .. } => config.queue_label.as_ref() == Some(label),
        _ => false,
    };
    let intent = if then.iter().any(queues) {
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
                what: format!("pull request #{} {:?}: {stuck}", pr.number, title_of(pr)),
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

/// The notice for a pull request that only lacks its review marker; nothing without a notifier.
fn awaiting_review_notice(pr: &PullRequest, config: &Config, now: Time) -> Vec<Write> {
    let Some(to) = &config.notify else {
        return vec![];
    };
    let (_, stuck) = stuck(pr, Class::AwaitingReview, config, now);
    vec![Write::Notice {
        number: pr.number,
        notice: Notice {
            project: to.project.clone(),
            to: To::Branch(pr.head_branch.clone()),
            pull: format!("{}#{}", to.repo, pr.number),
            head: pr.head.clone(),
            reason: Reason::AwaitingReview,
            what: format!("pull request #{} {:?}: {stuck}", pr.number, title_of(pr)),
            why: format!(
                "its branch `{}` needs a code review and the review marker naming this head; \
                 lineworker cannot give one and does not hand it to the owner",
                pr.head_branch
            ),
            link: (!pr.url.is_empty()).then(|| pr.url.clone()),
        },
        required: false,
    }]
}

/// Into a label queue: the record of the head first, so that a label the queue takes off is
/// never added again for that head (see [`crate::label_queue`]), then the label.
fn queue_by_label(pr: &PullRequest, label: &str) -> Vec<Write> {
    let short = &pr.head[..pr.head.len().min(7)];
    vec![
        Write::Comment {
            number: pr.number,
            body: format!(
                "{}\n**lineworker** puts head `{short}` into the merge queue with the label \
                 {label:?}. If the queue takes the label off, lineworker does not add it again \
                 for this head; a new push starts over.",
                marker("queued", &[("head", &pr.head)]),
            ),
        },
        Write::Label {
            number: pr.number,
            label: label.to_string(),
        },
    ]
}

/// One label and one comment, once per head.
fn handoff(pr: &PullRequest, class: Class, why: Handoff, config: &Config, now: Time) -> Vec<Write> {
    let (class, stuck) = stuck(pr, class, config, now);
    if crate::owner_stage::handed_in(pr, class) {
        return vec![];
    }
    let why = match why {
        Handoff::Decided(HandReason::RepairFailed) => {
            format!("{stuck}, and a repair from this head did not fix it")
        }
        Handoff::Decided(HandReason::BudgetSpent) => {
            format!("{stuck}, and the repairs of the day are spent")
        }
        Handoff::Decided(HandReason::LogUnreadable) => {
            format!("{stuck}; lineworker could not read the failed check's log")
        }
        Handoff::Decided(HandReason::TooManyFailures) => {
            format!("{stuck}; too many failed checks to repair automatically")
        }
        Handoff::Decided(HandReason::ModelDeclined) => {
            format!(
                "{stuck}; model repair is set up for this repository, but it did not take this pull request"
            )
        }
        Handoff::Decided(HandReason::RepairsOff) => {
            format!(
                "{stuck}; model repair is switched off for this repository because its attempts pushed nothing several times in a row (until a repair pushes or the owner resets it)"
            )
        }
        Handoff::Decided(HandReason::NoAutomaticFix) => {
            format!("{stuck}; lineworker cannot fix this itself yet")
        }
        Handoff::RepairUnavailable => {
            format!(
                "{stuck}; repairing it needs a model, and model repair is not set up for this repository ([repository.repair.model])"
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
    let quiet = match before_handover(pr, class, now, config) {
        BeforeHandover::HandOver => false,
        BeforeHandover::HandOverQuietly => true,
        BeforeHandover::Wait { .. } => return vec![],
        BeforeHandover::Offer => return offer(pr, class, &why, config, now),
    };
    let short = &pr.head[..pr.head.len().min(7)];
    // Collect owner-stage work for one interval digest. A fork's branch is nobody's here, so the
    // forge comment alone tells about it; an owner who got the offer is not told again.
    let digest_entry = config
        .notify
        .as_ref()
        .filter(|to| config.owner_digest && !quiet && !pr.from_fork(&to.repo))
        .map(|to| {
            let session = if pr.author_session.is_some() {
                "branch session wait expired"
            } else if pr.history.notified_author_at.is_some() {
                "previously notified branch session ended"
            } else {
                "no active branch session"
            };
            Write::OwnerDigest(crate::owner_digest::Entry {
                repo: to.repo.clone(),
                number: pr.number,
                class: class.slug().to_string(),
                session: session.to_string(),
                repair: why.clone(),
                link: pr.url.clone(),
            })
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
    // The pass collects owner-stage entries and sends one interval digest.
    if let Some(entry) = digest_entry {
        writes.insert(1, entry);
    }
    writes
}

/// Nobody works on the branch: the reason notice to the branch, which chappe offers to the
/// project's developers, then the record that starts the grace before the hand-over. The
/// notice is not required: one chappe refuses must not keep the hand-over back for ever.
fn offer(pr: &PullRequest, class: Class, why: &str, config: &Config, now: Time) -> Vec<Write> {
    let Some((to, grace)) = config.notify.as_ref().zip(config.offer_secs) else {
        return vec![];
    };
    // The hand-over comes after the grace and the quiet time, both counted from this offer.
    let quiet = config
        .handover_after_secs
        .map_or(now, |q| pr.head_pushed_at.max(now) + q);
    let until = clock((now + grace).max(quiet));
    offer_writes(pr, class, why, to, "hands it to a person", &until)
}

/// The offer of a stuck pull request that lineworker repairs with a model at `until` unless
/// somebody takes it (`repair_coordination = "ask"`): the same notice and `offered` record as
/// before a hand-over, so chappe's answer is recorded the same way.
pub(crate) fn offer_repair(
    pr: &PullRequest,
    class: Class,
    config: &Config,
    to: &NotifyTo,
    until: Time,
    now: Time,
) -> Vec<Write> {
    let (class, why) = stuck(pr, class, config, now);
    offer_writes(
        pr,
        class,
        &why,
        to,
        "repairs it with a model",
        &clock(until),
    )
}

fn offer_writes(
    pr: &PullRequest,
    class: Class,
    why: &str,
    to: &NotifyTo,
    doing: &str,
    until: &str,
) -> Vec<Write> {
    vec![
        Write::Notice {
            number: pr.number,
            notice: Notice {
                project: to.project.clone(),
                to: To::Branch(pr.head_branch.clone()),
                pull: format!("{}#{}", to.repo, pr.number),
                head: pr.head.clone(),
                reason: Reason::of(class),
                what: format!("pull request #{} {:?}: {why}", pr.number, title_of(pr)),
                why: format!(
                    "nobody works on its branch `{}`; lineworker {doing} at {until} unless a \
                     new push comes first",
                    pr.head_branch
                ),
                link: (!pr.url.is_empty()).then(|| pr.url.clone()),
            },
            required: false,
        },
        Write::Comment {
            number: pr.number,
            body: format!(
                "{}\n**lineworker** offered this pull request to whoever can take it (its author's session is asked to \
                 resume, or the project's developers are offered it), since nobody works on its \
                 branch ({why}). It {doing} at {until} unless a new push \
                 comes first.",
                marker("offered", &[("head", &pr.head), ("class", class.slug())]),
            ),
        },
    ]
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
        Write::Label { .. }
        | Write::Unlabel { .. }
        | Write::Comment { .. }
        | Write::Review { .. }
        | Write::ResolveThread { .. }
        | Write::Notice { .. }
        | Write::OwnerDigest(_) => return None,
    };
    Some(handoff(
        pr,
        class,
        Handoff::WriteFailed(error.to_string()),
        config,
        now,
    ))
}

/// The write that brings the owner label in line with what the forge shows: added when the pull
/// request is with a person and lacks it, removed when it has it and is not. No state is kept.
pub fn owner_label_write(pr: &PullRequest, config: &Config) -> Option<Write> {
    let has = pr.labels.contains(&config.label);
    let (number, label) = (pr.number, config.label.clone());
    match (crate::owner_stage::owner_stage(pr, config).is_some(), has) {
        (true, false) => Some(Write::Label { number, label }),
        (false, true) => Some(Write::Unlabel { number, label }),
        _ => None,
    }
}

fn quoted(names: &[String]) -> String {
    names
        .iter()
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// How a writer's error starts when the configuration, not the forge, is at fault (a label the
/// repository lacks and the token may not create): it is said once per repository and process,
/// not on every pass.
pub const CONFIG: &str = "config: ";

/// A writer's error for a problem of the configuration (see [`CONFIG`]).
pub fn config_problem(what: &str) -> String {
    format!("{CONFIG}{what}")
}

/// Performs the writes of one pull request in order, each part on its own: a line about each
/// (`did …`, `failed to …: why`) and the number of parts that failed without stopping the
/// rest. A label the forge refuses stops nothing; one the configuration lacks is a failure the
/// first time `reported` sees it for `repo` and a quiet line afterwards. A comment (the record
/// that keeps lineworker from repeating itself), a queue or a rerun that fails stops the writes
/// after it: the lines so far, the write and the error. A notice that did not reach the session
/// it was for stops the writes after it too (its record must not start a wait for nobody),
/// without failing. An offer that did not reach the developers is recorded as such in the
/// `offered` record after it (`to=owner`: chappe gave it to the owner; `to=none`: refused or told
/// before), so that the hand-over does not wait for nobody, nor tell the owner twice.
pub fn execute<'a>(
    writer: &dyn Writer,
    notifier: Option<&dyn Notifier>,
    reported: &crate::store::Reported,
    repo: &str,
    writes: &'a [Write],
) -> Result<Done, Refused<'a>> {
    let mut done = Vec::new();
    let mut failed = 0;
    // Where the last offer to a branch went, when not to the developers.
    let mut went: Option<&str> = None;
    for w in writes {
        let Write::Notice {
            notice, required, ..
        } = w
        else {
            let marked = match (w, went) {
                (Write::Comment { number, body }, Some(to))
                    if crate::markers::kind_of(body).as_deref() == Some("offered") =>
                {
                    Some(Write::Comment {
                        number: *number,
                        body: crate::markers::with_field(body, "to", to),
                    })
                }
                _ => None,
            };
            match (w, writer.write(repo, marked.as_ref().unwrap_or(w))) {
                (_, Ok(())) => done.push(format!("did {}", describe(w))),
                // Said the first time this process sees it for the repository, then quietly.
                (Write::Label { label, .. }, Err(e))
                    if e.starts_with(CONFIG) && !reported.first(&format!("{repo}: {e}")) =>
                {
                    done.push(format!(
                        "left out the label {label:?} (a configuration problem reported before)"
                    ));
                }
                (Write::Label { .. }, Err(e)) => {
                    failed += 1;
                    done.push(format!("failed to {}: {e}", describe(w)));
                }
                (_, Err(error)) => {
                    return Err(Refused {
                        done: (done, failed),
                        write: w,
                        error,
                    });
                }
            }
            continue;
        };
        let sent = match notifier
            .ok_or_else(|| "no notifier is configured".to_string())
            .and_then(|n| n.notice(notice))
        {
            Ok(sent) => sent,
            Err(e) if !required => {
                went = matches!(notice.to, To::Branch(_)).then_some("none");
                failed += 1;
                done.push(format!("failed to {}: {e}", describe(w)));
                continue;
            }
            Err(error) => {
                return Err(Refused {
                    done: (done, failed),
                    write: w,
                    error,
                });
            }
        };
        done.push(format!("did {} ({})", describe(w), sent.describe()));
        went = match (&notice.to, sent) {
            (To::Branch(_), Sent::Owner) => Some("owner"),
            (To::Branch(_), Sent::AlreadyTold | Sent::Nobody) => Some("none"),
            _ => None,
        };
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
        Write::Unlabel { label, .. } => format!("remove the label {label:?}"),
        Write::ResolveThread { .. } => "reply to and resolve a review thread".into(),
        Write::Review { comments, .. } => {
            format!("post a review with {} inline comment(s)", comments.len())
        }
        Write::Comment { body, .. } => format!(
            "comment {:?}",
            body.lines().nth(1).unwrap_or_default().trim()
        ),
        Write::Notice { notice, .. } => match &notice.to {
            To::Session(handle) => format!("tell its author's session {handle}"),
            To::Branch(branch) => format!("tell whoever works on {branch} (or the owner)"),
        },
        Write::OwnerDigest(entry) => {
            format!("add {}#{} to the owner digest", entry.repo, entry.number)
        }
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
/// whether a session works on its head branch. This is [`crate::pass::run`] with the writes done
/// in this process and no state kept.
pub fn run(
    forge: &dyn Forge,
    writer: &dyn Writer,
    notifier: Option<&dyn Notifier>,
    apply: bool,
    repo: &str,
    now: Time,
    config: &Config,
) -> Result<Outcome, String> {
    let executor = crate::executor::InProcess {
        writer,
        notifier,
        reported: crate::store::reported(),
        workspaces: None,
        runner: None,
        jobs: None,
    };
    crate::pass::run(
        forge,
        &executor,
        notifier,
        &crate::store::NoStore,
        apply,
        repo,
        now,
        config,
    )
}

#[cfg(test)]
#[path = "act_test.rs"]
mod tests;
