//! The chappe notifier: a client of chappe's agent interface for a steward (see chappe's
//! `docs/agent-api.md`).
//!
//! - `GET /v1/sessions?project=&branch=`: who works on a pull request's head branch;
//! - `POST /v1/sessions` with the role `steward`: lineworker's own session, registered once per
//!   project on the first notice (a new registration of the same bot ends the old one);
//! - `POST /v1/messages` with `kind: notice`, `pull`, `head` and `reason`: one notice, which
//!   chappe accepts once per pull request, head commit and reason (`429` for a repeat).
//!
//! - `POST /v1/sessions` with the role `steward` and a branch, and `DELETE /v1/sessions/{handle}`:
//!   holding a branch while lineworker changes it ([`Notifier::hold`]); the holding session
//!   replaces the plain steward session and sends the notices until it leaves.
//!
//! The token comes from a file ([`read_token`]), never from an argument, and is never printed.
//! HTTP stays behind [`Http`], so the tests run against a fake chappe.

use std::cell::RefCell;
use std::fmt;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::notify::{Notice, Notifier, Sent, To};

/// One request to chappe; tests use a fake.
pub trait Http {
    /// Sends `method path` (path and query, starting with `/v1/`) with an optional JSON body;
    /// the status and the body of the answer. `Err` only when no answer came.
    fn send(&self, method: &str, path: &str, body: Option<&Value>)
    -> Result<(u16, String), String>;
}

/// [`Http`] over the network.
pub struct Ureq {
    base: String,
    token: String,
    agent: ureq::Agent,
}

impl Ureq {
    /// A client of the chappe service at `base` (for example `https://chappe.example.com`).
    pub fn new(base: &str, token: String) -> Ureq {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build()
            .into();
        Ureq {
            base: base.trim_end_matches('/').to_string(),
            token,
            agent,
        }
    }
}

impl fmt::Debug for Ureq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ureq")
            .field("base", &self.base)
            .field("token", &"<hidden>")
            .finish()
    }
}

impl Http for Ureq {
    fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, String), String> {
        let url = format!("{}{path}", self.base);
        let req = ureq::http::Request::builder()
            .method(method)
            .uri(&url)
            .header("Accept", "application/json")
            .header("User-Agent", "lineworker")
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {}", self.token))
            .body(body.map(Value::to_string).unwrap_or_default())
            .map_err(|e| format!("{method} {path}: {e}"))?;
        let mut res = self
            .agent
            .run(req)
            .map_err(|e| format!("{method} {path}: {e}"))?;
        let status = res.status().as_u16();
        Ok((status, res.body_mut().read_to_string().unwrap_or_default()))
    }
}

/// Reads the token from `path`: the file's text without surrounding blanks.
pub fn read_token(path: &str) -> Result<String, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("cannot read the token {path}: {e}"))?;
    let token = text.trim();
    if token.is_empty() {
        return Err(format!("the token file {path} is empty"));
    }
    Ok(token.to_string())
}

/// A session as `GET /v1/sessions` lists it; only what lineworker needs.
#[derive(Clone, Debug, Deserialize)]
struct Session {
    handle: String,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    state: String,
}

/// lineworker's own steward session.
#[derive(Clone, Debug)]
struct Steward {
    project: String,
    handle: String,
}

/// Chappe refuses a notice longer than this many characters, the address (`to`) included.
/// The details live in the forge comment; the notice is a short summary and the link.
pub const NOTICE_LIMIT: usize = 600;

/// What chappe adds to the text it counts: the labels ("Изменилось: ", "Кому важно: ",
/// "Ссылка: ") and two newlines are 34 characters; the rest is slack for the address.
const NOTICE_OVERHEAD: usize = 60;

/// Cuts `text` to `max` characters, ending with an ellipsis when it was cut.
pub(crate) fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    if max > 0 {
        cut.push('…');
    }
    cut
}

/// `what` and `why` cut so that with the address and the link they fit `NOTICE_LIMIT`:
/// `why` gives way first, then `what`; the link is kept whole.
fn fit(what: &str, why: &str, spent: usize) -> (String, String) {
    let room = NOTICE_LIMIT.saturating_sub(NOTICE_OVERHEAD + spent);
    let what_len = what.chars().count();
    let why_len = why.chars().count();
    if what_len + why_len <= room {
        return (what.to_string(), why.to_string());
    }
    // `why` is cut first, but keeps up to a quarter of the room.
    let what_room = what_len.min(room - why_len.min(room / 4));
    let what = shorten(what, what_room);
    let why = shorten(why, room.saturating_sub(what.chars().count()));
    (what, why)
}

/// The chappe notifier.
pub struct Chappe<H> {
    http: H,
    steward: RefCell<Option<Steward>>,
}

impl<H: Http> Chappe<H> {
    pub fn new(http: H) -> Chappe<H> {
        Chappe {
            http,
            steward: RefCell::new(None),
        }
    }

    /// Sends a request; the status and the JSON of the answer (`null` when it is not JSON).
    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<(u16, Value), String> {
        let (status, text) = self.http.send(method, path, body)?;
        Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
    }

    /// The handle of lineworker's steward session in `project`, registering it if needed.
    fn steward(&self, project: &str) -> Result<String, String> {
        if let Some(s) = self.steward.borrow().as_ref()
            && s.project == project
        {
            return Ok(s.handle.clone());
        }
        self.register(project, json!({"roles": ["steward"], "project": project}))
    }

    /// Registers a steward session (which ends lineworker's earlier one) and keeps its handle.
    fn register(&self, project: &str, body: Value) -> Result<String, String> {
        let (status, answer) = self.call("POST", "/v1/sessions", Some(&body))?;
        if status != 201 {
            return Err(refused("POST /v1/sessions", status, &answer));
        }
        let handle = answer["handle"]
            .as_str()
            .filter(|h| !h.is_empty())
            .ok_or("POST /v1/sessions: the answer has no handle")?
            .to_string();
        *self.steward.borrow_mut() = Some(Steward {
            project: project.to_string(),
            handle: handle.clone(),
        });
        Ok(handle)
    }
}

impl<H: Http> Notifier for Chappe<H> {
    fn working_session(&self, project: &str, branch: &str) -> Result<Option<String>, String> {
        let path = format!(
            "/v1/sessions?project={}&branch={}",
            encode(project),
            encode(branch)
        );
        let (status, answer) = self.call("GET", &path, None)?;
        if status != 200 {
            return Err(refused(&format!("GET {path}"), status, &answer));
        }
        let sessions: Vec<Session> =
            serde_json::from_value(answer).map_err(|e| format!("GET {path}: {e}"))?;
        // Active first, by the latest signal; bots are not authors.
        Ok(sessions
            .into_iter()
            .find(|s| s.state == "active" && !s.roles.iter().any(|r| r == "steward"))
            .map(|s| s.handle))
    }

    fn notice(&self, notice: &Notice) -> Result<Sent, String> {
        let handle = self.steward(&notice.project)?;
        let to = match &notice.to {
            To::Session(handle) => handle.clone(),
            To::Branch(branch) => format!("branch:{}/{branch}", notice.project),
        };
        let spent = to.chars().count() + notice.link.as_ref().map_or(0, |l| l.chars().count());
        let (what, why) = fit(&notice.what, &notice.why, spent);
        let mut body = json!({
            "handle": handle,
            "kind": "notice",
            "to": to,
            "what": what,
            "why": why,
            "pull": notice.pull,
            "head": notice.head,
            "reason": notice.reason.as_str(),
        });
        if let Some(link) = &notice.link {
            body["link"] = json!(link);
        }
        let (status, answer) = self.call("POST", "/v1/messages", Some(&body))?;
        match status {
            201 if answer["route"] == "owner" => Ok(Sent::Owner),
            201 => Ok(Sent::Session),
            409 => Ok(Sent::Nobody),
            429 if error_of(&answer).starts_with("budget: one notice per pull request") => {
                Ok(Sent::AlreadyTold)
            }
            _ => Err(refused("POST /v1/messages", status, &answer)),
        }
    }

    fn hold(&self, project: &str, branch: &str, issue: &str, name: &str) -> Result<String, String> {
        self.register(
            project,
            json!({
                "roles": ["steward"], "project": project, "branch": branch,
                "issue": issue, "name": name
            }),
        )
    }

    fn leave(&self, handle: &str) -> Result<(), String> {
        let path = format!("/v1/sessions/{}", encode(handle));
        // Forgotten whatever chappe answers, so that later notices come from a plain steward
        // session and not from one that holds a branch.
        {
            let mut steward = self.steward.borrow_mut();
            if steward.as_ref().is_some_and(|s| s.handle == handle) {
                *steward = None;
            }
        }
        let (status, answer) = self.call("DELETE", &path, None)?;
        if !(200..300).contains(&status) {
            return Err(refused(&format!("DELETE {path}"), status, &answer));
        }
        Ok(())
    }
}

fn error_of(answer: &Value) -> &str {
    answer["error"].as_str().unwrap_or_default()
}

fn refused(what: &str, status: u16, answer: &Value) -> String {
    format!("chappe: {what}: HTTP {status} {}", error_of(answer))
        .trim()
        .to_string()
}

/// Percent-encodes a query value: everything but the unreserved characters of RFC 3986.
pub fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
#[path = "chappe_test.rs"]
mod tests;
