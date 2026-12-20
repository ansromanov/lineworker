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
        Some(json!({
            "roles": ["steward"], "project": "shop",
            "name": "lineworker", "name_by_hand": true
        }))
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
fn passes_share_one_steward_handle_while_the_process_lives() {
    let handles = StewardSlot::default();
    let sent = (201, json!({"receivers": [{"handle": "dev-2"}]}));
    let first = Fake::answering(&[registered("steward-1"), sent.clone()]);
    let second = Fake::answering(std::slice::from_ref(&sent));
    let n = notice(To::Session("dev-2".into()));
    // Two passes: each builds its own client, as `pass` in main.rs does.
    Chappe::with_slot(&first, handles.clone(), "https://c\ntoken")
        .notice(&n)
        .unwrap();
    Chappe::with_slot(&second, handles, "https://c\ntoken")
        .notice(&n)
        .unwrap();
    let requests = second.requests.borrow();
    assert_eq!(requests.len(), 1, "the second pass registers nothing");
    assert_eq!(
        requests[0].2.as_ref().unwrap()["handle"],
        json!("steward-1")
    );
}

#[test]
fn a_changed_service_or_identity_does_not_reuse_the_handle() {
    let handles = StewardSlot::default();
    let sent = (201, json!({"receivers": [{"handle": "dev-2"}]}));
    let first = Fake::answering(&[registered("steward-1"), sent.clone()]);
    let second = Fake::answering(&[registered("steward-2"), sent]);
    let n = notice(To::Session("dev-2".into()));
    Chappe::with_slot(&first, handles.clone(), "https://a\ntoken")
        .notice(&n)
        .unwrap();
    // The configuration changed between passes: same project, another URL.
    Chappe::with_slot(&second, handles, "https://b\ntoken")
        .notice(&n)
        .unwrap();
    let requests = second.requests.borrow();
    assert_eq!(requests[0].1, "/v1/sessions", "registers anew");
    assert_eq!(
        requests[1].2.as_ref().unwrap()["handle"],
        json!("steward-2")
    );
}

#[test]
fn a_dropped_steward_registers_again_under_the_same_name() {
    let fake = Fake::answering(&[
        registered("steward-1"),
        (
            410,
            json!({"error": "the session has ended; register again"}),
        ),
        registered("steward-2"),
        (201, json!({"receivers": [{"handle": "dev-2"}]})),
        (201, json!({"receivers": [{"handle": "dev-2"}]})),
    ]);
    let chappe = Chappe::new(&fake);
    let n = notice(To::Session("dev-2".into()));
    // The first send finds the session gone; the notice is sent again from the new one.
    assert_eq!(chappe.notice(&n), Ok(Sent::Session));
    // The new handle is kept: no third registration.
    assert_eq!(chappe.notice(&n), Ok(Sent::Session));
    let requests = fake.requests.borrow();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[0].2, requests[2].2, "same name and project");
    assert_eq!(requests[2].2.as_ref().unwrap()["name"], json!("lineworker"));
    assert_eq!(
        requests[3].2.as_ref().unwrap()["handle"],
        json!("steward-2")
    );
    assert_eq!(
        requests[4].2.as_ref().unwrap()["handle"],
        json!("steward-2")
    );
}

#[test]
fn a_session_chappe_does_not_know_is_dropped_too_but_a_gone_receiver_is_not() {
    let fake = Fake::answering(&[
        registered("steward-1"),
        (404, json!({"error": "no such session"})),
        registered("steward-2"),
        (409, json!({"error": "dev-2 has ended"})),
    ]);
    let chappe = Chappe::new(&fake);
    // 404 re-registers; the retry's 409 is the receiver and is not retried.
    assert_eq!(
        chappe.notice(&notice(To::Session("dev-2".into()))),
        Ok(Sent::Nobody)
    );
    assert_eq!(fake.requests.borrow().len(), 4);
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
        Some(json!({
            "roles": ["steward"], "project": "shop",
            "name": "lineworker", "name_by_hand": true
        }))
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

/// What chappe's server counts for a notice: the length in characters of the text it composes
/// (`compose` for `Kind::Notice`, `PullKey::line`) and, for a notice to a branch, the note it
/// appends when nobody works on the branch (`decide_route`, `Address::Branch`), taken here as
/// always present (the worst case). The limit is checked on the result (`send_in`):
///
/// ```text
/// Changed: {what}
/// Who needs to know: {why}
/// Pull request: {pull} at {first 12 of head}: {label of the reason}
/// Link: {link}                      (only when there is a link)
/// Meant for: {to}, where nobody works now   (only when `to` is `branch:...`)
/// ```
///
/// A hand-over (`handed-over`) is labelled "the steward gives up on the pull request", and its
/// note for a branch is `Meant for: {to}; a steward's hand-over goes to the owner` (chappe's
/// `handover` module); sent to `owner` it has no note.
fn counted(body: &Value) -> usize {
    let text = |k: &str| body[k].as_str().unwrap_or("").to_string();
    let label = match text("reason").as_str() {
        "checks-red" => "a check is red",
        "main-red" => "the default branch went red after the merge",
        "review-threads" => "review threads are unresolved",
        "awaiting-review" => "only the review marker is missing",
        "handed-over" => "the steward gives up on the pull request",
        _ => "green but not merging",
    };
    let head: String = text("head").chars().take(12).collect();
    let mut composed = format!(
        "Changed: {}\nWho needs to know: {}\nPull request: {} at {head}: {label}",
        text("what"),
        text("why"),
        text("pull"),
    );
    if let Some(link) = body["link"].as_str() {
        composed.push_str(&format!("\nLink: {link}"));
    }
    if text("to").starts_with("branch:") {
        let note = if text("reason") == "handed-over" {
            "; a steward's hand-over goes to the owner"
        } else {
            ", where nobody works now"
        };
        composed.push_str(&format!("\nMeant for: {}{note}", text("to")));
    }
    composed.chars().count()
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
    exact.why = String::new();
    let fixed = counted(&posted(&exact));
    exact.why = "w".repeat(NOTICE_LIMIT - fixed);
    let body = posted(&exact);
    assert_eq!(counted(&body), NOTICE_LIMIT);
    assert_eq!(body["why"].as_str().unwrap(), exact.why);
    exact.why.push('w');
    let body = posted(&exact);
    assert_eq!(counted(&body), NOTICE_LIMIT);
    assert!(body["why"].as_str().unwrap().ends_with('…'));
}

#[test]
fn a_long_what_keeps_the_room_a_short_why_does_not_need() {
    let (what, why) = fit(&"x".repeat(400), "short", 300);
    assert_eq!(why, "short");
    assert_eq!(what.chars().count(), 300 - 5);
    assert!(what.ends_with('…'));
}

#[test]
fn a_notice_that_leaves_no_room_for_text_drops_the_link_first() {
    // With the address and the pull request line the link alone would not leave one
    // character each for `what` and `why`.
    let mut tight = notice(To::Branch("b".repeat(100)));
    tight.link = Some(format!(
        "https://github.com/acme/shop/pull/{}",
        "7".repeat(160)
    ));
    tight.what = "x".repeat(400);
    tight.pull = format!("{}/{}#7", "o".repeat(100), "r".repeat(100));
    let with_link = counted(&json!({
        "what": "…", "why": "…", "pull": tight.pull, "head": tight.head,
        "reason": "checks-red", "link": tight.link, "to": format!("branch:shop/{}", "b".repeat(100)),
    }));
    assert!(with_link > NOTICE_LIMIT - 2, "{with_link}");
    let body = posted(&tight);
    assert!(counted(&body) <= NOTICE_LIMIT, "{}", counted(&body));
    assert!(body.get("link").is_none(), "{body}");
    assert_eq!(
        body["to"],
        json!(format!("branch:shop/{}", "b".repeat(100)))
    );
}

#[test]
fn a_notice_that_is_no_hand_over_never_goes_to_the_owner_for_a_branch_too_long_for_any_text() {
    use Reason::*;
    for reason in [
        ChecksRed,
        MainRed,
        ReviewThreads,
        NotMerging,
        AwaitingReview,
    ] {
        let mut absurd = notice(To::Branch("b".repeat(700)));
        absurd.reason = reason;
        let fake = Fake::answering(&[
            registered("steward-1a2b"),
            (201, json!({"id": 1, "receivers": [], "route": "owner"})),
        ]);
        let error = Chappe::new(&fake).notice(&absurd).unwrap_err();
        assert!(error.contains("too long"), "{error}");
        let requests = fake.requests.borrow();
        assert!(
            requests
                .iter()
                .all(|r| r.2.as_ref().is_none_or(|b| b["to"] != json!("owner"))),
            "{requests:?}"
        );
    }
}

/// A hand-over to a branch, with room used up to the last character.
fn handed_over(why: String) -> Notice {
    Notice {
        reason: Reason::HandedOver,
        why,
        ..notice(To::Branch("fix/x".into()))
    }
}

#[test]
fn a_hand_over_is_sent_with_chappes_handed_over_reason() {
    let body = posted(&handed_over("lineworker gives up on it".into()));
    assert_eq!(body["reason"], json!("handed-over"));
    assert_eq!(body["to"], json!("branch:shop/fix/x"));
}

#[test]
fn a_hand_over_to_a_branch_is_fitted_to_exactly_the_text_chappe_composes() {
    let mut exact = handed_over(String::new());
    let fixed = counted(&posted(&exact));
    exact.why = "w".repeat(NOTICE_LIMIT - fixed);
    let body = posted(&exact);
    assert_eq!(counted(&body), NOTICE_LIMIT);
    assert_eq!(body["why"].as_str().unwrap(), exact.why);
    exact.why.push('w');
    let body = posted(&exact);
    assert_eq!(counted(&body), NOTICE_LIMIT);
    assert!(body["why"].as_str().unwrap().ends_with('…'));
}

#[test]
fn a_hand_over_for_a_branch_too_long_for_any_text_goes_to_the_owner_within_the_limit() {
    let mut absurd = handed_over("lineworker gives up on it".into());
    absurd.to = To::Branch("b".repeat(700));
    let body = posted(&absurd);
    assert_eq!(body["to"], json!("owner"));
    assert_eq!(body["reason"], json!("handed-over"));
    assert!(counted(&body) <= NOTICE_LIMIT, "{}", counted(&body));
}

/// The notices the planner writes for a pull request in a conflict: `title`, `branch`, `head`
/// and `url` as given, stuck for `secs` seconds, with the notifier of `project` and `repo`.
fn planned_notices(
    (project, repo): (&str, &str),
    (title, branch, head, url): (&str, &str, &str, &str),
    (number, secs): (u64, i64),
    author: Option<&str>,
) -> Vec<Notice> {
    use crate::act::{Abilities, Write, plan};
    use crate::decide::{Config, NotifyTo, decide};
    use crate::model::{Mergeable, tests::pull};
    let config = Config {
        notify: Some(NotifyTo {
            project: project.into(),
            repo: repo.into(),
        }),
        ..Config::default()
    };
    let t = 1_800_000_000;
    let mut pr = pull(t);
    pr.number = number;
    pr.head_repo = Some(repo.to_string());
    pr.mergeable = Mergeable::Conflict;
    pr.title = title.to_string();
    pr.head_branch = branch.to_string();
    pr.head = head.to_string();
    pr.author_session = author.map(str::to_string);
    pr.url = url.to_string();
    let decision = decide(&pr, &Default::default(), t + secs, &config);
    let can = Abilities {
        queue: true,
        rerun: true,
    };
    plan(&pr, &decision, can, &config, t + secs)
        .into_iter()
        .filter_map(|w| match w {
            Write::Notice { notice, .. } => Some(notice),
            _ => None,
        })
        .collect()
}

/// Sends `notice` to a fake chappe; the body it posted.
fn posted(notice: &Notice) -> Value {
    let fake = Fake::answering(&[
        registered("steward-1a2b"),
        (201, json!({"id": 1, "receivers": [], "route": "owner"})),
    ]);
    Chappe::new(&fake).notice(notice).unwrap();
    let requests = fake.requests.borrow();
    requests[1].2.clone().unwrap()
}

#[test]
fn owner_stage_handover_does_not_send_a_per_pull_notice() {
    // Long real pull request titles still go only into the batched owner digest.
    let real = [
        (
            819,
            "claude/riff-edit-bugs",
            "fix(app): Left/Right move by beats, the next-note length is always shown and sticky",
            660,
        ),
        (
            829,
            "test/negative-tab-commands-813",
            "test: negative tests for every tab-editing command, and a range limit fix",
            720,
        ),
    ];
    for (number, branch, title, secs) in real {
        let head = format!("{number:x}").repeat(20)[..40].to_string();
        let url = format!("https://github.com/CursedWay-Audio/cwa-riffgod/pull/{number}");
        let notices = planned_notices(
            ("cwa-riffgod", "CursedWay-Audio/cwa-riffgod"),
            (title, branch, &head, &url),
            (number, secs),
            None,
        );
        assert!(notices.is_empty(), "#{number}: {notices:?}");
    }
}

#[test]
fn a_long_handover_does_not_send_a_per_pull_chappe_notice() {
    let title = format!(
        "fix(ядро): \"{}\" — «долгий» заголовок",
        "очень длинный ".repeat(22)
    );
    assert!(title.chars().count() > 300);
    let branch = format!("feature/{}", "ветка-".repeat(15));
    let url = "https://github.com/acme/shop/pull/7";
    for author in [None, Some("dev-2")] {
        let notices = planned_notices(
            ("shop", "acme/shop"),
            (&title, &branch, &"a".repeat(40), url),
            (7, 7200),
            author,
        );
        assert!(notices.iter().all(|n| n.reason != Reason::HandedOver));
        assert_eq!(notices.len(), usize::from(author.is_some()));
    }
}

#[test]
fn the_title_is_cut_before_the_reason_the_pull_request_is_stuck() {
    let title = "очень длинный ".repeat(30);
    let notices = planned_notices(
        ("shop", "acme/shop"),
        (
            &title,
            "fix/x",
            &"a".repeat(40),
            "https://github.com/acme/shop/pull/7",
        ),
        (7, 7200),
        Some("dev-2"),
    );
    let what = &notices[0].what;
    assert!(what.contains("conflict for"), "{what}");
    assert!(
        what.chars().count() < 200,
        "{} characters",
        what.chars().count()
    );
}

#[test]
fn a_file_error_names_what_the_file_holds() {
    let missing = read_file("/nonexistent/lineworker/url", "URL").unwrap_err();
    assert!(
        missing.contains("cannot read the URL /nonexistent/lineworker/url"),
        "{missing}"
    );
    assert!(!missing.contains("token"), "{missing}");
    let dir = std::env::temp_dir().join(format!("lineworker-url-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("url");
    std::fs::write(&path, "\n").unwrap();
    let empty = read_file(path.to_str().unwrap(), "URL").unwrap_err();
    assert!(
        empty.contains("the URL file") && empty.contains("is empty"),
        "{empty}"
    );
    assert!(!empty.contains("token"), "{empty}");
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_dir(&dir).unwrap();
}

#[test]
fn a_claim_on_a_chappe_repository_is_the_standard_lock() {
    let fake = Fake::answering(&[]);
    assert_eq!(Chappe::new(&fake).lock_marker(), "agent-lock");
}

#[test]
fn a_notice_nobody_works_on_that_chappe_offers_to_the_developers_says_so() {
    let fake = Fake::answering(&[
        registered("steward-1a2b"),
        (
            201,
            json!({"id": 43, "receivers": [{"handle": "dev-7"}], "route": "developers"}),
        ),
    ]);
    let chappe = Chappe::new(&fake);
    assert_eq!(
        chappe.notice(&notice(To::Branch("feat/login".into()))),
        Ok(Sent::Developers)
    );
}

#[test]
fn a_notice_for_a_dormant_branch_says_its_session_was_asked_to_resume() {
    let fake = Fake::answering(&[
        registered("steward-1a2b"),
        (
            201,
            json!({"id": 44, "receivers": [{"handle": "dev-9"}], "route": "dormant"}),
        ),
    ]);
    let chappe = Chappe::new(&fake);
    let sent = chappe.notice(&notice(To::Branch("feat/login".into())));
    assert_eq!(sent, Ok(Sent::Dormant));
    assert_eq!(sent.unwrap().describe(), "its session was asked to resume");
}

const DIGEST: &str = "lineworker digest, 2026-12-20 10:00 UTC\n\n3 pull request(s) stuck:\n\nacme/shop\n  #1 x\n\n\
Last 24 h (of the actions kept): 4 done, 1 failed.\n\n2 open problem(s):\n  p (3 passes)\n";

#[test]
fn the_digest_is_squeezed_to_one_line_and_cut_on_character_boundaries() {
    let (what, why) = squeeze_digest(DIGEST);
    assert_eq!(
        what,
        "3 pull request(s) stuck, 2 open problem(s); details at the stats page"
    );
    assert_eq!(why, "Last 24 h (of the actions kept): 4 done, 1 failed.");
    assert_eq!(
        squeeze_digest("Nothing is stuck.\n").0.chars().next(),
        Some('0')
    );
    let long = format!("Last 24 h {}", "я".repeat(500));
    let (what, why) = squeeze_digest(&long);
    assert!(what.chars().count() <= 300 && why.chars().count() == 200);
    assert!(why.ends_with('…'));
}

#[test]
fn an_owner_digest_keeps_its_entries_in_the_notice() {
    let text = format!(
        "lineworker owner digest\nacme/api#17 (red): branch session wait expired; model repair failed {} — https://example/17\nacme/web#23 (conflict): branch session wait expired; model repair unavailable {} — https://example/23",
        "x".repeat(60),
        "y".repeat(60)
    );
    let (what, why) = owner_digest_fields(&text).unwrap();

    assert_eq!(format!("{what}{why}"), text);
    assert!(what.chars().count() <= 300);
    assert!(why.chars().count() <= 200);
    assert!(what.contains("https://example/17"));
    assert!(why.contains("https://example/23"));
}

#[test]
fn an_oversized_owner_digest_is_rejected_before_any_request() {
    let text = format!(
        "lineworker owner digest\nacme/api#17 (red): {} — https://example/17\nacme/web#23 (conflict): repair failed — https://example/23",
        "reason".repeat(80)
    );
    let fake = Fake::answering(&[]);

    let error = Chappe::new(&fake).digest("shop", &text).unwrap_err();

    assert!(error.contains("owner digest"));
    assert!(error.contains("acme/api#17"));
    assert!(error.contains("acme/web#23"));
    assert!(fake.requests.borrow().is_empty());
}

#[test]
fn the_digest_notice_goes_to_the_owner_with_no_pull_and_no_head() {
    let fake = Fake::answering(&[
        (201, json!({"handle": "h1"})),
        (201, json!({"route": "owner"})),
    ]);
    Chappe::new(&fake).digest("shop", DIGEST).unwrap();
    let body = fake.requests.borrow()[1].2.clone().unwrap();
    assert_eq!(body["handle"], "h1");
    assert_eq!(body["kind"], "notice");
    assert_eq!(body["to"], "owner");
    assert_eq!(body["reason"], "digest");
    assert!(body.get("pull").is_none() && body.get("head").is_none());
}

#[test]
fn a_second_digest_within_the_period_is_an_error_to_report() {
    let fake = Fake::answering(&[
        (201, json!({"handle": "h1"})),
        (
            429,
            json!({"error": "budget: one digest per 20 h", "code": "steward-digest"}),
        ),
    ]);
    let e = Chappe::new(&fake).digest("shop", DIGEST).unwrap_err();
    assert!(e.contains("HTTP 429"), "{e}");
}

#[test]
fn an_oversized_digest_error_names_an_entry_with_an_empty_link() {
    let text = format!(
        "lineworker owner digest\nacme/api#17 (red): {} — ",
        "reason".repeat(120)
    );
    let error = owner_digest_fields(&text).unwrap_err();
    assert!(error.contains("acme/api#17"), "{error}");
}
