//! The chappe notifier: a client of chappe's agent interface for a steward (see chappe's
//! `docs/agent-api.md`).
//!
//! - `GET /v1/sessions?project=&branch=`: who works on a pull request's head branch;
//! - `POST /v1/sessions` with the role `steward` and the name `lineworker`: lineworker's own
//!   session, registered once per project on the first notice and kept across passes while the
//!   process lives; registered again, under the same name, only when chappe answers a notice
//!   with `404` or `410` (a new registration of the same bot ends the old one);
//! - `POST /v1/messages` with `kind: notice`, `pull`, `head` and `reason`: one notice, which
//!   chappe accepts once per pull request, head commit and reason (`429` for a repeat).
//!
//! - `POST /v1/sessions` with the role `steward` and a branch, and `DELETE /v1/sessions/{handle}`:
//!   holding a branch while lineworker changes it ([`Notifier::hold`]); the holding session
//!   replaces the plain steward session and sends the notices until it leaves.
//!
//! The token comes from a file ([`read_token`]), never from an argument, and is never printed.
//! HTTP stays behind [`Http`], so the tests run against a fake chappe.

use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::notify::{Notice, Notifier, Reason, Sent, To};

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
    read_file(path, "token")
}

/// Reads the single-line secret in `path`; `what` ("token", "URL") names it in the errors.
pub fn read_file(path: &str, what: &str) -> Result<String, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("cannot read the {what} {path}: {e}"))?;
    let value = text.trim();
    if value.is_empty() {
        return Err(format!("the {what} file {path} is empty"));
    }
    Ok(value.to_string())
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
pub struct Steward {
    /// Which chappe service and identity registered it, see [`Chappe::with_slot`].
    service: String,
    project: String,
    handle: String,
}

/// The name the steward session carries on the bus, so that every notice shows one identity.
pub const STEWARD_NAME: &str = "lineworker";

/// Where the steward session is kept; clones share it. Each pass builds a new [`Chappe`], so
/// the handle outlives it only in a slot passed on ([`process_slot`]).
#[derive(Clone, Debug, Default)]
pub struct StewardSlot(Arc<Mutex<Option<Steward>>>);

impl StewardSlot {
    fn get(&self) -> Option<Steward> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, steward: Option<Steward>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = steward;
    }
}

/// The slot of this process: the passes of `serve` share one steward session.
pub fn process_slot() -> StewardSlot {
    static SLOT: OnceLock<StewardSlot> = OnceLock::new();
    SLOT.get_or_init(StewardSlot::default).clone()
}

/// Chappe refuses a notice longer than this many characters, the address (`to`) included.
/// The details live in the forge comment; the notice is a short summary and the link.
pub const NOTICE_LIMIT: usize = 600;

/// The label chappe's steward notices put after the pull request (`REASONS` in its steward module).
fn label(reason: Reason) -> &'static str {
    match reason {
        Reason::ChecksRed => "a check is red",
        Reason::MainRed => "the default branch went red after the merge",
        Reason::ReviewThreads => "review threads are unresolved",
        Reason::NotMerging => "green but not merging",
        Reason::AwaitingReview => "only the review marker is missing",
        Reason::HandedOver => "the steward gives up on the pull request",
    }
}

/// The text chappe composes for a notice, and so counts against `NOTICE_LIMIT` (`compose` in
/// its messaging module). For a notice to a branch it counts the note it appends when nobody
/// works on the branch (`Meant for: ...`), assumed present: the worst case. A hand-over to a
/// branch always carries its own note (`handover::meant_for`).
///
/// ```text
/// Changed: {what}
/// Who needs to know: {why}
/// Pull request: {pull} at {first 12 of head}: {label}
/// Link: {link}
/// Meant for: {address}, where nobody works now
/// ```
///
/// For `handed-over` the last line is `Meant for: {address}; a steward's hand-over goes to the
/// owner`.
fn composed(
    n: &Notice,
    what: &str,
    why: &str,
    link: Option<&str>,
    address: Option<&str>,
) -> String {
    let head: String = n.head.chars().take(12).collect();
    let mut text = format!(
        "Changed: {what}\nWho needs to know: {why}\nPull request: {} at {head}: {}",
        n.pull,
        label(n.reason)
    );
    if let Some(link) = link {
        text.push_str(&format!("\nLink: {link}"));
    }
    if let Some(address) = address {
        let note = match n.reason {
            Reason::HandedOver => "; a steward's hand-over goes to the owner",
            _ => ", where nobody works now",
        };
        text.push_str(&format!("\nMeant for: {address}{note}"));
    }
    text
}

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

/// `what` and `why` cut to `room` characters together (at least one each, chappe refuses an
/// empty field): `why` gives way first, but keeps up to a quarter of the room.
fn fit(what: &str, why: &str, room: usize) -> (String, String) {
    let (what_len, why_len) = (what.chars().count(), why.chars().count());
    if what_len + why_len <= room {
        return (what.to_string(), why.to_string());
    }
    let what_room = what_len.min(room - why_len.min((room / 4).max(1)));
    let what = shorten(what, what_room.max(1));
    let why = shorten(why, room.saturating_sub(what.chars().count()).max(1));
    (what, why)
}

/// What a notice is sent as: the address, the texts and the link, cut so that the text chappe
/// composes is at most `NOTICE_LIMIT` characters whatever the address and the link are.
/// Last resorts, in order: the link (the pull request line names the pull request), then the
/// branch address (the notice goes to the owner and `what` names the branch). chappe takes
/// `owner` for a hand-over only, so any other notice that still does not fit is not sent: the
/// error says so and the report shows it.
fn shaped(n: &Notice, to: &str) -> Result<(String, String, String, Option<String>), String> {
    let branch = matches!(n.to, To::Branch(_));
    let room = |link: Option<&str>, address: Option<&str>| {
        NOTICE_LIMIT.saturating_sub(composed(n, "", "", link, address).chars().count())
    };
    let link = n.link.as_deref();
    let address = branch.then_some(to);
    // Two characters at least: one for each of `what` and `why`.
    for link in [link, None] {
        let room = room(link, address);
        if room >= 2 {
            let (what, why) = fit(&n.what, &n.why, room);
            return Ok((to.to_string(), what, why, link.map(str::to_string)));
        }
    }
    if n.reason != Reason::HandedOver {
        return Err(format!(
            "the branch name is too long for a notice within chappe's {NOTICE_LIMIT} characters, \
             and chappe takes `owner` for a hand-over only: not sent"
        ));
    }
    let what = match &n.to {
        To::Branch(b) => format!("for branch {b}: {}", n.what),
        To::Session(_) => n.what.clone(),
    };
    let (what, why) = fit(&what, &n.why, room(None, None).max(2));
    Ok(("owner".to_string(), what, why, None))
}

/// `what` (at most 300 characters) and `why` (at most 200) of a digest notice, squeezed from the
/// plain text of [`crate::stats::digest`]: the counts of what is stuck and of open problems, and
/// the line of the last 24 hours. The details stay on the stats page.
pub fn squeeze_digest(text: &str) -> (String, String) {
    if text.starts_with("lineworker owner digest\n") {
        let text = text.trim();
        let split = text
            .char_indices()
            .nth(300)
            .map(|(index, _)| index)
            .unwrap_or(text.len());
        return (
            shorten(&text[..split], 300),
            shorten(text[split..].trim(), 200),
        );
    }
    let count = |tail: &str| {
        text.lines()
            .find(|l| l.ends_with(tail))
            .and_then(|l| l.split_whitespace().next()?.parse::<usize>().ok())
            .unwrap_or(0)
    };
    let what = format!(
        "{} pull request(s) stuck, {} open problem(s); details at the stats page",
        count("pull request(s) stuck:"),
        count("open problem(s):")
    );
    let why = text
        .lines()
        .find(|l| l.starts_with("Last 24 h"))
        .unwrap_or("lineworker's periodic digest");
    (shorten(&what, 300), shorten(why, 200))
}

/// Keep every owner-stage entry in chappe's two notice fields, or reject the whole digest.
pub fn owner_digest_fields(text: &str) -> Result<(String, String), String> {
    let text = text.trim();
    let count = text.chars().count();
    if count > 500 {
        let links = text
            .lines()
            .skip(1)
            .filter_map(|line| line.split_whitespace().next())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "owner digest exceeds chappe's 300/200 character limits; not sent (entries: {links})"
        ));
    }
    let split = text
        .char_indices()
        .nth(300)
        .map(|(index, _)| index)
        .unwrap_or(text.len());
    Ok((text[..split].to_string(), text[split..].to_string()))
}

/// Assemble the owner digest notice without shortening any PR entry.
pub fn owner_digest_body(handle: &str, text: &str) -> Result<Value, String> {
    let (what, why) = owner_digest_fields(text)?;
    Ok(json!({
        "handle": handle, "kind": "notice", "to": "owner",
        "what": what, "why": why, "reason": "digest"
    }))
}

/// The body of the digest notice: to the owner, reason `digest`, no pull and no head (chappe
/// refuses both for it).
pub fn digest_body(handle: &str, text: &str) -> Value {
    let (what, why) = squeeze_digest(text);
    json!({
        "handle": handle, "kind": "notice", "to": "owner",
        "what": what, "why": why, "reason": "digest"
    })
}

/// The chappe notifier.
pub struct Chappe<H> {
    http: H,
    steward: StewardSlot,
    service: String,
}

impl<H: Http> Chappe<H> {
    pub fn new(http: H) -> Chappe<H> {
        Chappe::with_slot(http, StewardSlot::default(), "")
    }

    /// A client that keeps its steward session in `steward`, which later passes share.
    /// `service` names the chappe service and the identity (the URL and the token file's
    /// path, never the token): a session registered under another `service` is not reused.
    pub fn with_slot(http: H, steward: StewardSlot, service: &str) -> Chappe<H> {
        Chappe {
            http,
            steward,
            service: service.to_string(),
        }
    }

    /// Sends a request; the status and the JSON of the answer (`null` when it is not JSON).
    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<(u16, Value), String> {
        let (status, text) = self.http.send(method, path, body)?;
        Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
    }

    /// The handle of lineworker's steward session in `project`, registering it if needed.
    fn steward(&self, project: &str) -> Result<String, String> {
        if let Some(s) = self.steward.get()
            && s.service == self.service
            && s.project == project
        {
            return Ok(s.handle.clone());
        }
        self.register(
            project,
            json!({
                "roles": ["steward"], "project": project,
                "name": STEWARD_NAME, "name_by_hand": true
            }),
        )
    }

    /// Sends a digest to the owner as a notice with the reason `digest`, from the steward session
    /// of `project`. chappe takes one per bot per 20 hours (`429`, code `steward-digest`): that is
    /// an error for the caller to report. An owner digest that exceeds the combined 500-character
    /// limit is rejected before any request, so no pull request entries are silently omitted.
    pub fn digest(&self, project: &str, text: &str) -> Result<(), String> {
        let mut body = owner_digest_body("", text)?;
        body["handle"] = json!(self.steward(project)?);
        let mut answer = self.call("POST", "/v1/messages", Some(&body))?;
        if matches!(answer.0, 404 | 410) {
            self.steward.set(None);
            body["handle"] = json!(self.steward(project)?);
            answer = self.call("POST", "/v1/messages", Some(&body))?;
        }
        match answer.0 {
            201 => Ok(()),
            status => Err(refused("POST /v1/messages", status, &answer.1)),
        }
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
        self.steward.set(Some(Steward {
            service: self.service.clone(),
            project: project.to_string(),
            handle: handle.clone(),
        }));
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
        let to = match &notice.to {
            To::Session(handle) => handle.clone(),
            To::Branch(branch) => format!("branch:{}/{branch}", notice.project),
        };
        let (to, what, why, link) = shaped(notice, &to)?;
        let mut body = json!({
            "handle": "",
            "kind": "notice",
            "to": to,
            "what": what,
            "why": why,
            "pull": notice.pull,
            "head": notice.head,
            "reason": notice.reason.as_str(),
        });
        if let Some(link) = &link {
            body["link"] = json!(link);
        }
        body["handle"] = json!(self.steward(&notice.project)?);
        let (mut status, mut answer) = self.call("POST", "/v1/messages", Some(&body))?;
        // The steward session is gone (`410` ended, `404` unknown): chappe dropped it, so
        // register again under the same name and send once more.
        if matches!(status, 404 | 410) {
            self.steward.set(None);
            body["handle"] = json!(self.steward(&notice.project)?);
            (status, answer) = self.call("POST", "/v1/messages", Some(&body))?;
        }
        match status {
            201 if answer["route"] == "owner" => Ok(Sent::Owner),
            201 if answer["route"] == "developers" => Ok(Sent::Developers),
            201 if answer["route"] == "dormant" => Ok(Sent::Dormant),
            201 => Ok(Sent::Session),
            409 => Ok(Sent::Nobody),
            429 if error_of(&answer).starts_with("budget: one notice per pull request") => {
                Ok(Sent::AlreadyTold)
            }
            _ => Err(refused("POST /v1/messages", status, &answer)),
        }
    }

    /// chappe reads the standard lock comment from the forge.
    fn lock_marker(&self) -> &'static str {
        "agent-lock"
    }

    fn can_hold(&self) -> bool {
        true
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
        if self.steward.get().is_some_and(|s| s.handle == handle) {
            self.steward.set(None);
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
