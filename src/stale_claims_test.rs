//! Tests of `stale_claims.rs`: the decision over facts, and the sweep through fakes.

use std::cell::RefCell;

use super::*;
use crate::notify::{Notice, Notifier, Sent};

const NOW: Time = 1_800_000_000;
const H: Time = 3600;

fn claim() -> Claim {
    Claim {
        number: 231,
        branch: "feat/x".into(),
        agent: "claude2@host".into(),
        claimed_at: NOW - 100 * H,
    }
}

fn facts() -> Facts {
    Facts {
        claim: claim(),
        branch_commit_at: Some(NOW - 49 * H),
        live_session: false,
        open_pull: false,
        frozen: false,
    }
}

fn reason(v: Verdict) -> String {
    match v {
        Verdict::Release(r) => r,
        Verdict::Keep => panic!("kept"),
    }
}

#[test]
fn a_stale_claim_is_released_with_the_reason() {
    let r = reason(decide(&facts(), NOW));
    assert!(r.contains("no live session"), "{r}");
    assert!(r.contains("feat/x") && r.contains("48 h"), "{r}");
}

#[test]
fn a_live_session_keeps_the_claim() {
    let f = Facts {
        live_session: true,
        ..facts()
    };
    assert_eq!(decide(&f, NOW), Verdict::Keep);
}

#[test]
fn a_recent_commit_keeps_the_claim() {
    let f = Facts {
        branch_commit_at: Some(NOW - 47 * H),
        ..facts()
    };
    assert_eq!(decide(&f, NOW), Verdict::Keep);
}

#[test]
fn exactly_48_hours_is_stale() {
    let f = Facts {
        branch_commit_at: Some(NOW - 48 * H),
        ..facts()
    };
    assert!(matches!(decide(&f, NOW), Verdict::Release(_)));
}

#[test]
fn an_open_pull_request_keeps_the_claim() {
    let f = Facts {
        open_pull: true,
        ..facts()
    };
    assert_eq!(decide(&f, NOW), Verdict::Keep);
}

#[test]
fn a_branch_never_pushed_counts_from_the_claim() {
    let young = Facts {
        branch_commit_at: None,
        claim: Claim {
            claimed_at: NOW - H,
            ..claim()
        },
        ..facts()
    };
    assert_eq!(decide(&young, NOW), Verdict::Keep);
    let old = Facts {
        branch_commit_at: None,
        ..facts()
    };
    assert!(matches!(decide(&old, NOW), Verdict::Release(_)));
}

#[test]
fn an_old_branch_under_a_fresh_claim_is_kept() {
    let f = Facts {
        claim: Claim {
            claimed_at: NOW - H,
            ..claim()
        },
        ..facts()
    };
    assert_eq!(decide(&f, NOW), Verdict::Keep);
}

#[test]
fn a_frozen_project_is_released_without_the_wait() {
    let f = Facts {
        frozen: true,
        branch_commit_at: Some(NOW - H),
        ..facts()
    };
    assert!(reason(decide(&f, NOW)).contains("frozen"));
}

#[test]
fn a_frozen_project_still_keeps_a_live_session_and_an_open_pull_request() {
    for f in [
        Facts {
            frozen: true,
            live_session: true,
            ..facts()
        },
        Facts {
            frozen: true,
            open_pull: true,
            ..facts()
        },
    ] {
        assert_eq!(decide(&f, NOW), Verdict::Keep);
    }
}

fn comment(body: &str, at: Time) -> LockComment {
    LockComment {
        body: body.into(),
        at,
    }
}

const CLAIMED: &str = "<!-- agent-lock: claimed -->\nagent: claude2@host\nworktree: /w\nbranch: feat/x\ntime: 2026-12-20T20:00:00Z";

#[test]
fn the_latest_lock_comment_decides_whether_a_claim_is_in_force() {
    let c = active_claim(231, &[comment("hello", 1), comment(CLAIMED, NOW - 5 * H)]).unwrap();
    assert_eq!(
        (c.branch.as_str(), c.agent.as_str(), c.claimed_at),
        ("feat/x", "claude2@host", NOW - 5 * H)
    );
    let released = comment("<!-- agent-lock: released -->\nreason", NOW - H);
    assert!(active_claim(231, &[comment(CLAIMED, NOW - 5 * H), released]).is_none());
}

#[test]
fn a_claim_in_the_list_form_is_read_and_one_without_a_branch_is_not_a_claim() {
    let listed = "<!-- agent-lock: claimed -->\n- agent: a@h\n- branch: fix/y\n- time: t";
    let c = active_claim(1, &[comment(listed, 5)]).unwrap();
    assert_eq!((c.branch.as_str(), c.agent.as_str()), ("fix/y", "a@h"));
    assert!(active_claim(1, &[comment("<!-- agent-lock: claimed -->\nagent: a", 5)]).is_none());
}

#[test]
fn the_release_comment_carries_the_marker_and_the_reason() {
    let body = release_body(&claim(), "no live session", NOW);
    assert!(
        body.starts_with("<!-- agent-lock: released -->\n"),
        "{body}"
    );
    assert!(body.contains("no live session") && body.contains("claude2@host"));
}

#[derive(Default)]
struct Fake {
    /// The issues that carry the label.
    claims: RefCell<Vec<(u64, Vec<LockComment>)>>,
    commit: Option<Time>,
    pull: bool,
    fail_release: bool,
    /// How many label removals fail before one works.
    unlabel_failures: std::cell::Cell<u32>,
    released: RefCell<Vec<(u64, String)>>,
}

impl ClaimForge for Fake {
    fn claimed_issues(&self, _repo: &str) -> Result<Vec<(u64, Vec<LockComment>)>, String> {
        Ok(self.claims.borrow().clone())
    }
    fn branch_commit_at(&self, _repo: &str, _branch: &str) -> Result<Option<Time>, String> {
        Ok(self.commit)
    }
    fn has_open_pull(&self, _repo: &str, _branch: &str) -> Result<bool, String> {
        Ok(self.pull)
    }
    fn post_release(&self, _repo: &str, number: u64, body: &str) -> Result<(), String> {
        if self.fail_release {
            return Err("HTTP 403".into());
        }
        self.released.borrow_mut().push((number, body.to_string()));
        for (n, comments) in self.claims.borrow_mut().iter_mut() {
            if *n == number {
                comments.push(comment(body, NOW));
            }
        }
        Ok(())
    }
    fn remove_label(&self, _repo: &str, number: u64) -> Result<(), String> {
        if self.unlabel_failures.get() > 0 {
            self.unlabel_failures.set(self.unlabel_failures.get() - 1);
            return Err("HTTP 502".into());
        }
        self.claims.borrow_mut().retain(|(n, _)| *n != number);
        Ok(())
    }
}

struct Bus(bool);

impl Notifier for Bus {
    fn working_session(&self, _: &str, _: &str) -> Result<Option<String>, String> {
        Ok(self.0.then(|| "s1".to_string()))
    }
    fn notice(&self, _: &Notice) -> Result<Sent, String> {
        Ok(Sent::Session)
    }
}

fn stale_fake() -> Fake {
    Fake {
        claims: RefCell::new(vec![(231, vec![comment(CLAIMED, NOW - 100 * H)])]),
        commit: Some(NOW - 60 * H),
        ..Fake::default()
    }
}

fn sweep_with(fake: &Fake, bus: &Bus, frozen: bool, apply: bool) -> Vec<String> {
    sweep(
        fake,
        Some(bus),
        &|_: &str| Ok(frozen),
        "acme/shop",
        "shop",
        NOW,
        apply,
    )
}

#[test]
fn the_sweep_releases_a_stale_claim_and_reports_it() {
    let fake = stale_fake();
    let notes = sweep_with(&fake, &Bus(false), false, true);
    let done = fake.released.borrow();
    assert_eq!(done.len(), 1);
    assert!(done[0].1.starts_with("<!-- agent-lock: released -->"));
    assert!(
        notes[0].contains("#231") && notes[0].contains("released"),
        "{notes:?}"
    );
}

#[test]
fn a_dry_run_writes_nothing() {
    let fake = stale_fake();
    let notes = sweep_with(&fake, &Bus(false), false, false);
    assert!(fake.released.borrow().is_empty());
    assert!(notes[0].contains("would release"), "{notes:?}");
}

#[test]
fn a_live_session_a_recent_commit_or_a_pull_request_leave_the_claim() {
    let live = stale_fake();
    sweep_with(&live, &Bus(true), false, true);
    let recent = Fake {
        commit: Some(NOW - H),
        ..stale_fake()
    };
    sweep_with(&recent, &Bus(false), false, true);
    let pull = Fake {
        pull: true,
        ..stale_fake()
    };
    sweep_with(&pull, &Bus(false), false, true);
    for f in [live, recent, pull] {
        assert!(f.released.borrow().is_empty());
    }
}

#[test]
fn without_a_notifier_nothing_is_released() {
    // Whether somebody works on the branch is not known: never guess.
    let fake = stale_fake();
    let notes = sweep(
        &fake,
        None,
        &|_: &str| Ok(false),
        "acme/shop",
        "shop",
        NOW,
        true,
    );
    assert!(fake.released.borrow().is_empty());
    assert!(notes.iter().any(|n| n.contains("no notifier")), "{notes:?}");
}

#[test]
fn a_frozen_project_is_released_at_once() {
    let fake = Fake {
        commit: Some(NOW - H),
        ..stale_fake()
    };
    sweep_with(&fake, &Bus(false), true, true);
    assert_eq!(fake.released.borrow().len(), 1);
}

#[test]
fn an_unreadable_fact_leaves_the_claim_and_a_failed_release_is_reported() {
    struct Down(Fake);
    impl ClaimForge for Down {
        fn claimed_issues(&self, r: &str) -> Result<Vec<(u64, Vec<LockComment>)>, String> {
            self.0.claimed_issues(r)
        }
        fn branch_commit_at(&self, _: &str, _: &str) -> Result<Option<Time>, String> {
            Err("HTTP 500".into())
        }
        fn has_open_pull(&self, r: &str, b: &str) -> Result<bool, String> {
            self.0.has_open_pull(r, b)
        }
        fn post_release(&self, r: &str, n: u64, b: &str) -> Result<(), String> {
            self.0.post_release(r, n, b)
        }
        fn remove_label(&self, r: &str, n: u64) -> Result<(), String> {
            self.0.remove_label(r, n)
        }
    }
    let down = Down(stale_fake());
    let notes = sweep(
        &down,
        Some(&Bus(false)),
        &|_: &str| Ok(false),
        "a/b",
        "b",
        NOW,
        true,
    );
    assert!(down.0.released.borrow().is_empty());
    assert!(notes[0].contains("HTTP 500"), "{notes:?}");

    let fake = Fake {
        fail_release: true,
        ..stale_fake()
    };
    let notes = sweep_with(&fake, &Bus(false), false, true);
    assert!(
        notes[0].contains("failed") && notes[0].contains("HTTP 403"),
        "{notes:?}"
    );
}

#[test]
fn a_label_left_after_a_release_is_removed_by_the_next_sweep_without_a_second_comment() {
    let fake = Fake {
        unlabel_failures: std::cell::Cell::new(1),
        ..stale_fake()
    };
    let notes = sweep_with(&fake, &Bus(false), false, true);
    assert!(
        notes[0].contains("failed") && notes[0].contains("HTTP 502"),
        "{notes:?}"
    );
    assert_eq!(fake.claims.borrow().len(), 1, "label still there");
    let notes = sweep_with(&fake, &Bus(false), false, true);
    assert!(notes[0].contains("removed the label"), "{notes:?}");
    assert!(fake.claims.borrow().is_empty());
    sweep_with(&fake, &Bus(false), false, true);
    assert_eq!(fake.released.borrow().len(), 1, "one released comment only");
}
