use super::*;
use crate::mainline::{RedMain, RedReason};
use crate::model::tests::{check, failure, pull};
use crate::model::{Mergeable, OfferWent, Offered, Repair};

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
fn awaiting_review_targets_coordinator_on_the_first_pass_even_when_main_is_red() {
    let mut pr = pull(T);
    pr.checks = vec![
        check("test", CheckState::Pending, None),
        check("code-review", CheckState::Failure, Some(T + 1)),
    ];
    let mut config = Config::default();
    config.rules.review_marker = Some("<!-- code-review: done -->".into());

    assert_eq!(
        decide(&pr, &red_main(None), T + 1, &config),
        Decision::AwaitingReview {
            target: crate::awaiting_review::Target::Coordinator,
        }
    );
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
        ..Default::default()
    }];
    assert!(matches!(
        decide_now(&pr, &MainState::default(), LATER),
        Decision::Act(Action::NotifyAuthor { then, .. })
            if matches!(*then, Decision::HandToOwner { .. })
    ));
}

#[test]
fn a_green_pull_request_nobody_queued_is_queued_on_the_next_pass() {
    let mut pr = pull(T);
    pr.queue = Queue::NotQueued;
    assert_eq!(
        decide_now(&pr, &MainState::default(), T + 60),
        Decision::Act(Action::Queue)
    );
}

#[test]
fn an_infrastructure_rerun_is_immediate_but_a_model_repair_keeps_the_quiet_window() {
    let mut pr = pull(T);
    let mut infra = check("test", CheckState::Failure, Some(T));
    infra.infrastructure = true;
    pr.checks = vec![infra];
    assert_eq!(
        decide_now(&pr, &MainState::default(), T + 1),
        Decision::Act(Action::RerunInfrastructure {
            checks: vec!["test".into()]
        })
    );

    let mut pr = pull(T);
    pr.queue = Queue::Removed {
        at: T,
        head: "h1".into(),
        reason: RemovalReason::FailedCheck,
        failure: None,
    };
    pr.checks = vec![{
        let mut check = check("test", CheckState::Failure, Some(T));
        check.infrastructure = true;
        check
    }];
    assert_eq!(
        decide_now(&pr, &MainState::default(), T + 1),
        Decision::Act(Action::RerunInfrastructure {
            checks: vec!["test".into()]
        })
    );

    let mut pr = pull(T);
    let mut infra = check("test", CheckState::Failure, Some(T + 1000));
    infra.infrastructure = true;
    pr.checks = vec![infra];
    pr.history.reruns.push("h1".into());
    assert_eq!(
        decide_now(&pr, &MainState::default(), T + 1300),
        Decision::Wait {
            class: Class::Red,
            until: Some(T + 1600),
            why: WaitReason::TooRecent
        }
    );

    let mut pr = pull(T);
    pr.checks = vec![check("test", CheckState::Failure, Some(T))];
    assert_eq!(
        decide_now(&pr, &MainState::default(), T + 300),
        Decision::Wait {
            class: Class::Red,
            until: Some(T + 600),
            why: WaitReason::TooRecent
        }
    );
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
        ..Default::default()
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
            until: LATER + 3600,
            for_push: false
        }
    );
    assert_eq!(
        step(&pr, LATER + 3599),
        BeforeHandover::Wait {
            until: LATER + 3600,
            for_push: false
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

const HOUR: Time = 3600;

/// Offers with a quiet time of four hours before the hand-over.
fn quiet() -> Config {
    Config {
        handover_after_secs: Some(4 * HOUR),
        ..offering()
    }
}

fn offered_to(pr: &mut PullRequest, went: OfferWent, at: Time) {
    offered(pr, "h1", Class::Conflict, at);
    pr.history.offered.last_mut().unwrap().went = went;
}

fn wait(until: Time, for_push: bool) -> BeforeHandover {
    BeforeHandover::Wait { until, for_push }
}

#[test]
fn an_offer_to_the_developers_is_handed_over_only_after_the_quiet_time() {
    let config = quiet();
    let mut pr = conflicting();
    let step = |pr: &PullRequest, now| before_handover(pr, Class::Conflict, now, &config);
    offered_to(&mut pr, OfferWent::Developers, LATER);
    // The grace runs: the developers have the offer.
    assert_eq!(step(&pr, LATER + 60), wait(LATER + HOUR, false));
    // The grace is over, but the quiet time counts from the offer: wait for a push.
    assert_eq!(step(&pr, LATER + HOUR), wait(LATER + 4 * HOUR, true));
    assert_eq!(
        step(&pr, LATER + 4 * HOUR - 1),
        wait(LATER + 4 * HOUR, true)
    );
    // Quiet long enough: hand it over.
    assert_eq!(step(&pr, LATER + 4 * HOUR), BeforeHandover::HandOver);
    assert_eq!(step(&pr, LATER + 9 * HOUR), BeforeHandover::HandOver);
}

#[test]
fn the_quiet_time_counts_from_the_later_of_the_push_and_the_offer() {
    let config = quiet();
    let mut pr = conflicting();
    offered_to(&mut pr, OfferWent::Developers, LATER);
    // A head committed after the offer was written (clocks differ): its time counts.
    pr.head_pushed_at = LATER + 2 * HOUR;
    let step = |now| before_handover(&pr, Class::Conflict, now, &config);
    assert_eq!(step(LATER + HOUR), wait(LATER + 6 * HOUR, true));
    assert_eq!(step(LATER + 6 * HOUR), BeforeHandover::HandOver);
    // The earliest offer of the head and class starts the quiet time.
    let mut twice = conflicting();
    offered_to(&mut twice, OfferWent::Developers, LATER + HOUR);
    offered_to(&mut twice, OfferWent::Developers, LATER);
    assert_eq!(
        before_handover(&twice, Class::Conflict, LATER + 2 * HOUR, &config),
        wait(LATER + 4 * HOUR, true)
    );
}

#[test]
fn an_offer_chappe_gave_to_the_owner_waits_for_the_quiet_time_and_then_goes_quietly() {
    let config = quiet();
    let mut pr = conflicting();
    offered_to(&mut pr, OfferWent::Owner, LATER);
    let step = |now| before_handover(&pr, Class::Conflict, now, &config);
    // The owner has the offer already: no hand-over (and no second notice) the next pass.
    assert_eq!(step(LATER + 7 * 60), wait(LATER + 4 * HOUR, true));
    // Still nobody pushed: the comment and the label, never a second notice.
    assert_eq!(step(LATER + 4 * HOUR), BeforeHandover::HandOverQuietly);
    assert_eq!(step(LATER + 9 * HOUR), BeforeHandover::HandOverQuietly);
}

#[test]
fn an_offer_that_reached_nobody_waits_for_the_quiet_time_and_then_goes_with_its_notice() {
    let config = quiet();
    let mut pr = conflicting();
    offered_to(&mut pr, OfferWent::Nobody, LATER);
    let step = |now| before_handover(&pr, Class::Conflict, now, &config);
    assert_eq!(step(LATER + 1), wait(LATER + 4 * HOUR, true));
    assert_eq!(step(LATER + 4 * HOUR), BeforeHandover::HandOver);
}

#[test]
fn a_new_push_after_the_offer_starts_over_with_a_new_offer() {
    let config = quiet();
    let mut pr = conflicting();
    offered_to(&mut pr, OfferWent::Owner, LATER);
    // A developer pushed: the new head voids the offer's records.
    pr.head = "h2".into();
    pr.head_pushed_at = LATER + HOUR;
    assert_eq!(
        before_handover(&pr, Class::Conflict, LATER + HOUR + 60, &config),
        BeforeHandover::Offer
    );
}

#[test]
fn without_a_quiet_time_the_hand_over_follows_the_offer_as_before() {
    let config = offering();
    assert_eq!(config.handover_after_secs, None);
    for (went, then) in [
        (OfferWent::Developers, BeforeHandover::HandOver),
        (OfferWent::Owner, BeforeHandover::HandOverQuietly),
        (OfferWent::Nobody, BeforeHandover::HandOver),
    ] {
        let mut pr = conflicting();
        offered_to(&mut pr, went, LATER);
        assert_eq!(
            before_handover(&pr, Class::Conflict, LATER + HOUR, &config),
            then,
            "{went:?}"
        );
    }
}

#[test]
fn a_session_on_the_branch_or_a_fork_hands_over_at_once_despite_the_quiet_time() {
    let config = quiet();
    let mut working = conflicting();
    working.author_session = Some("dev-2".into());
    offered_to(&mut working, OfferWent::Owner, LATER);
    assert_eq!(
        before_handover(&working, Class::Conflict, LATER + 1, &config),
        BeforeHandover::HandOver
    );
    let mut fork = conflicting();
    fork.head_repo = Some("someone/shop".into());
    assert_eq!(
        before_handover(&fork, Class::Conflict, LATER, &config),
        BeforeHandover::HandOver
    );
}

/// What reached the owner over a night of passes seven minutes apart: messages (the offer
/// chappe gave to the owner, a hand-over with its notice) and hand-overs of any kind.
#[derive(Debug, Default, PartialEq, Eq)]
struct Night {
    owner_messages: usize,
    hand_overs: usize,
}

/// Replays passes over one pull request that goes red at `T` with nobody on its branch; chappe
/// gives every offer to the owner. `push` is when a developer's push repairs it, if one does.
fn replay(config: &Config, push: Option<Time>) -> Night {
    let mut pr = conflicting();
    let mut night = Night::default();
    let mut now = LATER;
    while now < LATER + 12 * HOUR {
        if push.is_some_and(|at| now >= at) {
            // Repaired and green: not stuck, so nothing comes before a hand-over any more.
            break;
        }
        match before_handover(&pr, Class::Conflict, now, config) {
            BeforeHandover::Offer => {
                offered_to(&mut pr, OfferWent::Owner, now);
                night.owner_messages += 1;
            }
            BeforeHandover::Wait { .. } => {}
            BeforeHandover::HandOver => {
                night.owner_messages += 1;
                night.hand_overs += 1;
                break;
            }
            BeforeHandover::HandOverQuietly => {
                night.hand_overs += 1;
                break;
            }
        }
        now += 7 * 60;
    }
    night
}

#[test]
fn a_night_of_passes_tells_the_owner_once_and_hands_over_only_what_nobody_repairs() {
    let config = quiet();
    // Repaired by a push 40 minutes after the offer: the offer is all the owner heard.
    assert_eq!(
        replay(&config, Some(LATER + 40 * 60)),
        Night {
            owner_messages: 1,
            hand_overs: 0
        }
    );
    // Repaired three hours later, still within the quiet time: no hand-over either.
    assert_eq!(replay(&config, Some(LATER + 3 * HOUR)).hand_overs, 0);
    // Nobody repairs it: handed over after the quiet time, without a second message.
    assert_eq!(
        replay(&config, None),
        Night {
            owner_messages: 1,
            hand_overs: 1
        }
    );
    // Before this change the hand-over came the next pass, for a push 40 minutes later too.
    assert_eq!(
        replay(&offering(), Some(LATER + 40 * 60)),
        Night {
            owner_messages: 1,
            hand_overs: 1
        }
    );
}

#[test]
fn a_red_check_beside_running_checks_waits_until_they_finish_but_not_forever() {
    let mut pr = pull(T);
    pr.queue = Queue::NotQueued;
    pr.checks = vec![
        check("test", CheckState::Failure, Some(T + 100)),
        check("slow", CheckState::Pending, None),
    ];
    assert_eq!(
        decide_now(&pr, &MainState::default(), T + 3 * 3600),
        Decision::Nothing
    );
    assert!(!matches!(
        decide_now(&pr, &MainState::default(), T + 7 * 3600),
        Decision::Nothing
    ));
    pr.checks[1] = check("slow", CheckState::Success, Some(T + 900));
    assert!(!matches!(
        decide_now(&pr, &MainState::default(), T + 3 * 3600),
        Decision::Nothing
    ));
}

#[test]
fn an_explicit_short_not_queued_wait_keeps_the_global_minimum() {
    let mut pr = pull(T);
    pr.queue = Queue::NotQueued;
    let config = Config {
        not_queued_after_secs: Some(300),
        ..Config::default()
    };
    assert_eq!(
        decide(&pr, &MainState::default(), T + 600, &config),
        Decision::Wait {
            class: Class::NotQueued,
            until: Some(T + 660),
            why: WaitReason::TooRecent
        }
    );
}

#[test]
fn a_green_pull_request_nobody_queued_waits_for_not_queued_secs() {
    let mut pr = pull(T);
    pr.queue = Queue::NotQueued;
    let config = Config {
        not_queued_after_secs: Some(3600),
        ..Config::default()
    };
    assert!(matches!(
        decide(&pr, &MainState::default(), T + 1800, &config),
        Decision::Wait { class: Class::NotQueued, until: Some(u), .. } if u == T + 3660
    ));
    assert!(matches!(
        decide(&pr, &MainState::default(), T + 3800, &config),
        Decision::Act(Action::Queue)
    ));
}
