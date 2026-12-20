//! Releasing agent claims nobody works on any more.
//!
//! An agent claims an issue with a comment that starts `<!-- agent-lock: claimed -->` (and the
//! label [`LABEL`] on Gitea); when its session dies the claim stays. lineworker releases such a
//! claim with `<!-- agent-lock: released -->` and the reason, and removes the label, when no
//! working session is on the claim's branch, the branch has had no commit for [`STALE_AFTER`]
//! (counted from the claim at the earliest, so a branch not pushed yet is not stale at once)
//! and no pull request from it is open. A claim of a frozen project (the registry's status) is
//! released without the wait, but a live session or an open pull request still keeps it.
//!
//! [`decide`] is a pure function of [`Facts`]; the forge is behind [`ClaimForge`] and the
//! registry behind a closure, so tests use fakes. Nothing is written without `apply`.

use crate::model::Time;
use crate::notify::Notifier;
use crate::time::{parse_rfc3339, utc};

/// The label Gitea shows on a claimed issue.
pub const LABEL: &str = "в-работе";

/// How long a branch may have no commit before its claim is stale.
pub const STALE_AFTER: Time = 48 * 3600;

/// A claim in force.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claim {
    pub number: u64,
    pub branch: String,
    pub agent: String,
    pub claimed_at: Time,
}

/// A comment of an issue, as far as the lock is concerned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockComment {
    pub body: String,
    pub at: Time,
}

/// Everything [`decide`] needs.
#[derive(Clone, Debug)]
pub struct Facts {
    pub claim: Claim,
    /// The time of the branch's last commit; `None` when the branch does not exist.
    pub branch_commit_at: Option<Time>,
    /// A working session of the notifier is on the branch.
    pub live_session: bool,
    pub open_pull: bool,
    /// The registry says the claim's project is frozen.
    pub frozen: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Keep,
    /// Release it, saying why.
    Release(String),
}

pub fn decide(f: &Facts, now: Time) -> Verdict {
    if f.live_session || f.open_pull {
        return Verdict::Keep;
    }
    let branch = &f.claim.branch;
    if f.frozen {
        return Verdict::Release(format!(
            "the project is frozen and no live session or open pull request is on `{branch}`"
        ));
    }
    let last = f
        .branch_commit_at
        .map_or(f.claim.claimed_at, |t| t.max(f.claim.claimed_at));
    if now - last < STALE_AFTER {
        return Verdict::Keep;
    }
    Verdict::Release(format!(
        "no live session is on `{branch}`, it has had no commits for 48 h (last activity {}) \
         and no pull request from it is open",
        utc(last)
    ))
}

/// The claim in force on an issue: the latest lock comment, when it is a claim that names a
/// branch. `comments` are in any order.
pub fn active_claim(number: u64, comments: &[LockComment]) -> Option<Claim> {
    let last = latest_lock(comments)?;
    if lock_kind(&last.body) != Some("claimed") {
        return None;
    }
    Some(Claim {
        number,
        branch: field(&last.body, "branch")?,
        agent: field(&last.body, "agent").unwrap_or_default(),
        claimed_at: last.at,
    })
}

fn latest_lock(comments: &[LockComment]) -> Option<&LockComment> {
    comments
        .iter()
        .filter(|c| lock_kind(&c.body).is_some())
        .max_by_key(|c| c.at)
}

fn latest_lock_kind(comments: &[LockComment]) -> Option<&str> {
    lock_kind(&latest_lock(comments)?.body)
}

fn lock_kind(body: &str) -> Option<&str> {
    body.lines()
        .next()?
        .trim()
        .strip_prefix("<!-- agent-lock: ")?
        .strip_suffix(" -->")
}

/// `key: value` of a line of the claim, bare or as a list item.
fn field(body: &str, key: &str) -> Option<String> {
    body.lines().skip(1).find_map(|l| {
        let l = l.trim().trim_start_matches("- ");
        let v = l.strip_prefix(key)?.strip_prefix(':')?.trim();
        (!v.is_empty()).then(|| v.to_string())
    })
}

/// The comment that releases `claim`.
pub fn release_body(claim: &Claim, reason: &str, now: Time) -> String {
    format!(
        "<!-- agent-lock: released -->\nreleased by lineworker: {reason}.\n\n\
         - agent: lineworker\n- released claim of: {}\n- branch: {}\n- time: {}",
        claim.agent,
        claim.branch,
        utc(now)
    )
}

/// What the sweep reads and writes on the forge; the network stays behind it.
pub trait ClaimForge {
    /// The open issues that carry [`LABEL`], with their comments.
    fn claimed_issues(&self, repo: &str) -> Result<Vec<(u64, Vec<LockComment>)>, String>;
    /// The time of the last commit of `branch`; `None` when there is no such branch.
    fn branch_commit_at(&self, repo: &str, branch: &str) -> Result<Option<Time>, String>;
    fn has_open_pull(&self, repo: &str, branch: &str) -> Result<bool, String>;
    /// Posts the release comment.
    fn post_release(&self, repo: &str, number: u64, body: &str) -> Result<(), String>;
    /// Removes [`LABEL`] from an issue; an issue without it is fine.
    fn remove_label(&self, repo: &str, number: u64) -> Result<(), String>;
}

/// Releases the stale claims of `repo`, whose notifier project is `project`; `frozen` asks
/// the registry whether a project is frozen. One line per claim looked at that is released,
/// would be, or could not be judged. Without a notifier nothing is released: who works on a
/// branch is not known.
pub fn sweep(
    forge: &dyn ClaimForge,
    notifier: Option<&dyn Notifier>,
    frozen: &dyn Fn(&str) -> Result<bool, String>,
    repo: &str,
    project: &str,
    now: Time,
    apply: bool,
) -> Vec<String> {
    let Some(notifier) = notifier else {
        return vec![format!(
            "{repo}: stale claims not looked at: no notifier tells who works on a branch"
        )];
    };
    let issues = match forge.claimed_issues(repo) {
        Ok(i) => i,
        Err(e) => return vec![format!("{repo}: claimed issues could not be read ({e})")],
    };
    let mut notes = Vec::new();
    for (number, comments) in issues {
        if latest_lock_kind(&comments) == Some("released") {
            // A release whose label removal failed: finish it, without a second comment.
            notes.extend(strip_label(forge, repo, number, apply));
            continue;
        }
        let Some(claim) = active_claim(number, &comments) else {
            continue;
        };
        let facts = (|| {
            Ok::<_, String>(Facts {
                branch_commit_at: forge.branch_commit_at(repo, &claim.branch)?,
                live_session: notifier.working_session(project, &claim.branch)?.is_some(),
                open_pull: forge.has_open_pull(repo, &claim.branch)?,
                frozen: frozen(project)?,
                claim: claim.clone(),
            })
        })();
        let facts = match facts {
            Ok(f) => f,
            Err(e) => {
                notes.push(format!("{repo}#{number}: claim left, facts not read ({e})"));
                continue;
            }
        };
        let Verdict::Release(reason) = decide(&facts, now) else {
            continue;
        };
        if !apply {
            notes.push(format!(
                "{repo}#{number}: would release the claim: {reason}"
            ));
            continue;
        }
        let posted = forge
            .post_release(repo, number, &release_body(&claim, &reason, now))
            .and_then(|()| forge.remove_label(repo, number));
        notes.push(match posted {
            Ok(()) => format!("{repo}#{number}: released the claim: {reason}"),
            Err(e) => format!("{repo}#{number}: failed to release the claim: {e}"),
        });
    }
    notes
}

/// Removes the label of an issue whose latest lock is a release.
fn strip_label(forge: &dyn ClaimForge, repo: &str, number: u64, apply: bool) -> Option<String> {
    if !apply {
        return Some(format!(
            "{repo}#{number}: would remove the label of a released claim"
        ));
    }
    match forge.remove_label(repo, number) {
        Ok(()) => Some(format!(
            "{repo}#{number}: removed the label of a released claim"
        )),
        Err(e) => Some(format!("{repo}#{number}: failed to remove the label: {e}")),
    }
}

/// Reads the time of a Gitea commit object (`commit.committer.date`).
pub fn commit_time(branch: &serde_json::Value) -> Option<Time> {
    parse_rfc3339(branch["commit"]["timestamp"].as_str()?)
}

#[cfg(test)]
#[path = "stale_claims_test.rs"]
mod tests;
