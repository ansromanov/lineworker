//! A notifier that POSTs JSON to a URL, so any chat or bus can be plugged in instead of chappe.
//!
//! A webhook cannot answer "told before" the way chappe does, so it carries only what already
//! has a marker comment per head: the hand-over of a pull request to a person. The notice about a
//! red default branch is not sent (it stays in the run report), and nobody's working session is
//! known, so no author is told first. See docs/design.md ("Notifiers").

use std::time::Duration;

use serde_json::{Value, json};

use crate::notify::{Notice, Notifier, Reason, Sent};

/// The body of a notice.
pub fn payload(notice: &Notice) -> Value {
    json!({
        "event": "lineworker.notice",
        "repository": notice.pull.rsplit_once('#').map_or(notice.pull.as_str(), |(r, _)| r),
        "pull": notice.pull,
        "head": notice.head,
        "reason": notice.reason.as_str(),
        "what": notice.what,
        "why": notice.why,
        "link": notice.link,
        "text": format!("{} {}", notice.what.trim(), notice.why.trim()).trim(),
    })
}

/// The body of the digest.
pub fn digest_payload(text: &str) -> Value {
    json!({ "event": "lineworker.digest", "text": text })
}

/// Whether a digest is due: `every` seconds since the last one (`last`).
pub fn digest_due(every: i64, last: i64, now: i64) -> bool {
    now - last >= every
}

/// Posts a JSON body; the network stays behind this.
pub trait Post {
    /// The HTTP status of the answer.
    fn post(&self, body: &Value) -> Result<u16, String>;
}

pub struct Webhook<P> {
    post: P,
}

impl<P: Post> Webhook<P> {
    pub fn new(post: P) -> Webhook<P> {
        Webhook { post }
    }
}

impl<P: Post> Webhook<P> {
    /// Posts the digest text.
    pub fn digest(&self, text: &str) -> Result<(), String> {
        match self.post.post(&digest_payload(text))? {
            200..=299 => Ok(()),
            status => Err(format!("the webhook answered HTTP {status}")),
        }
    }
}

impl<P: Post> Notifier for Webhook<P> {
    /// A webhook does not know who works on a branch.
    fn working_session(&self, _project: &str, _branch: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn notice(&self, notice: &Notice) -> Result<Sent, String> {
        // No "told before" answer, so no notice that is repeated on every run.
        if notice.reason == Reason::MainRed {
            return Ok(Sent::Nobody);
        }
        match self.post.post(&payload(notice))? {
            200..=299 => Ok(Sent::Owner),
            status => Err(format!("the webhook answered HTTP {status}")),
        }
    }
}

/// [`Post`] over the network. The URL may hold a secret, so it is never printed.
pub struct UreqPost {
    url: String,
    agent: ureq::Agent,
}

impl UreqPost {
    pub fn new(url: &str) -> UreqPost {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build()
            .into();
        UreqPost {
            url: url.trim().to_string(),
            agent,
        }
    }
}

impl Post for UreqPost {
    fn post(&self, body: &Value) -> Result<u16, String> {
        let res = self
            .agent
            .post(&self.url)
            .header("Content-Type", "application/json")
            .header("User-Agent", "lineworker")
            .send(body.to_string())
            // The error text of the transport can quote the URL: say only that it failed.
            .map_err(|_| "the webhook could not be reached".to_string())?;
        Ok(res.status().as_u16())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::To;
    use std::cell::RefCell;

    struct Fake {
        got: RefCell<Vec<Value>>,
        status: u16,
    }

    #[test]
    fn the_digest_is_posted_as_its_own_event_and_is_due_after_a_period() {
        let fake = Fake {
            got: RefCell::new(vec![]),
            status: 200,
        };
        Webhook::new(&fake).digest("2 stuck").unwrap();
        assert_eq!(
            fake.got.borrow()[0],
            json!({"event": "lineworker.digest", "text": "2 stuck"})
        );
        let bad = Fake {
            got: RefCell::new(vec![]),
            status: 500,
        };
        assert!(Webhook::new(&bad).digest("x").is_err());
        assert!(!digest_due(3600, 1000, 4599));
        assert!(digest_due(3600, 1000, 4600));
    }

    impl Post for &Fake {
        fn post(&self, body: &Value) -> Result<u16, String> {
            self.got.borrow_mut().push(body.clone());
            Ok(self.status)
        }
    }

    fn notice(reason: Reason) -> Notice {
        Notice {
            project: "shop".into(),
            to: To::Branch("feature".into()),
            pull: "acme/shop#7".into(),
            head: "abc123".into(),
            reason,
            what: "CI is red.".into(),
            why: "lineworker hands it over.".into(),
            link: Some("https://example.test/pull/7".into()),
        }
    }

    #[test]
    fn a_hand_over_is_posted_with_everything_a_chat_needs() {
        let fake = Fake {
            got: RefCell::new(vec![]),
            status: 204,
        };
        let sent = Webhook::new(&fake)
            .notice(&notice(Reason::ChecksRed))
            .unwrap();
        assert_eq!(sent, Sent::Owner);
        let got = fake.got.borrow();
        assert_eq!(got.len(), 1);
        let b = &got[0];
        assert_eq!(b["repository"], "acme/shop");
        assert_eq!(b["pull"], "acme/shop#7");
        assert_eq!(b["head"], "abc123");
        assert_eq!(b["reason"], "checks-red");
        assert_eq!(b["link"], "https://example.test/pull/7");
        assert_eq!(b["text"], "CI is red. lineworker hands it over.");
    }

    #[test]
    fn a_red_default_branch_is_not_sent() {
        let fake = Fake {
            got: RefCell::new(vec![]),
            status: 200,
        };
        let sent = Webhook::new(&fake)
            .notice(&notice(Reason::MainRed))
            .unwrap();
        assert_eq!(sent, Sent::Nobody);
        assert!(fake.got.borrow().is_empty());
    }

    #[test]
    fn a_refusing_endpoint_is_an_error_and_nobody_works_on_a_branch() {
        let fake = Fake {
            got: RefCell::new(vec![]),
            status: 500,
        };
        let w = Webhook::new(&fake);
        assert!(
            w.notice(&notice(Reason::NotMerging))
                .unwrap_err()
                .contains("HTTP 500")
        );
        assert_eq!(w.working_session("p", "b"), Ok(None));
        // A claim on a repository it knows keeps lineworker's own marker.
        assert_eq!(w.lock_marker(), "lineworker");
    }
}
