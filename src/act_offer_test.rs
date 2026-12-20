//! Tests of the offer before a hand-over: when nobody works on the branch, the reason notice
//! goes to the branch first (chappe offers it to the project's developers), and the hand-over
//! follows only after the grace with the same head still stuck.

use super::*;
use crate::model::Offered;

fn offering() -> Config {
    Config {
        offer_secs: Some(3600),
        ..notifying()
    }
}

fn plan_offering(pr: &PullRequest, now: Time) -> Vec<Write> {
    let config = offering();
    let decision = decide(pr, &Default::default(), now, &config);
    plan(pr, &decision, ALL, &config, now)
}

fn offered_at(pr: &mut PullRequest, at: Time) {
    pr.history.offered.push(Offered {
        head: pr.head.clone(),
        class: "conflict".into(),
        at,
        went: crate::model::OfferWent::Developers,
    });
}

#[test]
fn nobody_on_the_branch_gets_the_reason_notice_first_and_no_label() {
    let mut pr = conflict();
    pr.url = "https://github.com/acme/shop/pull/7".into();
    let writes = plan_offering(&pr, LATER);
    assert_eq!(writes.len(), 2, "{writes:?}");
    let Write::Notice {
        notice, required, ..
    } = &writes[0]
    else {
        panic!("{writes:?}")
    };
    // The ordinary reason, to the branch: chappe offers it to the project's developers.
    assert_eq!(notice.to, To::Branch("fix/something".into()));
    assert_eq!(notice.reason, Reason::NotMerging);
    assert_eq!(notice.head, "h1");
    assert_eq!(notice.pull, "acme/shop#7");
    assert!(notice.what.contains("conflict for 2 h"), "{}", notice.what);
    assert!(
        notice.why.contains("nobody works on its branch"),
        "{}",
        notice.why
    );
    // A refused offer must not keep the hand-over back for ever.
    assert!(!required);
    // Then the record that starts the clock.
    let body = comment_of(&writes);
    assert!(
        body.starts_with("<!-- lineworker: offered head=h1 class=conflict -->"),
        "{body}"
    );
    assert!(!writes.iter().any(|w| matches!(w, Write::Label { .. })));
}

#[test]
fn the_offer_says_the_reason_of_its_class() {
    let mut red = pull(T);
    red.checks = vec![check("test", CheckState::Failure, Some(T + 100))];
    red.queue = Queue::NotQueued;
    let writes = plan_offering(&red, LATER);
    let Some(Write::Notice { notice, .. }) = writes.first() else {
        panic!("{writes:?}")
    };
    assert_eq!(notice.reason, Reason::ChecksRed);
}

#[test]
fn the_offer_is_sent_once_per_head_and_the_hand_over_follows_after_the_grace() {
    let mut pr = conflict();
    offered_at(&mut pr, LATER);
    // Not on every pass.
    assert_eq!(plan_offering(&pr, LATER + 600), vec![]);
    // The grace is over with the same head: the hand-over of before.
    let writes = plan_offering(&pr, LATER + 3600);
    assert_eq!(writes.len(), 3, "{writes:?}");
    assert!(comment_of(&writes).contains("needs a person"));
    assert!(matches!(&writes[1], Write::OwnerDigest(entry) if entry.number == 7));
    assert!(matches!(writes[2], Write::Label { .. }));
}

#[test]
fn a_new_head_starts_the_offer_over() {
    let mut pr = conflict();
    offered_at(&mut pr, T);
    pr.head = "h2".into();
    let writes = plan_offering(&pr, LATER);
    assert!(
        comment_of(&writes).contains("offered head=h2"),
        "{writes:?}"
    );
}

#[test]
fn a_session_on_the_branch_is_told_and_handed_over_as_before() {
    let config = offering();
    let pr = conflict_of_a_working_author();
    let decision = decide(&pr, &Default::default(), LATER, &config);
    let writes = plan(&pr, &decision, ALL, &config, LATER);
    let Write::Notice { notice, .. } = &writes[0] else {
        panic!("{writes:?}")
    };
    assert_eq!(notice.to, To::Session("dev-2".into()));
    assert!(notice.why.contains("hand it to a person"), "{}", notice.why);
    // Its wait over: handed over at once, no offer.
    let mut told = pr.clone();
    told.history.notified_author_at = Some(LATER);
    let now = LATER + 601;
    let decision = decide(&told, &Default::default(), now, &config);
    let writes = plan(&told, &decision, ALL, &config, now);
    assert!(comment_of(&writes).contains("needs a person"), "{writes:?}");
}

fn run_offering(bus: &Bus, pulls: Vec<PullRequest>, now: Time) -> (Fake, Outcome) {
    let writer = Fake::default();
    let out = run(
        &repo(pulls),
        &writer,
        Some(bus),
        true,
        "acme/shop",
        now,
        &offering(),
    )
    .unwrap();
    (writer, out)
}

#[test]
fn a_pass_offers_once_then_waits_then_hands_over() {
    let bus = Bus::with(Ok(None), Sent::Developers);
    let (writer, out) = run_offering(&bus, vec![conflict()], LATER);
    assert_eq!(bus.sent.borrow().len(), 1, "{}", out.report);
    assert_eq!(bus.sent.borrow()[0].reason, Reason::NotMerging);
    assert!(
        out.report.contains("offered to the project's developers"),
        "{}",
        out.report
    );
    assert_eq!(writer.done.borrow().len(), 1, "{}", out.report);
    assert_eq!(out.failures, 0);
    // The next pass reads the record back: nothing is sent or written.
    let mut pr = conflict();
    offered_at(&mut pr, LATER);
    let (writer, out) = run_offering(&bus, vec![pr.clone()], LATER + 300);
    assert_eq!(bus.sent.borrow().len(), 1, "{}", out.report);
    assert!(writer.done.borrow().is_empty());
    // After the grace: the hand-over.
    let (writer, out) = run_offering(&bus, vec![pr], LATER + 3600);
    assert_eq!(bus.sent.borrow().len(), 1, "{}", out.report);
    assert!(matches!(writer.done.borrow()[1], Write::Label { .. }));
}

#[test]
fn an_offer_chappe_refused_or_had_told_before_is_handed_over_without_a_wait() {
    // chappe keys a steward's notice by pull request, head and reason, the same key as the
    // notice to the author's session: told before, no developer got the offer. Refused: neither.
    for refuse in [false, true] {
        let mut bus = Bus::with(Ok(None), Sent::AlreadyTold);
        if refuse {
            bus.refuse = Some("chappe: HTTP 400".into());
        }
        let (writer, out) = run_offering(&bus, vec![conflict()], LATER);
        assert_eq!(out.failures, usize::from(refuse), "{}", out.report);
        let history = read_back(&writer, LATER);
        assert_eq!(history.offered[0].went, crate::model::OfferWent::Nobody);
        // The next pass: the hand-over of before is queued for the owner digest.
        let mut pr = conflict();
        pr.history = history;
        let (writer, out) = run_offering(&bus, vec![pr], LATER + 300);
        assert_eq!(bus.sent.borrow().len(), 1, "{}", out.report);
        assert!(matches!(writer.done.borrow()[1], Write::Label { .. }));
    }
}

#[test]
fn an_offer_the_owner_already_got_is_handed_over_at_once_without_a_notice() {
    let mut pr = conflict();
    offered_at(&mut pr, LATER);
    pr.history.offered[0].went = crate::model::OfferWent::Owner;
    let writes = plan_offering(&pr, LATER + 60);
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert!(comment_of(&writes).contains("needs a person"));
    assert!(matches!(writes[1], Write::Label { .. }));
}

/// The history the forge would read back from what `writer` wrote.
fn read_back(writer: &Fake, at: Time) -> crate::model::History {
    let bodies: Vec<String> = writer
        .done
        .borrow()
        .iter()
        .filter_map(|w| match w {
            Write::Comment { body, .. } => Some(body.clone()),
            _ => None,
        })
        .collect();
    crate::markers::history(bodies.iter().map(|b| (b.as_str(), at)))
}

#[test]
fn an_offer_chappe_gives_to_the_owner_is_recorded_and_then_handed_over_quietly() {
    // No developer to offer it to: chappe routes the notice to the owner.
    let bus = Bus::with(Ok(None), Sent::Owner);
    let (writer, out) = run_offering(&bus, vec![conflict()], LATER);
    assert_eq!(bus.sent.borrow().len(), 1, "{}", out.report);
    let history = read_back(&writer, LATER);
    assert_eq!(
        history.offered[0].went,
        crate::model::OfferWent::Owner,
        "{:?}",
        writer.done.borrow()
    );
    // The next pass hands it over at once: the comment and the label, no second notice.
    let mut pr = conflict();
    pr.history = history;
    let (writer, out) = run_offering(&bus, vec![pr], LATER + 300);
    assert_eq!(bus.sent.borrow().len(), 1, "{}", out.report);
    let done = writer.done.borrow();
    assert_eq!(done.len(), 2, "{}", out.report);
    assert!(comment_of(&done).contains("needs a person"));
    assert!(matches!(done[1], Write::Label { .. }));
}

#[test]
fn an_offer_to_the_developers_is_recorded_as_such_and_waits() {
    let bus = Bus::with(Ok(None), Sent::Developers);
    let (writer, _) = run_offering(&bus, vec![conflict()], LATER);
    let history = read_back(&writer, LATER);
    assert_eq!(history.offered[0].went, crate::model::OfferWent::Developers);
    let mut pr = conflict();
    pr.history = history;
    let (writer, _) = run_offering(&bus, vec![pr], LATER + 300);
    assert!(writer.done.borrow().is_empty());
    assert_eq!(bus.sent.borrow().len(), 1);
}

#[test]
fn an_offer_chappe_answers_with_a_dormant_session_waits_like_one_to_the_developers() {
    let bus = Bus::with(Ok(None), Sent::Dormant);
    let (writer, out) = run_offering(&bus, vec![conflict()], LATER);
    assert!(
        out.report.contains("its session was asked to resume"),
        "{}",
        out.report
    );
    let history = read_back(&writer, LATER);
    assert_eq!(history.offered.len(), 1);
    // The grace still runs: nothing is handed over soon after, and nothing is sent twice.
    let mut pr = conflict();
    pr.history = history;
    let (writer, _) = run_offering(&bus, vec![pr], LATER + 300);
    assert!(writer.done.borrow().is_empty());
    assert_eq!(bus.sent.borrow().len(), 1);
}

fn plan_quiet(pr: &PullRequest, now: Time) -> Vec<Write> {
    let config = Config {
        handover_after_secs: Some(4 * 3600),
        ..offering()
    };
    let decision = decide(pr, &Default::default(), now, &config);
    plan(pr, &decision, ALL, &config, now)
}

#[test]
fn with_a_quiet_time_the_offer_names_its_end_and_the_owner_hears_nothing_more_until_then() {
    let pr = conflict();
    let writes = plan_quiet(&pr, LATER);
    let end = crate::time::clock(LATER + 4 * 3600);
    let Write::Notice { notice, .. } = &writes[0] else {
        panic!("{writes:?}")
    };
    assert!(notice.why.contains(&end), "{}", notice.why);
    assert!(comment_of(&writes).contains(&end), "{writes:?}");
    // chappe gave it to the owner: nothing the next passes, nor after the grace.
    let mut pr = conflict();
    offered_at(&mut pr, LATER);
    pr.history.offered[0].went = crate::model::OfferWent::Owner;
    assert_eq!(plan_quiet(&pr, LATER + 420), vec![]);
    assert_eq!(plan_quiet(&pr, LATER + 3600), vec![]);
    // Still no push after the quiet time: the comment and the label, no second notice.
    let writes = plan_quiet(&pr, LATER + 4 * 3600);
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert!(comment_of(&writes).contains("needs a person"));
    assert!(!writes.iter().any(|w| matches!(w, Write::Notice { .. })));
}

// ------------------------------------------------------------------ awaiting review

const MARKER: &str = "<!-- code-review: done -->";

fn awaiting() -> PullRequest {
    let mut pr = pull(T);
    pr.head_branch = "feat/x".into();
    pr.url = "https://github.com/acme/shop/pull/7".into();
    pr.checks = vec![
        check("test", CheckState::Success, Some(T + 60)),
        check("code-review", CheckState::Failure, Some(T + 70)),
    ];
    pr
}

fn plan_awaiting(pr: &PullRequest, now: Time) -> Vec<Write> {
    let mut config = notifying();
    config.rules.review_marker = Some(MARKER.into());
    let decision = decide(pr, &Default::default(), now, &config);
    plan(pr, &decision, ALL, &config, now)
}

#[test]
fn a_pull_request_blocked_only_by_the_marker_gets_one_branch_notice_on_the_first_pass() {
    let pr = awaiting();
    // At once: no quiet window, no wait.
    let writes = plan_awaiting(&pr, T + 71);
    let [
        Write::Notice {
            notice, required, ..
        },
    ] = writes.as_slice()
    else {
        panic!("{writes:?}")
    };
    // To the branch, never to a named session or the owner; chappe routes it on.
    assert_eq!(notice.to, To::Branch("feat/x".into()));
    assert_eq!(notice.reason, Reason::AwaitingReview);
    assert_eq!(notice.reason.as_str(), "awaiting-review");
    assert_eq!(notice.head, pr.head);
    assert_eq!(notice.pull, "acme/shop#7");
    assert!(
        notice.what.contains("code-review marker"),
        "{}",
        notice.what
    );
    assert!(!required);
    // No forge comment and no label: the notice is the whole action, and a failed one is
    // simply sent again on the next pass.
    assert!(!writes.iter().any(|w| !matches!(w, Write::Notice { .. })));
}

#[test]
fn the_same_head_is_noticed_again_with_the_same_key_so_chappe_dedupes_it() {
    let pr = awaiting();
    // The text counts the hours, so only chappe's key (pull request, head, reason) is the same.
    let key = |writes: Vec<Write>| match writes.into_iter().next() {
        Some(Write::Notice { notice, .. }) => (notice.pull, notice.head, notice.reason, notice.to),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        key(plan_awaiting(&pr, T + 71)),
        key(plan_awaiting(&pr, T + 7200))
    );
}

#[test]
fn a_new_head_is_a_new_notice() {
    let pr = awaiting();
    let mut next = awaiting();
    next.head = "h2".into();
    let (Some(Write::Notice { notice: a, .. }), Some(Write::Notice { notice: b, .. })) = (
        plan_awaiting(&pr, T + 71).first().cloned(),
        plan_awaiting(&next, T + 71).first().cloned(),
    ) else {
        panic!("no notice")
    };
    assert_ne!(a.head, b.head);
}

#[test]
fn another_red_check_is_a_fix_for_the_author_not_an_awaiting_review_notice() {
    let mut pr = awaiting();
    pr.checks
        .push(check("lint", CheckState::Failure, Some(T + 80)));
    let writes = plan_awaiting(&pr, T + 71);
    assert!(
        !writes.iter().any(|w| matches!(
            w,
            Write::Notice { notice, .. } if notice.reason == Reason::AwaitingReview
        )),
        "{writes:?}"
    );
}

#[test]
fn awaiting_review_is_never_handed_to_the_owner() {
    let pr = awaiting();
    // Even a day later: no label, no digest entry.
    let writes = plan_awaiting(&pr, T + 86_400);
    assert!(
        !writes
            .iter()
            .any(|w| matches!(w, Write::Label { .. } | Write::OwnerDigest(_))),
        "{writes:?}"
    );
}
