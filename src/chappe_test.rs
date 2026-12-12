//! Tests of `chappe.rs` against a fake chappe: recorded answers, the requests kept.

use std::cell::RefCell;
use std::collections::VecDeque;

use serde_json::{Value, json};

use super::*;
use crate::notify::{Notice, Notifier, Reason, Sent, To};

/// A fake chappe: answers in order, and the requests it got.
#[derive(Default)]
struct Fake {
    answers: RefCell<VecDeque<(u16, String)>>,
    requests: RefCell<Vec<(String, String, Option<Value>)>>,
}

impl Fake {
    fn answering(answers: &[(u16, Value)]) -> Fake {
        Fake {
            answers: RefCell::new(answers.iter().map(|(s, v)| (*s, v.to_string())).collect()),
            ..Fake::default()
        }
    }
}

impl Http for &Fake {
    fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, String), String> {
        self.requests
            .borrow_mut()
            .push((method.into(), path.into(), body.cloned()));
        self.answers
            .borrow_mut()
            .pop_front()
            .ok_or_else(|| "connection refused".to_string())
    }
}

fn session(handle: &str, roles: &[&str], state: &str) -> Value {
    json!({
        "handle": handle, "name": null, "roles": roles, "agent": "claude@host-a",
        "machine": "host-a", "tool": "claude", "project": "shop", "issue": null,
        "branch": "feat/login", "state": state, "last_seen_secs_ago": 42
    })
}

fn notice(to: To) -> Notice {
    Notice {
        project: "shop".into(),
        to,
        pull: "acme/shop#7".into(),
        head: "0123456789abcdef0123456789abcdef01234567".into(),
        reason: Reason::ChecksRed,
        what: "the required check `test` failed".into(),
        why: "you work on its branch".into(),
        link: Some("https://github.com/acme/shop/pull/7".into()),
    }
}

fn registered(handle: &str) -> (u16, Value) {
    (201, session(handle, &["steward"], "active"))
}

#[test]
fn the_working_session_of_a_branch_is_the_active_one_that_is_no_bot() {
    let fake = Fake::answering(&[(
        200,
        json!([
            session("steward-1", &["steward"], "active"),
            session("dev-2", &["dev"], "active"),
            session("dev-3", &["dev"], "idle")
        ]),
    )]);
    let chappe = Chappe::new(&fake);
    assert_eq!(
        chappe.working_session("shop", "feat/login"),
        Ok(Some("dev-2".into()))
    );
    let requests = fake.requests.borrow();
    assert_eq!(requests[0].0, "GET");
    // The branch is URL-encoded.
    assert_eq!(
        requests[0].1,
        "/v1/sessions?project=shop&branch=feat%2Flogin"
    );
    assert_eq!(requests[0].2, None);
}

#[test]
fn an_idle_author_or_nobody_is_no_working_session() {
    let fake = Fake::answering(&[
        (200, json!([session("dev-3", &["dev"], "idle")])),
        (200, json!([])),
    ]);
    let chappe = Chappe::new(&fake);
    assert_eq!(chappe.working_session("shop", "feat/login"), Ok(None));
    assert_eq!(chappe.working_session("shop", "feat/login"), Ok(None));
}

#[test]
fn a_failed_read_is_an_error_not_an_idle_author() {
    let fake = Fake::answering(&[(401, json!({"error": "unknown token"}))]);
    let chappe = Chappe::new(&fake);
    let error = chappe.working_session("shop", "x").unwrap_err();
    assert!(
        error.contains("401") && error.contains("unknown token"),
        "{error}"
    );
    // Nothing answers at all.
    assert!(chappe.working_session("shop", "x").is_err());
}

#[test]
fn a_notice_registers_the_steward_once_and_says_where_it_went() {
    let fake = Fake::answering(&[
        registered("steward-1a2b"),
        (
            201,
            json!({"id": 41, "receivers": [{"handle": "dev-2"}], "route": null}),
        ),
        (
            201,
            json!({"id": 42, "receivers": [], "route": "owner", "kind": "notice"}),
        ),
    ]);
    let chappe = Chappe::new(&fake);
    assert_eq!(
        chappe.notice(&notice(To::Session("dev-2".into()))),
        Ok(Sent::Session)
    );
    assert_eq!(
        chappe.notice(&notice(To::Branch("feat/login".into()))),
        Ok(Sent::Owner)
    );
    let requests = fake.requests.borrow();
    assert_eq!(requests.len(), 3, "one registration for both notices");
    assert_eq!(
        (requests[0].0.as_str(), requests[0].1.as_str()),
        ("POST", "/v1/sessions")
    );
    assert_eq!(
        requests[0].2,
        Some(json!({"roles": ["steward"], "project": "shop"}))
    );
    assert_eq!(requests[1].1, "/v1/messages");
    assert_eq!(
        requests[1].2,
        Some(json!({
            "handle": "steward-1a2b",
            "kind": "notice",
            "to": "dev-2",
            "what": "the required check `test` failed",
            "why": "you work on its branch",
            "link": "https://github.com/acme/shop/pull/7",
            "pull": "acme/shop#7",
            "head": "0123456789abcdef0123456789abcdef01234567",
            "reason": "checks-red"
        }))
    );
    assert_eq!(
        requests[2].2.as_ref().unwrap()["to"],
        json!("branch:shop/feat/login")
    );
}

#[test]
fn a_repeated_notice_is_already_told_and_the_hourly_ceiling_is_an_error() {
    let fake = Fake::answering(&[
        registered("steward-1"),
        (
            429,
            json!({"error": "budget: one notice per pull request, head commit and reason; acme/shop#7 was told at 10:00 UTC"}),
        ),
        (
            429,
            json!({"error": "budget: 60 notices per hour per steward, all used"}),
        ),
        (409, json!({"error": "dev-2 has ended"})),
    ]);
    let chappe = Chappe::new(&fake);
    let n = notice(To::Session("dev-2".into()));
    assert_eq!(chappe.notice(&n), Ok(Sent::AlreadyTold));
    let error = chappe.notice(&n).unwrap_err();
    assert!(error.contains("60 notices per hour"), "{error}");
    assert_eq!(chappe.notice(&n), Ok(Sent::Nobody));
}

#[test]
fn refusals_name_what_chappe_said() {
    let fake = Fake::answering(&[(
        403,
        json!({"error": "the role steward is only for the tools listed in CHAPPE_STEWARD_TOOLS; claude is not"}),
    )]);
    let chappe = Chappe::new(&fake);
    let error = chappe.notice(&notice(To::Branch("x".into()))).unwrap_err();
    assert!(
        error.contains("403") && error.contains("CHAPPE_STEWARD_TOOLS"),
        "{error}"
    );

    let fake = Fake::answering(&[
        registered("steward-1"),
        (422, json!({"error": "--head: the full head commit id"})),
    ]);
    let error = Chappe::new(&fake)
        .notice(&notice(To::Branch("x".into())))
        .unwrap_err();
    assert!(error.contains("422") && error.contains("--head"), "{error}");
}

#[test]
fn a_steward_of_another_project_registers_again() {
    let fake = Fake::answering(&[
        registered("steward-1"),
        (201, json!({"receivers": [{"handle": "dev-2"}]})),
        registered("steward-2"),
        (201, json!({"receivers": [{"handle": "dev-5"}]})),
    ]);
    let chappe = Chappe::new(&fake);
    chappe.notice(&notice(To::Session("dev-2".into()))).unwrap();
    let mut other = notice(To::Session("dev-5".into()));
    other.project = "deploy".into();
    chappe.notice(&other).unwrap();
    let requests = fake.requests.borrow();
    assert_eq!(requests[2].2.as_ref().unwrap()["project"], json!("deploy"));
    assert_eq!(
        requests[3].2.as_ref().unwrap()["handle"],
        json!("steward-2")
    );
}

#[test]
fn query_values_are_percent_encoded() {
    assert_eq!(encode("feat/a b&c=d#e%"), "feat%2Fa%20b%26c%3Dd%23e%25");
    assert_eq!(encode("fix-1.2_x~y"), "fix-1.2_x~y");
    assert_eq!(encode("ü"), "%C3%BC");
}

#[test]
fn the_token_is_read_from_a_file_and_never_shown() {
    let dir = std::env::temp_dir().join(format!("lineworker-token-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("token");
    std::fs::write(&path, "  s3cr3t-token\n").unwrap();
    assert_eq!(
        read_token(path.to_str().unwrap()),
        Ok("s3cr3t-token".into())
    );
    std::fs::write(&path, "\n").unwrap();
    assert!(
        read_token(path.to_str().unwrap())
            .unwrap_err()
            .contains("empty")
    );
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_dir(&dir).unwrap();
    let missing = read_token("/nonexistent/lineworker/token").unwrap_err();
    assert!(missing.contains("/nonexistent/lineworker/token"));

    let http = Ureq::new("https://chappe.example/", "s3cr3t-token".into());
    let shown = format!("{http:?}");
    assert!(!shown.contains("s3cr3t"), "{shown}");
    assert!(shown.contains("https://chappe.example"), "{shown}");
}

#[test]
fn a_branch_is_held_by_a_steward_session_on_it_and_left() {
    let fake = Fake::answering(&[
        (201, session("steward-9", &["steward"], "active")),
        (201, json!({"receivers": [{"handle": "dev-2"}]})),
        (200, json!({"state": "gone"})),
        registered("steward-10"),
        (201, json!({"receivers": []})),
    ]);
    let chappe = Chappe::new(&fake);
    let handle = chappe
        .hold("shop", "feat/login", "#7", "lineworker repairs acme/shop#7")
        .unwrap();
    assert_eq!(handle, "steward-9");
    // A notice while the branch is held comes from the holding session: no second registration.
    chappe.notice(&notice(To::Session("dev-2".into()))).unwrap();
    chappe.leave(&handle).unwrap();
    // After leaving, a notice registers a plain steward again.
    chappe.notice(&notice(To::Session("dev-2".into()))).unwrap();
    let requests = fake.requests.borrow();
    assert_eq!(
        requests[0].2,
        Some(json!({
            "roles": ["steward"], "project": "shop", "branch": "feat/login",
            "issue": "#7", "name": "lineworker repairs acme/shop#7"
        }))
    );
    assert_eq!(
        requests[1].2.as_ref().unwrap()["handle"],
        json!("steward-9")
    );
    assert_eq!(
        (requests[2].0.as_str(), requests[2].1.as_str()),
        ("DELETE", "/v1/sessions/steward-9")
    );
    assert_eq!(
        requests[3].2,
        Some(json!({"roles": ["steward"], "project": "shop"}))
    );
    assert_eq!(
        requests[4].2.as_ref().unwrap()["handle"],
        json!("steward-10")
    );
}

#[test]
fn a_hold_or_a_leave_chappe_refuses_is_an_error() {
    let fake = Fake::answering(&[
        (422, json!({"error": "branch: longer than 100 characters"})),
        (404, json!({"error": "no such session"})),
    ]);
    let chappe = Chappe::new(&fake);
    let error = chappe.hold("shop", "x", "#7", "n").unwrap_err();
    assert!(
        error.contains("422") && error.contains("100 characters"),
        "{error}"
    );
    let error = chappe.leave("steward-9").unwrap_err();
    assert!(error.contains("404"), "{error}");

    // A leave that failed still forgets the holding session: the next notice registers again.
    let fake = Fake::answering(&[
        (201, session("steward-9", &["steward"], "active")),
        (500, json!({"error": "boom"})),
        registered("steward-10"),
        (201, json!({"receivers": []})),
    ]);
    let chappe = Chappe::new(&fake);
    let handle = chappe.hold("shop", "x", "#7", "n").unwrap();
    assert!(chappe.leave(&handle).is_err());
    chappe.notice(&notice(To::Session("dev-2".into()))).unwrap();
    assert_eq!(
        fake.requests.borrow()[3].2.as_ref().unwrap()["handle"],
        json!("steward-10")
    );
}

/// What chappe counts: the text it composes from the fields (labels and newlines included,
/// see `compose` in chappe's agent-bus) and the address.
fn counted(body: &Value) -> usize {
    let text = |k: &str| body[k].as_str().unwrap_or("").to_string();
    let composed = format!(
        "Изменилось: {}\nКому важно: {}\nСсылка: {}",
        text("what"),
        text("why"),
        text("link")
    );
    composed.chars().count() + text("to").chars().count()
}

#[test]
fn a_notice_for_a_long_branch_name_fits_chappes_limit_and_keeps_the_link() {
    let branch = format!("dependabot/github_actions/{}", "a".repeat(200));
    let mut long = notice(To::Branch(branch.clone()));
    long.what = format!(
        "the pull request from {branch} needs a person: the required check `test` failed and nobody answered for a while"
    );
    long.why = format!(
        "you work on {branch}, or nobody does and you are the owner; lineworker will not act on it before somebody looks. {}",
        "more words ".repeat(20)
    );
    let fake = Fake::answering(&[
        registered("steward-1a2b"),
        (201, json!({"id": 1, "receivers": [], "route": "owner"})),
    ]);
    let chappe = Chappe::new(&fake);
    assert_eq!(chappe.notice(&long), Ok(Sent::Owner));
    let body = fake.requests.borrow()[1].2.clone().unwrap();
    assert!(
        counted(&body) <= NOTICE_LIMIT,
        "{} characters",
        counted(&body)
    );
    assert_eq!(body["link"], json!("https://github.com/acme/shop/pull/7"));
    assert!(
        body["what"].as_str().unwrap().ends_with('…')
            || body["why"].as_str().unwrap().ends_with('…')
    );
}

#[test]
fn a_notice_exactly_at_the_budget_is_sent_unchanged() {
    let mut exact = notice(To::Session("dev-2".into()));
    let spent = exact.what.chars().count() + "dev-2".len() + exact.link.as_ref().unwrap().len();
    exact.why = "w".repeat(NOTICE_LIMIT - NOTICE_OVERHEAD - spent);
    let fake = Fake::answering(&[
        registered("steward-1a2b"),
        (
            201,
            json!({"id": 1, "receivers": [{"handle": "dev-2"}], "route": null}),
        ),
    ]);
    Chappe::new(&fake).notice(&exact).unwrap();
    let body = fake.requests.borrow()[1].2.clone().unwrap();
    assert!(counted(&body) <= NOTICE_LIMIT);
    assert_eq!(body["why"].as_str().unwrap(), exact.why);
}

#[test]
fn a_long_what_keeps_the_room_a_short_why_does_not_need() {
    let (what, why) = fit(&"x".repeat(400), "short", 300);
    assert_eq!(why, "short");
    assert_eq!(
        what.chars().count(),
        NOTICE_LIMIT - NOTICE_OVERHEAD - 300 - 5
    );
    assert!(what.ends_with('…'));
}

/// Every notice the planner writes for a stuck pull request with a very long title and branch,
/// sent through chappe: what chappe would count must fit, and the link must be whole.
fn planned_notices(title: &str, branch: &str, author: Option<&str>) -> Vec<Notice> {
    use crate::act::{Abilities, Write, plan};
    use crate::decide::{Config, NotifyTo, decide};
    use crate::model::{Mergeable, tests::pull};
    let config = Config {
        notify: Some(NotifyTo {
            project: "shop".into(),
            repo: "acme/shop".into(),
        }),
        ..Config::default()
    };
    let mut pr = pull(1_800_000_000);
    pr.mergeable = Mergeable::Conflict;
    pr.title = title.to_string();
    pr.head_branch = branch.to_string();
    pr.author_session = author.map(str::to_string);
    pr.url = "https://github.com/acme/shop/pull/7".into();
    let decision = decide(&pr, &Default::default(), 1_800_007_200, &config);
    let can = Abilities {
        queue: true,
        rerun: true,
    };
    plan(&pr, &decision, can, &config, 1_800_007_200)
        .into_iter()
        .filter_map(|w| match w {
            Write::Notice { notice, .. } => Some(notice),
            _ => None,
        })
        .collect()
}

#[test]
fn planned_notices_for_a_long_title_and_branch_fit_chappes_limit_with_the_link() {
    let title = format!(
        "fix(ядро): \"{}\" — «долгий» заголовок",
        "очень длинный ".repeat(22)
    );
    assert!(title.chars().count() > 300);
    let branch = format!("feature/{}", "ветка-".repeat(30));
    for author in [None, Some("dev-2")] {
        let notices = planned_notices(&title, &branch, author);
        assert!(!notices.is_empty());
        for n in notices {
            let to = n.to.clone();
            let fake = Fake::answering(&[
                registered("steward-1a2b"),
                (201, json!({"id": 1, "receivers": [], "route": "owner"})),
            ]);
            Chappe::new(&fake).notice(&n).unwrap();
            let body = fake.requests.borrow()[1].2.clone().unwrap();
            assert!(
                counted(&body) <= NOTICE_LIMIT,
                "{to:?}: {} characters",
                counted(&body)
            );
            assert_eq!(body["link"], json!("https://github.com/acme/shop/pull/7"));
        }
    }
}

#[test]
fn the_title_is_cut_before_the_reason_the_pull_request_is_stuck() {
    let title = "очень длинный ".repeat(30);
    let notices = planned_notices(&title, "fix/x", Some("dev-2"));
    let what = &notices[0].what;
    assert!(what.contains("conflict for"), "{what}");
    assert!(
        what.chars().count() < 200,
        "{} characters",
        what.chars().count()
    );
}

#[test]
fn when_the_address_and_link_leave_no_room_the_text_is_empty_not_over_the_limit() {
    // Address and link take 560 of the 566 characters chappe leaves for text.
    let mut tight = notice(To::Branch("b".repeat(500)));
    tight.link = Some(format!(
        "https://github.com/acme/shop/pull/{}",
        "7".repeat(20)
    ));
    let fake = Fake::answering(&[
        registered("steward-1a2b"),
        (201, json!({"id": 1, "receivers": [], "route": "owner"})),
    ]);
    Chappe::new(&fake).notice(&tight).unwrap();
    let body = fake.requests.borrow()[1].2.clone().unwrap();
    assert!(counted(&body) <= NOTICE_LIMIT, "{}", counted(&body));
    assert!(body["what"].as_str().unwrap().chars().count() <= 6);
}
