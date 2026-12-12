//! Tests of `claim.rs`: the claim and its release, through a fake forge and a fake chappe.

use std::cell::RefCell;

use super::*;
use crate::act::{Write, Writer};
use crate::notify::{Notice, Sent};

const T: Time = 1_800_000_000;

#[derive(Default)]
struct Forge {
    done: RefCell<Vec<Write>>,
    fail: bool,
}

impl Writer for Forge {
    fn write(&self, _repo: &str, write: &Write) -> Result<(), String> {
        if self.fail {
            return Err("HTTP 403".into());
        }
        self.done.borrow_mut().push(write.clone());
        Ok(())
    }

    fn can_rerun(&self) -> bool {
        false
    }
}

impl Forge {
    fn comments(&self) -> Vec<String> {
        self.done
            .borrow()
            .iter()
            .filter_map(|w| match w {
                Write::Comment { body, .. } => Some(body.clone()),
                _ => None,
            })
            .collect()
    }
}

#[derive(Default)]
struct Bus {
    calls: RefCell<Vec<String>>,
    refuse_hold: bool,
}

impl Notifier for Bus {
    fn working_session(&self, _: &str, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn notice(&self, _: &Notice) -> Result<Sent, String> {
        Ok(Sent::Session)
    }

    fn hold(&self, project: &str, branch: &str, issue: &str, name: &str) -> Result<String, String> {
        self.calls
            .borrow_mut()
            .push(format!("hold {project} {branch} {issue} {name}"));
        if self.refuse_hold {
            return Err("chappe: HTTP 403".into());
        }
        Ok("steward-9".into())
    }

    /// Like chappe, it reads the standard lock form.
    fn lock_marker(&self) -> &'static str {
        "agent-lock"
    }

    fn leave(&self, handle: &str) -> Result<(), String> {
        self.calls.borrow_mut().push(format!("leave {handle}"));
        Ok(())
    }
}

fn target() -> Target {
    Target {
        repo: "acme/shop".into(),
        number: 7,
        branch: "fix/login".into(),
        agent: "lineworker@ci".into(),
        project: Some("shop".into()),
    }
}

#[test]
fn a_claim_is_a_forge_comment_chappe_reads_and_a_session_on_the_branch() {
    let (forge, bus) = (Forge::default(), Bus::default());
    let held = claim(&forge, Some(&bus), target(), T).unwrap();
    let comments = forge.comments();
    assert_eq!(comments.len(), 1);
    let body = &comments[0];
    // The form chappe parses: the marker first, then `key: value` lines.
    assert!(body.starts_with("<!-- agent-lock: claimed -->\n"), "{body}");
    assert!(body.contains("\n- agent: lineworker@ci\n"), "{body}");
    assert!(body.contains("\n- branch: fix/login\n"), "{body}");
    assert!(body.contains("\n- time: 2027-01-15 08:00 UTC"), "{body}");
    assert_eq!(
        bus.calls.borrow().as_slice(),
        ["hold shop fix/login #7 lineworker repairs acme/shop#7"]
    );
    assert_eq!(held.session.as_deref(), Some("steward-9"));

    release(
        &forge,
        Some(&bus),
        held,
        "pushed one commit; the fast check passed",
        T + 600,
    )
    .unwrap();
    let comments = forge.comments();
    let body = &comments[1];
    assert!(
        body.starts_with("<!-- agent-lock: released -->\n"),
        "{body}"
    );
    assert!(body.contains("\n- agent: lineworker@ci\n"), "{body}");
    assert!(body.contains("\n- branch: fix/login\n"), "{body}");
    assert!(
        body.contains("pushed one commit; the fast check passed"),
        "{body}"
    );
    assert!(body.contains("2027-01-15 08:10 UTC"), "{body}");
    assert_eq!(bus.calls.borrow()[1], "leave steward-9");
}

#[test]
fn without_chappe_the_claim_is_the_forge_comment_alone() {
    let forge = Forge::default();
    let mut t = target();
    t.project = None;
    let held = claim(&forge, None, t, T).unwrap();
    assert_eq!(held.session, None);
    release(&forge, None, held, "gave up", T + 60).unwrap();
    assert_eq!(forge.comments().len(), 2);
    // Neutral markers: chappe's lock format is only for a repository a notifier knows.
    let comments = forge.comments();
    assert!(
        comments[0].starts_with("<!-- lineworker: claimed -->\n"),
        "{}",
        comments[0]
    );
    assert!(
        comments[1].starts_with("<!-- lineworker: released -->\n"),
        "{}",
        comments[1]
    );
    assert!(!comments.iter().any(|c| c.contains("agent-lock")));
    // A chappe without a project for the repository is not asked either.
    let (forge, bus) = (Forge::default(), Bus::default());
    let mut t = target();
    t.project = None;
    let _held = claim(&forge, Some(&bus), t, T).unwrap();
    assert!(bus.calls.borrow().is_empty());
}

#[test]
fn a_claim_chappe_refuses_is_released_at_once_and_nothing_may_change() {
    let forge = Forge::default();
    let bus = Bus {
        refuse_hold: true,
        ..Bus::default()
    };
    let error = claim(&forge, Some(&bus), target(), T).unwrap_err();
    assert!(error.contains("HTTP 403"), "{error}");
    let comments = forge.comments();
    assert_eq!(comments.len(), 2, "{comments:?}");
    assert!(comments[1].starts_with("<!-- agent-lock: released -->"));
    assert!(comments[1].contains("chappe: HTTP 403"), "{}", comments[1]);
}

#[test]
fn a_claim_the_forge_refuses_registers_nothing() {
    let forge = Forge {
        fail: true,
        ..Forge::default()
    };
    let bus = Bus::default();
    assert!(claim(&forge, Some(&bus), target(), T).is_err());
    assert!(bus.calls.borrow().is_empty());
}
