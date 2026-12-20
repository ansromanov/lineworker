//! What to do about one pull request, given its class and the state of the default branch.
//!
//! The order of action is: wait until it has been stuck long enough, leave everything while
//! the default branch is red, tell the author's session if it is working, do what needs no
//! model (queue, rerun an infrastructure failure), then repair, and hand to a person what
//! repair cannot fix or the budget does not allow.

use crate::classify::{Class, Rules, SkipReason, State, classify};
use crate::infra::InfraRules;
use crate::mainline::{DirectPushRules, MainState};
use crate::model::{CheckState, OfferWent, PullRequest, Queue, RemovalReason, Time};

const DAY: Time = 24 * 3600;

/// How long after a push a failed check waits for the required checks still queued or running.
const PENDING_CHECKS_WAIT_SECS: Time = 6 * 3600;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub rules: Rules,
    /// Direct pushes to the default branch that are not bypass merges.
    pub direct_pushes: DirectPushRules,
    /// What tells an infrastructure failure from a failure of the change.
    pub infrastructure: InfraRules,
    /// How long a pull request stays in one class, with no push or comment of its author,
    /// before lineworker acts.
    pub act_after_secs: Time,
    /// How long a green pull request nobody queued stays alone before it is queued; `None` is
    /// `act_after_secs`.
    pub not_queued_after_secs: Option<Time>,
    /// How long to wait for an author's working session after telling it.
    pub author_wait_secs: Time,
    /// Where notices about this repository go; `None` without a notifier.
    pub notify: Option<NotifyTo>,
    /// Repairs of one pull request within a day.
    pub max_repairs_per_day: usize,
    /// The label of a pull request handed to a person.
    pub label: String,
    /// Whether owner-stage work is collected into the owner digest (`[owner_digest] enabled`).
    pub owner_digest: bool,
    /// How the merge queue merges a pull request lineworker queues: `squash`, `merge` or
    /// `rebase`.
    pub merge_method: String,
    /// Whether lineworker may queue a green pull request at all (see `merge_queue` in the
    /// configuration); when not, a pull request nobody queued is handed to a person.
    pub queue_enabled: bool,
    /// The label that puts a pull request into a label queue (`merge_queue = "label"`); `None`
    /// for every other queue.
    pub queue_label: Option<String>,
    /// How long a pull request nobody works on is offered to the project's developers before
    /// it is handed to a person; `None` hands it over at once (no notifier that offers).
    pub offer_secs: Option<Time>,
    /// How long an offered pull request has no new push (counted from the later of its head's
    /// time and the offer) before it is handed to a person; `None` hands it over as soon as
    /// the offer allows.
    pub handover_after_secs: Option<Time>,
    /// Who may be working on a pull request before a model repair starts it, and how long each
    /// step waits (`repair_coordination` and its durations).
    pub coordination: crate::repair_coord::Coordination,
    /// Whether main-red hand-over and proposal work is enabled for this repository.
    pub main_red_enabled: bool,
    /// How long main-red waits before considering a repair proposal.
    pub main_red_wait_secs: Time,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            rules: Rules::default(),
            direct_pushes: DirectPushRules::default(),
            infrastructure: InfraRules::default(),
            act_after_secs: 10 * 60,
            not_queued_after_secs: None,
            author_wait_secs: 10 * 60,
            notify: None,
            max_repairs_per_day: 3,
            label: "needs-owner".into(),
            owner_digest: false,
            merge_method: "squash".into(),
            queue_enabled: true,
            queue_label: None,
            offer_secs: None,
            handover_after_secs: None,
            coordination: crate::repair_coord::Coordination::default(),
            main_red_enabled: false,
            main_red_wait_secs: 10 * 60,
        }
    }
}

/// The notifier's view of a repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotifyTo {
    /// The notifier's project (chappe's).
    pub project: String,
    /// `owner/name` of the repository, as the configuration names it.
    pub repo: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Tell the author's working session what is wrong and what lineworker will do itself
    /// (`then`) once the wait for the author is over.
    NotifyAuthor { class: Class, then: Box<Decision> },
    /// Put a green pull request into the merge queue.
    Queue,
    /// Rerun the checks that failed before the repository's own commands ran (every failed
    /// required check of the head).
    RerunInfrastructure { checks: Vec<String> },
    /// Merge the default branch into the pull request and resolve the conflict.
    RepairConflict,
    /// Fix what the failing check names.
    RepairFailure { class: Class },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitReason {
    /// Not stuck long enough, or its author pushed or commented recently.
    TooRecent,
    /// The author's session was told and has time to act.
    AuthorNotified,
    /// The default branch is red; `explained` when this pull request fails the same way.
    MainIsRed { explained: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandReason {
    /// A repair started from this head and did not push a fix.
    RepairFailed,
    /// The repairs allowed for a day are spent.
    BudgetSpent,
    /// lineworker cannot fix this itself in this version (unresolved review threads, a missing
    /// code review).
    NoAutomaticFix,
    /// Red checks with a model: the log of a failed check could not be read (none, empty, or
    /// a check with no log the forge keeps).
    LogUnreadable,
    /// Red checks with a model: more failed checks than one repair takes.
    TooManyFailures,
    /// The repository has a model repair set up, and it did not take this pull request.
    ModelDeclined,
    /// The circuit breaker switched model repair off for the repository: its attempts pushed
    /// nothing too often in a row.
    RepairsOff,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Skip(SkipReason),
    /// Nothing is wrong.
    Nothing,
    /// Only the review marker blocks this head: a notice to the branch at once, never the owner.
    AwaitingReview {
        target: crate::awaiting_review::Target,
    },
    Wait {
        class: Class,
        until: Option<Time>,
        why: WaitReason,
    },
    Act(Action),
    /// Give it to a person: one label, one comment, one message.
    HandToOwner {
        class: Class,
        why: HandReason,
    },
}

impl Decision {
    /// The class of the pull request for metrics: the class that made it stuck, `healthy` when
    /// nothing is wrong, `skipped` when lineworker stays away from it.
    pub fn class_label(&self) -> &'static str {
        match self {
            Decision::Skip(_) => "skipped",
            Decision::Nothing => "healthy",
            Decision::AwaitingReview { .. } => Class::AwaitingReview.slug(),
            Decision::Wait { class, .. } | Decision::HandToOwner { class, .. } => class.slug(),
            Decision::Act(a) => match a {
                Action::NotifyAuthor { class, .. } | Action::RepairFailure { class } => {
                    class.slug()
                }
                Action::Queue => Class::NotQueued.slug(),
                Action::RerunInfrastructure { .. } => Class::Red.slug(),
                Action::RepairConflict => Class::Conflict.slug(),
            },
        }
    }
}

pub fn decide(pr: &PullRequest, main: &MainState, now: Time, config: &Config) -> Decision {
    let (class, since) = match classify(pr, &config.rules) {
        State::Skip(reason) => return Decision::Skip(reason),
        State::Moving => return Decision::Nothing,
        State::Stuck { class, since } => (class, since),
    };

    // A red check beside checks still queued or running is not judged yet: a CI queue can be
    // long and a late result may change the picture. A check that is still pending long after the
    // push is stuck itself, so the wait is capped.
    if class == Class::Red
        && now - pr.head_pushed_at < PENDING_CHECKS_WAIT_SECS
        && pr
            .checks
            .iter()
            .any(|c| c.required && c.state == CheckState::Pending)
    {
        return Decision::Nothing;
    }

    if class == Class::AwaitingReview {
        return Decision::AwaitingReview {
            target: crate::awaiting_review::target(class).expect("awaiting-review has a target"),
        };
    }

    // Stuck long enough, and the author has not shown life since.
    let quiet_since = since
        .max(pr.head_pushed_at)
        .max(pr.last_author_comment_at.unwrap_or(Time::MIN));
    let wait = match class {
        Class::NotQueued => config
            .not_queued_after_secs
            .map(|wait| wait.max(config.act_after_secs))
            .unwrap_or(0),
        Class::Red | Class::RemovedFromQueue if infrastructure_rerun_checks(pr).is_some() => 0,
        _ => config.act_after_secs,
    };
    if now - quiet_since < wait {
        return Decision::Wait {
            class,
            until: Some(quiet_since + wait),
            why: WaitReason::TooRecent,
        };
    }

    // A queue failure that a later "main is fixed" explains is not this pull request's fault:
    // it goes back into the queue, once.
    let removed_failure = match &pr.queue {
        Queue::Removed {
            at,
            head,
            reason: RemovalReason::FailedCheck | RemovalReason::Other,
            failure,
        } if *head == pr.head => Some((*at, failure.as_ref())),
        _ => None,
    };

    if main.red.is_some() {
        return Decision::Wait {
            class,
            until: None,
            why: WaitReason::MainIsRed {
                explained: main.explains(removed_failure.and_then(|(_, f)| f)),
            },
        };
    }

    let alone = act_alone(
        pr,
        class,
        removed_failure.map(|(at, _)| at),
        main,
        now,
        config,
    );
    // A told author gets the time it was promised, even if its session went idle meanwhile.
    match pr.history.notified_author_at {
        Some(at) if at >= quiet_since => {
            if now - at < config.author_wait_secs {
                return Decision::Wait {
                    class,
                    until: Some(at + config.author_wait_secs),
                    why: WaitReason::AuthorNotified,
                };
            }
        }
        _ if pr.author_session.is_some() => {
            return Decision::Act(Action::NotifyAuthor {
                class,
                then: Box::new(alone),
            });
        }
        _ => {}
    }
    alone
}

/// What lineworker does about a stuck pull request itself, with no author to wait for.
fn act_alone(
    pr: &PullRequest,
    class: Class,
    removed_at: Option<Time>,
    main: &MainState,
    now: Time,
    config: &Config,
) -> Decision {
    match class {
        Class::NotQueued => Decision::Act(Action::Queue),
        Class::RemovedFromQueue => {
            if let (Some(removed_at), Some(cleared)) = (removed_at, main.red_cleared_at)
                && cleared > removed_at
            {
                return Decision::Act(Action::Queue);
            }
            repair_failure(pr, class, now, config)
        }
        Class::Red => repair_failure(pr, class, now, config),
        Class::UnresolvedThreads | Class::NotReviewed => Decision::HandToOwner {
            class,
            why: HandReason::NoAutomaticFix,
        },
        Class::AwaitingReview => Decision::AwaitingReview {
            target: crate::awaiting_review::Target::Coordinator,
        },
        Class::Conflict => match budget(pr, now, config) {
            Some(why) => Decision::HandToOwner { class, why },
            None => Decision::Act(Action::RepairConflict),
        },
    }
}

fn repair_failure(pr: &PullRequest, class: Class, now: Time, config: &Config) -> Decision {
    if let Some(checks) = infrastructure_rerun_checks(pr) {
        return Decision::Act(Action::RerunInfrastructure { checks });
    }
    match budget(pr, now, config) {
        Some(why) => Decision::HandToOwner { class, why },
        None => Decision::Act(Action::RepairFailure { class }),
    }
}

/// Failed required checks eligible for the one infrastructure rerun, if any.
fn infrastructure_rerun_checks(pr: &PullRequest) -> Option<Vec<String>> {
    let failed: Vec<_> = pr
        .checks
        .iter()
        .filter(|c| c.required && c.state == CheckState::Failure)
        .collect();
    (!pr.history.reruns.contains(&pr.head)
        && !failed.is_empty()
        && failed.iter().all(|c| c.infrastructure))
    .then(|| failed.iter().map(|c| c.name.clone()).collect())
}

/// What comes before a hand-over to a person.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeforeHandover {
    /// Nobody works on the branch and this head was not offered in this class: send the
    /// reason notice to the branch (chappe offers it to the project's developers) and record it.
    Offer,
    /// Offered; nothing until then (a push before it starts over). `for_push` when the grace
    /// is over (or the offer reached no developer) and the wait is the quiet time
    /// (`handover_after_secs`) for a push, not the developers' grace.
    Wait { until: Time, for_push: bool },
    /// Hand it over now: somebody works on the branch (told as before), the grace and the
    /// quiet time are over, or there is no offer (no notifier that offers, a fork's branch).
    HandOver,
    /// chappe gave the offer to the owner (no developer could take it) and the quiet time is
    /// over: hand it over now, with the comment and the label but no second notice to the owner.
    HandOverQuietly,
}

/// Whether a pull request in `class` that lineworker would hand to a person is first offered to
/// the project's developers. The grace counts from the offer's record of this head and class,
/// so a new head (a developer who took the offer pushed) or another class starts over.
///
/// An offered pull request is handed over only once it has had no new push for
/// `handover_after_secs`, counted from the later of its head's time and its first offer: the
/// developers often repair it hours later. A push gives a new head, which voids the offer's
/// records, so the offer and the quiet time start over.
pub fn before_handover(
    pr: &PullRequest,
    class: Class,
    now: Time,
    config: &Config,
) -> BeforeHandover {
    let (Some(grace), Some(to)) = (config.offer_secs, &config.notify) else {
        return BeforeHandover::HandOver;
    };
    if pr.author_session.is_some() || pr.from_fork(&to.repo) {
        return BeforeHandover::HandOver;
    }
    let offers = || {
        pr.history
            .offered
            .iter()
            .filter(|o| o.head == pr.head && o.class == class.slug())
    };
    let Some(first) = offers().map(|o| o.at).min() else {
        return BeforeHandover::Offer;
    };
    let then = if offers().any(|o| o.went == OfferWent::Owner) {
        BeforeHandover::HandOverQuietly
    } else if offers().any(|o| o.went == OfferWent::Nobody) {
        BeforeHandover::HandOver
    } else if now - first < grace {
        return BeforeHandover::Wait {
            until: first + grace,
            for_push: false,
        };
    } else {
        BeforeHandover::HandOver
    };
    let quiet_since = pr.head_pushed_at.max(first);
    match config.handover_after_secs {
        Some(quiet) if now - quiet_since < quiet => BeforeHandover::Wait {
            until: quiet_since + quiet,
            for_push: true,
        },
        _ => then,
    }
}

/// Why no repair may start, if it may not.
fn budget(pr: &PullRequest, now: Time, config: &Config) -> Option<HandReason> {
    let repairs = &pr.history.repairs;
    if repairs.iter().any(|r| r.from_head == pr.head) {
        return Some(HandReason::RepairFailed);
    }
    let today = repairs.iter().filter(|r| now - r.at < DAY).count();
    (today >= config.max_repairs_per_day).then_some(HandReason::BudgetSpent)
}

#[cfg(test)]
#[path = "decide_test.rs"]
mod tests;
