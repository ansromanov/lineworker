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
    /// How long to wait for an author's working session after telling it.
    pub author_wait_secs: Time,
    /// Where notices about this repository go; `None` without a notifier.
    pub notify: Option<NotifyTo>,
    /// Repairs of one pull request within a day.
    pub max_repairs_per_day: usize,
    /// The label of a pull request handed to a person.
    pub label: String,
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
}

impl Default for Config {
    fn default() -> Config {
        Config {
            rules: Rules::default(),
            direct_pushes: DirectPushRules::default(),
            infrastructure: InfraRules::default(),
            act_after_secs: 10 * 60,
            author_wait_secs: 10 * 60,
            notify: None,
            max_repairs_per_day: 3,
            label: "lineworker: needs a person".into(),
            merge_method: "squash".into(),
            queue_enabled: true,
            queue_label: None,
            offer_secs: None,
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Skip(SkipReason),
    /// Nothing is wrong.
    Nothing,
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

    // Stuck long enough, and the author has not shown life since.
    let quiet_since = since
        .max(pr.head_pushed_at)
        .max(pr.last_author_comment_at.unwrap_or(Time::MIN));
    if now - quiet_since < config.act_after_secs {
        return Decision::Wait {
            class,
            until: Some(quiet_since + config.act_after_secs),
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
        Class::Conflict => match budget(pr, now, config) {
            Some(why) => Decision::HandToOwner { class, why },
            None => Decision::Act(Action::RepairConflict),
        },
    }
}

fn repair_failure(pr: &PullRequest, class: Class, now: Time, config: &Config) -> Decision {
    // An infrastructure failure gets one rerun per head, without a model; only when every
    // failed required check is one, since a rerun cannot fix a failure of the change.
    let failed: Vec<_> = pr
        .checks
        .iter()
        .filter(|c| c.required && c.state == CheckState::Failure)
        .collect();
    if !pr.history.reruns.contains(&pr.head)
        && !failed.is_empty()
        && failed.iter().all(|c| c.infrastructure)
    {
        return Decision::Act(Action::RerunInfrastructure {
            checks: failed.iter().map(|c| c.name.clone()).collect(),
        });
    }
    match budget(pr, now, config) {
        Some(why) => Decision::HandToOwner { class, why },
        None => Decision::Act(Action::RepairFailure { class }),
    }
}

/// What comes before a hand-over to a person.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeforeHandover {
    /// Nobody works on the branch and this head was not offered in this class: send the
    /// reason notice to the branch (chappe offers it to the project's developers) and record it.
    Offer,
    /// Offered; the developers have until then (a push before it starts over).
    Wait { until: Time },
    /// Hand it over now: somebody works on the branch (told as before), the grace is over, or
    /// there is no offer (no notifier that offers, a fork's branch).
    HandOver,
    /// chappe gave the offer to the owner (no developer could take it): hand it over now, with
    /// the comment and the label but no second notice to the owner.
    HandOverQuietly,
}

/// Whether a pull request in `class` that lineworker would hand to a person is first offered to
/// the project's developers. The grace counts from the offer's record of this head and class,
/// so a new head (a developer who took the offer pushed) or another class starts over.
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
    if offers().any(|o| o.went == OfferWent::Owner) {
        return BeforeHandover::HandOverQuietly;
    }
    if offers().any(|o| o.went == OfferWent::Nobody) {
        return BeforeHandover::HandOver;
    }
    match offers().map(|o| o.at).min() {
        None => BeforeHandover::Offer,
        Some(at) if now - at < grace => BeforeHandover::Wait { until: at + grace },
        Some(_) => BeforeHandover::HandOver,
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
mod tests {
    use super::*;
    use crate::mainline::{RedMain, RedReason};
    use crate::model::tests::{check, failure, pull};
    use crate::model::{Mergeable, Offered, Repair};

    const T: Time = 1_800_000_000;
    const LATER: Time = T + 3600;

    fn decide_now(pr: &PullRequest, main: &MainState, now: Time) -> Decision {
        let mut config = Config::default();
        config.rules.review_bots = vec!["kilo-code-bot".into()];
        decide(pr, main, now, &config)
    }

    fn conflicting() -> PullRequest {
        let mut pr = pull(T);
        pr.mergeable = Mergeable::Conflict;
        pr
    }

    fn red_main(failed: Option<&str>) -> MainState {
        MainState {
            red: Some(RedMain {
                reason: RedReason::SameFailureAcrossBatches,
                failure: failed.map(|e| failure("test", e)),
                since: T,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn skipped_and_moving_pull_requests_are_left_alone() {
        let mut pr = pull(T);
        assert_eq!(
            decide_now(&pr, &MainState::default(), LATER),
            Decision::Nothing
        );
        pr.draft = true;
        assert_eq!(
            decide_now(&pr, &MainState::default(), LATER),
            Decision::Skip(SkipReason::Draft)
        );
    }

    #[test]
    fn nothing_happens_before_the_pull_request_was_stuck_long_enough() {
        let pr = conflicting();
        assert_eq!(
            decide_now(&pr, &MainState::default(), T + 300),
            Decision::Wait {
                class: Class::Conflict,
                until: Some(T + 600),
                why: WaitReason::TooRecent
            }
        );
        // A comment of the author restarts the wait.
        let mut pr = conflicting();
        pr.last_author_comment_at = Some(LATER - 60);
        assert!(matches!(
            decide_now(&pr, &MainState::default(), LATER),
            Decision::Wait {
                why: WaitReason::TooRecent,
                ..
            }
        ));
    }

    #[test]
    fn a_stuck_conflict_is_repaired() {
        assert_eq!(
            decide_now(&conflicting(), &MainState::default(), LATER),
            Decision::Act(Action::RepairConflict)
        );
    }

    #[test]
    fn a_red_default_branch_stops_every_repair_and_says_whose_failure_it_is() {
        assert_eq!(
            decide_now(&conflicting(), &red_main(Some("boom")), LATER),
            Decision::Wait {
                class: Class::Conflict,
                until: None,
                why: WaitReason::MainIsRed { explained: false }
            }
        );
        let mut pr = pull(T);
        pr.queue = Queue::Removed {
            at: T + 100,
            head: "h1".into(),
            reason: RemovalReason::FailedCheck,
            failure: Some(failure("test", "boom")),
        };
        assert_eq!(
            decide_now(&pr, &red_main(Some("boom")), LATER),
            Decision::Wait {
                class: Class::RemovedFromQueue,
                until: None,
                why: WaitReason::MainIsRed { explained: true }
            }
        );
    }

    #[test]
    fn a_working_author_is_told_first_and_given_time() {
        let mut pr = conflicting();
        pr.author_session = Some("dev-2".into());
        // The notice says what lineworker will do itself once the wait is over.
        assert_eq!(
            decide_now(&pr, &MainState::default(), LATER),
            Decision::Act(Action::NotifyAuthor {
                class: Class::Conflict,
                then: Box::new(Decision::Act(Action::RepairConflict)),
            })
        );
        pr.history.notified_author_at = Some(LATER);
        assert_eq!(
            decide_now(&pr, &MainState::default(), LATER + 60),
            Decision::Wait {
                class: Class::Conflict,
                until: Some(LATER + 600),
                why: WaitReason::AuthorNotified
            }
        );
        // The author did nothing in time: lineworker acts.
        assert_eq!(
            decide_now(&pr, &MainState::default(), LATER + 601),
            Decision::Act(Action::RepairConflict)
        );
        // A session that went idle after it was told still gets the time it was promised.
        let mut idle = pr.clone();
        idle.author_session = None;
        assert!(matches!(
            decide_now(&idle, &MainState::default(), LATER + 60),
            Decision::Wait {
                why: WaitReason::AuthorNotified,
                ..
            }
        ));
        // An idle author is not waited for.
        let mut pr = conflicting();
        pr.author_session = None;
        assert_eq!(
            decide_now(&pr, &MainState::default(), LATER),
            Decision::Act(Action::RepairConflict)
        );
        // A hand-over is announced as one too.
        let mut pr = pull(T);
        pr.author_session = Some("dev-2".into());
        pr.review_threads = vec![crate::model::ReviewThread {
            author: "kilo-code-bot".into(),
            resolved: false,
            created_at: None,
        }];
        assert!(matches!(
            decide_now(&pr, &MainState::default(), LATER),
            Decision::Act(Action::NotifyAuthor { then, .. })
                if matches!(*then, Decision::HandToOwner { .. })
        ));
    }

    #[test]
    fn a_green_pull_request_that_nobody_queued_is_queued() {
        let mut pr = pull(T);
        pr.queue = Queue::NotQueued;
        assert_eq!(
            decide_now(&pr, &MainState::default(), LATER),
            Decision::Act(Action::Queue)
        );
    }

    #[test]
    fn a_head_the_queue_rejected_is_not_queued_again_unless_main_was_fixed_since() {
        let mut pr = pull(T);
        pr.queue = Queue::Removed {
            at: T + 100,
            head: "h1".into(),
            reason: RemovalReason::FailedCheck,
            failure: Some(failure("test", "boom")),
        };
        // The loop of putting the same head back is broken: it is repaired instead.
        assert_eq!(
            decide_now(&pr, &MainState::default(), LATER),
            Decision::Act(Action::RepairFailure {
                class: Class::RemovedFromQueue
            })
        );
        let fixed = MainState {
            red_cleared_at: Some(T + 200),
            ..Default::default()
        };
        assert_eq!(decide_now(&pr, &fixed, LATER), Decision::Act(Action::Queue));
        let fixed_before = MainState {
            red_cleared_at: Some(T + 50),
            ..Default::default()
        };
        assert_eq!(
            decide_now(&pr, &fixed_before, LATER),
            Decision::Act(Action::RepairFailure {
                class: Class::RemovedFromQueue
            })
        );
    }

    #[test]
    fn an_infrastructure_failure_is_rerun_once_then_repaired() {
        let mut pr = pull(T);
        pr.queue = Queue::NotQueued;
        let mut flaky = check("test", CheckState::Failure, Some(T + 100));
        flaky.infrastructure = true;
        pr.checks = vec![flaky];
        assert_eq!(
            decide_now(&pr, &MainState::default(), LATER),
            Decision::Act(Action::RerunInfrastructure {
                checks: vec!["test".into()]
            })
        );
        pr.history.reruns.push("h1".into());
        assert_eq!(
            decide_now(&pr, &MainState::default(), LATER),
            Decision::Act(Action::RepairFailure { class: Class::Red })
        );
        // Every failed check is rerun, not only the first.
        let mut pr = pull(T);
        pr.queue = Queue::NotQueued;
        let mut lost = check("test", CheckState::Failure, Some(T + 100));
        lost.infrastructure = true;
        let mut also = lost.clone();
        also.name = "build".into();
        pr.checks = vec![lost, also];
        assert_eq!(
            decide_now(&pr, &MainState::default(), LATER),
            Decision::Act(Action::RerunInfrastructure {
                checks: vec!["test".into(), "build".into()]
            })
        );
        // Next to a failure of the change, a rerun would not help.
        let mut pr = pull(T);
        pr.queue = Queue::NotQueued;
        let mut flaky = check("test", CheckState::Failure, Some(T + 100));
        flaky.infrastructure = true;
        pr.checks = vec![flaky, check("lint", CheckState::Failure, Some(T + 100))];
        assert_eq!(
            decide_now(&pr, &MainState::default(), LATER),
            Decision::Act(Action::RepairFailure { class: Class::Red })
        );
    }

    #[test]
    fn a_failed_repair_or_a_spent_budget_goes_to_the_owner() {
        let mut pr = conflicting();
        pr.history.repairs.push(Repair {
            at: T + 700,
            from_head: "h1".into(),
            pushed_head: None,
            why: None,
        });
        assert_eq!(
            decide_now(&pr, &MainState::default(), LATER),
            Decision::HandToOwner {
                class: Class::Conflict,
                why: HandReason::RepairFailed
            }
        );

        let mut pr = conflicting();
        pr.head = "h4".into();
        for (i, head) in ["h1", "h2", "h3"].iter().enumerate() {
            pr.history.repairs.push(Repair {
                at: LATER - 3000 + i as Time,
                from_head: head.to_string(),
                pushed_head: Some(format!("{head}+fix")),
                why: None,
            });
        }
        assert_eq!(
            decide_now(&pr, &MainState::default(), LATER),
            Decision::HandToOwner {
                class: Class::Conflict,
                why: HandReason::BudgetSpent
            }
        );
        // A day later the budget is back.
        assert_eq!(
            decide_now(&pr, &MainState::default(), LATER + DAY),
            Decision::Act(Action::RepairConflict)
        );
    }

    #[test]
    fn threads_and_a_missing_review_go_to_a_person() {
        let mut pr = pull(T);
        pr.review_threads = vec![crate::model::ReviewThread {
            author: "kilo-code-bot".into(),
            resolved: false,
            created_at: None,
        }];
        assert_eq!(
            decide_now(&pr, &MainState::default(), LATER),
            Decision::HandToOwner {
                class: Class::UnresolvedThreads,
                why: HandReason::NoAutomaticFix
            }
        );
    }

    fn offering() -> Config {
        Config {
            notify: Some(NotifyTo {
                project: "shop".into(),
                repo: "acme/shop".into(),
            }),
            offer_secs: Some(3600),
            ..Config::default()
        }
    }

    fn offered(pr: &mut PullRequest, head: &str, class: Class, at: Time) {
        pr.history.offered.push(Offered {
            head: head.into(),
            class: class.slug().into(),
            at,
            went: crate::model::OfferWent::Developers,
        });
    }

    #[test]
    fn nobody_on_the_branch_gets_the_offer_first_and_the_hand_over_only_after_the_grace() {
        let config = offering();
        let mut pr = conflicting();
        let step = |pr: &PullRequest, now| before_handover(pr, Class::Conflict, now, &config);
        assert_eq!(step(&pr, LATER), BeforeHandover::Offer);
        // Offered once: the clock starts at the offer's record, and nothing is sent again.
        offered(&mut pr, "h1", Class::Conflict, LATER);
        assert_eq!(
            step(&pr, LATER + 60),
            BeforeHandover::Wait {
                until: LATER + 3600
            }
        );
        assert_eq!(
            step(&pr, LATER + 3599),
            BeforeHandover::Wait {
                until: LATER + 3600
            }
        );
        // The grace is over with the same head still stuck: hand it over.
        assert_eq!(step(&pr, LATER + 3600), BeforeHandover::HandOver);
    }

    #[test]
    fn a_new_head_or_another_class_starts_the_offer_over() {
        let config = offering();
        let mut pr = conflicting();
        // A taken offer pushes a commit: the old head's offer does not count.
        offered(&mut pr, "h0", Class::Conflict, T);
        assert_eq!(
            before_handover(&pr, Class::Conflict, LATER, &config),
            BeforeHandover::Offer
        );
        offered(&mut pr, "h1", Class::Conflict, LATER);
        assert_eq!(
            before_handover(&pr, Class::UnresolvedThreads, LATER + 60, &config),
            BeforeHandover::Offer
        );
    }

    #[test]
    fn a_session_on_the_branch_a_fork_or_no_offer_hands_over_as_before() {
        let config = offering();
        let mut working = conflicting();
        working.author_session = Some("dev-2".into());
        assert_eq!(
            before_handover(&working, Class::Conflict, LATER, &config),
            BeforeHandover::HandOver
        );
        let mut fork = conflicting();
        fork.head_repo = Some("someone/shop".into());
        assert_eq!(
            before_handover(&fork, Class::Conflict, LATER, &config),
            BeforeHandover::HandOver
        );
        // Without a notifier that offers (none, a webhook) or with the offer turned off.
        let off = Config {
            offer_secs: None,
            ..offering()
        };
        assert_eq!(
            before_handover(&conflicting(), Class::Conflict, LATER, &off),
            BeforeHandover::HandOver
        );
        assert_eq!(
            before_handover(&conflicting(), Class::Conflict, LATER, &Config::default()),
            BeforeHandover::HandOver
        );
    }

    #[test]
    fn an_offer_chappe_gave_to_the_owner_is_handed_over_at_once_without_a_second_notice() {
        let config = offering();
        let mut pr = conflicting();
        offered(&mut pr, "h1", Class::Conflict, LATER);
        pr.history.offered[0].went = crate::model::OfferWent::Owner;
        // No developer could take it: the owner has it already, so no grace and no notice.
        assert_eq!(
            before_handover(&pr, Class::Conflict, LATER + 1, &config),
            BeforeHandover::HandOverQuietly
        );
        // Only for that head and class.
        assert_eq!(
            before_handover(&pr, Class::UnresolvedThreads, LATER + 1, &config),
            BeforeHandover::Offer
        );
    }

    #[test]
    fn an_offer_that_reached_nobody_is_handed_over_at_once_with_its_notice() {
        // chappe had told this head and reason before (to the author's session: the same key),
        // or refused it: no developer got an offer, so there is nothing to wait for.
        let config = offering();
        let mut pr = conflicting();
        offered(&mut pr, "h1", Class::Conflict, LATER);
        pr.history.offered[0].went = crate::model::OfferWent::Nobody;
        assert_eq!(
            before_handover(&pr, Class::Conflict, LATER + 1, &config),
            BeforeHandover::HandOver
        );
    }
}
