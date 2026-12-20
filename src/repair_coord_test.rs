use super::*;
use crate::model::tests::pull;
use crate::model::{Offered, ReviewThread};

const T: Time = 1_800_000_000;
const HOUR: Time = 3600;

fn coordination(mode: Mode) -> Coordination {
    Keys {
        mode: Some(mode),
        ..Keys::default()
    }
    .over(&Keys::default())
}

/// A conflict pushed at `T`; checked at `T + 1 h` unless a test says otherwise.
fn stuck() -> PullRequest {
    pull(T)
}

fn offered(pr: &mut PullRequest, at: Time, went: OfferWent) {
    pr.history.offered.push(Offered {
        head: pr.head.clone(),
        class: Class::Conflict.slug().into(),
        at,
        went,
    });
}

fn gate(pr: &PullRequest, mode: Mode, offers: bool, now: Time) -> Gate {
    coordinate(pr, Class::Conflict, &coordination(mode), offers, now)
}

#[test]
fn the_defaults_keep_todays_behaviour_and_wait_hours_for_an_idle_pull_request() {
    let c = Keys::default().over(&Keys::default());
    assert_eq!(c.mode, Mode::Off);
    assert_eq!(c.ask_secs, DEFAULT_ASK_SECS);
    assert_eq!(c.offer_secs, DEFAULT_OFFER_SECS);
    assert_eq!(c.idle_secs, DEFAULT_IDLE_SECS);
    const { assert!(DEFAULT_IDLE_SECS >= 2 * HOUR) };
}

#[test]
fn a_repository_overrides_each_key_of_the_global_default_on_its_own() {
    let global = Keys {
        mode: Some(Mode::Ask),
        ask_secs: Some(600),
        offer_secs: Some(900),
        idle_secs: Some(7200),
    };
    let repo = Keys {
        mode: Some(Mode::IdleOnly),
        idle_secs: Some(3600),
        ..Keys::default()
    };
    assert_eq!(
        repo.over(&global),
        Coordination {
            mode: Mode::IdleOnly,
            ask_secs: 600,
            offer_secs: 900,
            idle_secs: 3600,
        }
    );
}

#[test]
fn a_duration_above_a_week_is_refused_and_zero_is_allowed() {
    let k = Keys {
        idle_secs: Some(MAX_SECS + 1),
        ..Keys::default()
    };
    let e = k.check("acme/shop").unwrap_err();
    assert!(
        e.contains("repair_idle_secs") && e.contains("acme/shop"),
        "{e}"
    );
    let k = Keys {
        ask_secs: Some(0),
        offer_secs: Some(0),
        idle_secs: Some(MAX_SECS),
        ..Keys::default()
    };
    assert!(k.check("acme/shop").is_ok());
}

#[test]
fn off_repairs_at_once_as_before_unless_a_session_works_on_the_branch() {
    let mut pr = stuck();
    assert_eq!(gate(&pr, Mode::Off, true, T + 60), Gate::Repair);
    pr.author_session = Some("s1".into());
    assert_eq!(gate(&pr, Mode::Off, true, T + 60), Gate::Live);
}

#[test]
fn ask_gives_a_told_session_its_time_to_answer() {
    let mut pr = stuck();
    pr.author_session = Some("s1".into());
    pr.history.notified_author_at = Some(T + 600);
    let c = coordination(Mode::Ask);
    assert_eq!(
        gate(&pr, Mode::Ask, true, T + 900),
        Gate::Wait {
            until: T + 600 + c.ask_secs,
            why: Waiting::Asked
        }
    );
}

#[test]
fn ask_never_repairs_while_a_told_session_still_works_on_the_branch() {
    let mut pr = stuck();
    pr.author_session = Some("s1".into());
    pr.history.notified_author_at = Some(T + 600);
    assert_eq!(gate(&pr, Mode::Ask, true, T + 100 * HOUR), Gate::Live);
    // Not told yet (the session appeared after the pass that would have told it).
    pr.history.notified_author_at = None;
    assert_eq!(gate(&pr, Mode::Ask, true, T + 100 * HOUR), Gate::Live);
}

#[test]
fn ask_repairs_once_a_told_session_went_silent_and_its_time_is_over() {
    let mut pr = stuck();
    pr.history.notified_author_at = Some(T + 600);
    let c = coordination(Mode::Ask);
    assert!(matches!(
        gate(&pr, Mode::Ask, true, T + 600 + c.ask_secs - 1),
        Gate::Wait {
            why: Waiting::Asked,
            ..
        }
    ));
    assert_eq!(
        gate(&pr, Mode::Ask, true, T + 600 + c.ask_secs),
        Gate::Repair
    );
}

#[test]
fn a_notice_about_an_older_head_is_not_an_answer_about_this_one() {
    let mut pr = stuck();
    pr.history.notified_author_at = Some(T - 60);
    let c = coordination(Mode::Ask);
    assert_eq!(
        gate(&pr, Mode::Ask, true, T + HOUR),
        Gate::Offer {
            until: T + HOUR + c.offer_secs
        }
    );
}

#[test]
fn ask_offers_to_the_developers_when_nobody_works_on_the_branch() {
    let pr = stuck();
    let c = coordination(Mode::Ask);
    assert_eq!(
        gate(&pr, Mode::Ask, true, T + HOUR),
        Gate::Offer {
            until: T + HOUR + c.offer_secs
        }
    );
}

#[test]
fn an_offer_nobody_took_leads_to_a_repair_after_its_time() {
    let mut pr = stuck();
    offered(&mut pr, T + HOUR, OfferWent::Developers);
    let c = coordination(Mode::Ask);
    assert_eq!(
        gate(&pr, Mode::Ask, true, T + HOUR + 60),
        Gate::Wait {
            until: T + HOUR + c.offer_secs,
            why: Waiting::Offered
        }
    );
    assert_eq!(
        gate(&pr, Mode::Ask, true, T + HOUR + c.offer_secs),
        Gate::Repair
    );
}

#[test]
fn an_offer_to_another_class_or_an_older_head_does_not_count() {
    let mut pr = stuck();
    pr.history.offered.push(Offered {
        head: pr.head.clone(),
        class: Class::Red.slug().into(),
        at: T + HOUR,
        went: OfferWent::Developers,
    });
    pr.history.offered.push(Offered {
        head: "older".into(),
        class: Class::Conflict.slug().into(),
        at: T - HOUR,
        went: OfferWent::Developers,
    });
    assert!(matches!(
        gate(&pr, Mode::Ask, true, T + 2 * HOUR),
        Gate::Offer { .. }
    ));
}

#[test]
fn an_offer_chappe_gave_to_the_owner_had_no_developer_to_take_it() {
    let mut pr = stuck();
    offered(&mut pr, T + HOUR, OfferWent::Owner);
    assert_eq!(gate(&pr, Mode::Ask, true, T + HOUR + 60), Gate::Repair);
}

#[test]
fn an_offer_chappe_refused_falls_back_to_the_idle_rule() {
    let mut pr = stuck();
    offered(&mut pr, T + HOUR, OfferWent::Nobody);
    let c = coordination(Mode::Ask);
    assert_eq!(
        gate(&pr, Mode::Ask, true, T + HOUR + 60),
        Gate::Wait {
            until: T + c.idle_secs,
            why: Waiting::Idle
        }
    );
    assert_eq!(gate(&pr, Mode::Ask, true, T + c.idle_secs), Gate::Repair);
}

#[test]
fn ask_without_a_notifier_that_offers_repairs_only_an_idle_pull_request() {
    let pr = stuck();
    let c = coordination(Mode::Ask);
    assert_eq!(
        gate(&pr, Mode::Ask, false, T + HOUR),
        Gate::Wait {
            until: T + c.idle_secs,
            why: Waiting::Idle
        }
    );
    assert_eq!(gate(&pr, Mode::Ask, false, T + c.idle_secs), Gate::Repair);
}

#[test]
fn idle_only_never_asks_and_counts_from_the_latest_push_comment_or_review() {
    let mut pr = stuck();
    let c = coordination(Mode::IdleOnly);
    assert_eq!(
        gate(&pr, Mode::IdleOnly, true, T + c.idle_secs),
        Gate::Repair
    );
    pr.last_author_comment_at = Some(T + HOUR);
    assert_eq!(
        gate(&pr, Mode::IdleOnly, true, T + c.idle_secs),
        Gate::Wait {
            until: T + HOUR + c.idle_secs,
            why: Waiting::Idle
        }
    );
    pr.review_threads.push(ReviewThread {
        author: "reviewer".into(),
        resolved: false,
        created_at: Some(T + 2 * HOUR),
        ..Default::default()
    });
    assert_eq!(idle_since(&pr), T + 2 * HOUR);
    pr.author_session = Some("s1".into());
    assert_eq!(gate(&pr, Mode::IdleOnly, true, T + 100 * HOUR), Gate::Live);
}

#[test]
fn modes_read_as_written() {
    #[derive(Deserialize)]
    struct W {
        m: Mode,
    }
    let read = |s: &str| toml::from_str::<W>(&format!("m = \"{s}\"")).map(|w| w.m);
    assert_eq!(read("off").unwrap(), Mode::Off);
    assert_eq!(read("ask").unwrap(), Mode::Ask);
    assert_eq!(read("idle-only").unwrap(), Mode::IdleOnly);
    assert!(read("sometimes").is_err());
}

fn file(text: &str) -> crate::config::File {
    crate::config::File::parse(text).unwrap()
}

#[test]
fn the_file_sets_a_default_and_a_repository_overrides_it() {
    let f = file(
        r#"
repair_coordination = "ask"
repair_ask_secs = 300
repair_idle_secs = 7200

[[repository]]
name = "acme/shop"
repair_coordination = "idle-only"
repair_idle_secs = 3600

[[repository]]
name = "acme/blog"
repair_offer_secs = 60
"#,
    );
    assert_eq!(
        f.coordination_for("acme/shop"),
        Coordination {
            mode: Mode::IdleOnly,
            ask_secs: 300,
            offer_secs: DEFAULT_OFFER_SECS,
            idle_secs: 3600,
        }
    );
    let blog = f.coordination_for("acme/blog");
    assert_eq!(
        (blog.mode, blog.ask_secs, blog.offer_secs),
        (Mode::Ask, 300, 60)
    );
    // A repository the file does not name has the global default.
    assert_eq!(f.coordination_for("acme/other").idle_secs, 7200);
    assert_eq!(file("").coordination_for("acme/shop").mode, Mode::Off);
}

#[test]
fn the_file_refuses_a_bad_mode_or_duration_naming_the_key() {
    let bad = |t: &str| crate::config::File::parse(t).unwrap_err();
    assert!(bad("repair_coordination = \"sometimes\"").contains("repair_coordination"));
    assert!(bad("repair_ask_secs = -1").contains("repair_ask_secs"));
    let e = bad("[[repository]]\nname = \"acme/shop\"\nrepair_idle_secs = 99999999");
    assert!(
        e.contains("repair_idle_secs") && e.contains("acme/shop"),
        "{e}"
    );
}
