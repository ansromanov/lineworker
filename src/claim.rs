//! Claiming a pull request's branch while lineworker changes it, and releasing it.
//!
//! Before lineworker pushes to a branch it posts the standard claim comment on the pull
//! request (`<!-- agent-lock: claimed -->` with `agent: lineworker@<host>`, the branch and the
//! UTC time; chappe reads these from the forge, so other agents' briefings say the branch is
//! taken) and, with chappe configured, registers a short steward session on that branch, so
//! chappe's board shows who holds it. When it finishes or gives up it posts the release comment
//! (`<!-- agent-lock: released -->`) and leaves.
//!
//! Nothing in this version changes a branch: the repair (planned for v0.4) is the caller, as
//! `claim`, the repair, then `release` whatever the repair's outcome.

use crate::act::{Write, Writer};
use crate::model::Time;
use crate::notify::Notifier;
use crate::time::utc;

/// The branch to claim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// `owner/name`.
    pub repo: String,
    pub number: u64,
    pub branch: String,
    /// `lineworker@<host>`.
    pub agent: String,
    /// The notifier's project of the repository; `None` without one.
    pub project: Option<String>,
}

/// A claim in force; give it back with [`release`].
#[derive(Debug, PartialEq, Eq)]
#[must_use = "a claim is released with `release`"]
pub struct Held {
    pub target: Target,
    /// The notifier's session on the branch, if one was registered.
    pub session: Option<String>,
}

/// Claims the branch: the forge comment, then the notifier's session. If the notifier refuses,
/// the claim is released at once and the branch must not be changed.
pub fn claim(
    writer: &dyn Writer,
    notifier: Option<&dyn Notifier>,
    target: Target,
    now: Time,
) -> Result<Held, String> {
    let body = format!(
        "<!-- agent-lock: claimed -->\n**lineworker** is changing this pull request's branch; \
         please leave the branch alone until it releases it.\n\n{}",
        fields(&target, now)
    );
    writer.write(&target.repo, &comment(&target, body))?;
    let session = match (notifier, &target.project) {
        (Some(n), Some(project)) => {
            let held = n.hold(
                project,
                &target.branch,
                &format!("#{}", target.number),
                &format!("lineworker repairs {}#{}", target.repo, target.number),
            );
            match held {
                Ok(handle) => Some(handle),
                Err(e) => {
                    let held = Held {
                        target,
                        session: None,
                    };
                    let why = format!("chappe refused the claim ({e}); nothing was changed");
                    return Err(match release(writer, None, held, &why, now) {
                        Ok(()) => e,
                        Err(e2) => format!("{e}; and the release failed: {e2}"),
                    });
                }
            }
        }
        _ => None,
    };
    Ok(Held { target, session })
}

/// Releases a claim: the release comment saying `outcome`, then the notifier's session leaves.
/// Both are tried; the errors are joined.
pub fn release(
    writer: &dyn Writer,
    notifier: Option<&dyn Notifier>,
    held: Held,
    outcome: &str,
    now: Time,
) -> Result<(), String> {
    let t = &held.target;
    let body = format!(
        "<!-- agent-lock: released -->\n**lineworker** has finished with this pull request's \
         branch: {outcome}.\n\n{}",
        fields(t, now)
    );
    let mut errors = Vec::new();
    if let Err(e) = writer.write(&t.repo, &comment(t, body)) {
        errors.push(e);
    }
    if let (Some(n), Some(handle)) = (notifier, &held.session)
        && let Err(e) = n.leave(handle)
    {
        errors.push(e);
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// The `key: value` lines chappe reads.
fn fields(t: &Target, now: Time) -> String {
    format!(
        "- agent: {}\n- branch: {}\n- time: {}",
        t.agent,
        t.branch,
        utc(now)
    )
}

fn comment(t: &Target, body: String) -> Write {
    Write::Comment {
        number: t.number,
        body,
    }
}

#[cfg(test)]
#[path = "claim_test.rs"]
mod tests;
