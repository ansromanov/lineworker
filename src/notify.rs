//! Telling people, through a notifier: the author's working session first, the owner when
//! lineworker gives up. The only notifier is [chappe](https://github.com/ansromanov/chappe)
//! (see [`crate::chappe`]); without one configured the notifier is `none` and lineworker works
//! alone, writing only to the forge.
//!
//! The decisions stay pure: [`crate::act::plan`] says what to tell as a [`Notice`], and a
//! [`Notifier`] sends it, so tests use a fake.

use crate::classify::Class;

/// Why lineworker writes about a pull request: the closed list of chappe's steward reasons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// A required check is red (also: removed from the queue for a failed check).
    ChecksRed,
    /// The default branch went red after a merge.
    MainRed,
    /// Review threads are unresolved.
    ReviewThreads,
    /// Not merging for another reason (a conflict, not queued, not reviewed, or lineworker
    /// gives up on it).
    NotMerging,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::ChecksRed => "checks-red",
            Reason::MainRed => "main-red",
            Reason::ReviewThreads => "review-threads",
            Reason::NotMerging => "not-merging",
        }
    }

    /// The reason of telling the author about a pull request in `class`.
    pub fn of(class: Class) -> Reason {
        match class {
            Class::Red | Class::RemovedFromQueue => Reason::ChecksRed,
            Class::UnresolvedThreads => Reason::ReviewThreads,
            Class::Conflict | Class::NotQueued | Class::NotReviewed => Reason::NotMerging,
        }
    }
}

/// Whom a notice is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum To {
    /// One session, by its handle: the author's working session.
    Session(String),
    /// Whoever works on this branch of the project now, or the owner when nobody does.
    Branch(String),
}

/// One message about a pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    /// The notifier's project of the repository (chappe's project).
    pub project: String,
    pub to: To,
    /// `owner/repo#number`.
    pub pull: String,
    /// The full head commit id the notice is about; with `pull` and `reason` it makes the
    /// notice once only.
    pub head: String,
    pub reason: Reason,
    /// What is wrong.
    pub what: String,
    /// Why the receiver is told, and what lineworker will do.
    pub why: String,
    /// The pull request's page.
    pub link: Option<String>,
}

/// What became of a notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    /// A working session got it.
    Session,
    /// Nobody works on the branch: the owner got it.
    Owner,
    /// The same notice (pull request, head, reason) was sent before; nothing was sent now.
    AlreadyTold,
    /// There is nobody to deliver it to (the session ended, no such project).
    Nobody,
}

impl Sent {
    pub fn describe(self) -> &'static str {
        match self {
            Sent::Session => "its session got it",
            Sent::Owner => "nobody works there, so the owner got it",
            Sent::AlreadyTold => "it was told before",
            Sent::Nobody => "there was nobody to tell",
        }
    }
}

/// Sends notices; the network stays behind this.
pub trait Notifier {
    /// The handle of a working (active, not idle) session on `branch` of `project`, leaving
    /// out bots (stewards, lineworker itself). Reads only; asked in a dry run too.
    fn working_session(&self, project: &str, branch: &str) -> Result<Option<String>, String>;

    /// Sends a notice.
    fn notice(&self, notice: &Notice) -> Result<Sent, String>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_class_has_the_reason_chappe_knows() {
        assert_eq!(Reason::of(Class::Red).as_str(), "checks-red");
        assert_eq!(Reason::of(Class::RemovedFromQueue).as_str(), "checks-red");
        assert_eq!(
            Reason::of(Class::UnresolvedThreads).as_str(),
            "review-threads"
        );
        for class in [Class::Conflict, Class::NotQueued, Class::NotReviewed] {
            assert_eq!(Reason::of(class).as_str(), "not-merging");
        }
        assert_eq!(Reason::MainRed.as_str(), "main-red");
    }
}
