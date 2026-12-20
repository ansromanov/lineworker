//! Telling people, through a notifier: the author's working session first, the owner in a
//! batched digest when lineworker gives up. A notifier is an optional adapter:
//! [chappe](https://github.com/ansromanov/chappe)
//! (see [`crate::chappe`]) or a generic webhook (see [`crate::webhook`]); without one configured
//! the notifier is `none` and lineworker works alone, writing only to the forge.
//!
//! The decisions stay pure: [`crate::act::plan`] says what to tell as a [`Notice`], and a
//! [`Notifier`] sends it, so tests use a fake.

use crate::classify::Class;
use crate::decide::NotifyTo;
use crate::mainline::{MainInput, MainState, RedReason};
use crate::time::clock;

/// Why lineworker writes about a pull request: the closed list of chappe's steward reasons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// A required check is red (also: removed from the queue for a failed check).
    ChecksRed,
    /// The default branch went red after a merge.
    MainRed,
    /// Review threads are unresolved.
    ReviewThreads,
    /// Not merging for another reason (a conflict, not queued, not reviewed).
    NotMerging,
    /// Only the review marker is missing: chappe routes it to the branch, then the developers,
    /// then the coordinator, never the owner (chappe 0.11 or later; before, it refuses the reason).
    AwaitingReview,
    /// lineworker gives up on the pull request and hands it to a person (chappe 0.10.0 or
    /// later; the notice goes to the owner, meant for the branch).
    HandedOver,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::ChecksRed => "checks-red",
            Reason::MainRed => "main-red",
            Reason::ReviewThreads => "review-threads",
            Reason::NotMerging => "not-merging",
            Reason::AwaitingReview => "awaiting-review",
            Reason::HandedOver => "handed-over",
        }
    }

    /// The reason of telling the author about a pull request in `class`.
    pub fn of(class: Class) -> Reason {
        match class {
            Class::Red | Class::RemovedFromQueue => Reason::ChecksRed,
            Class::UnresolvedThreads => Reason::ReviewThreads,
            Class::AwaitingReview => Reason::AwaitingReview,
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
    /// Nobody works on the branch: chappe offered it to the project's developers (the first to
    /// take it owns it; untaken, the owner gets it).
    Developers,
    /// Nobody works on the branch now, but a session ended on it recently: chappe queued the
    /// notice for it and asked its machine to resume it. It may not resume (no host, the session
    /// is open elsewhere), so the offer grace still runs.
    Dormant,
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
            Sent::Developers => "nobody works there, so it was offered to the project's developers",
            Sent::Dormant => "its session was asked to resume",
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

    /// The first word of the marker of a claim comment (`<!-- {word}: claimed -->`) on a
    /// repository this notifier knows: lineworker's own unless the notifier reads another
    /// lock form from the forge (chappe reads `agent-lock`).
    fn lock_marker(&self) -> &'static str {
        "lineworker"
    }

    /// Whether [`Notifier::hold`] works here, so that a claim registers a session.
    fn can_hold(&self) -> bool {
        false
    }

    /// Registers lineworker on `branch` of `project` while it changes the branch, so that the
    /// notifier's board shows who holds it; the handle to [`Notifier::leave`] with.
    fn hold(
        &self,
        _project: &str,
        _branch: &str,
        _issue: &str,
        _name: &str,
    ) -> Result<String, String> {
        Err("this notifier cannot hold a branch".into())
    }

    /// Ends a session [`Notifier::hold`] registered.
    fn leave(&self, _handle: &str) -> Result<(), String> {
        Err("this notifier cannot hold a branch".into())
    }
}

/// A notifier that counts the notices it sends (`lineworker_notifications_total`).
pub struct Counted<'a> {
    pub inner: &'a dyn Notifier,
    pub name: &'static str,
}

impl Notifier for Counted<'_> {
    fn working_session(&self, project: &str, branch: &str) -> Result<Option<String>, String> {
        self.inner.working_session(project, branch)
    }

    fn notice(&self, notice: &Notice) -> Result<Sent, String> {
        let sent = self.inner.notice(notice);
        let outcome = match &sent {
            Ok(Sent::Session) => "session",
            Ok(Sent::Owner) => "owner",
            Ok(Sent::Developers) => "developers",
            Ok(Sent::Dormant) => "dormant",
            Ok(Sent::AlreadyTold) => "already_told",
            Ok(Sent::Nobody) => "nobody",
            Err(_) => "failed",
        };
        crate::metrics::notification(self.name, outcome);
        sent
    }

    fn lock_marker(&self) -> &'static str {
        self.inner.lock_marker()
    }

    fn can_hold(&self) -> bool {
        self.inner.can_hold()
    }

    fn hold(&self, project: &str, branch: &str, issue: &str, name: &str) -> Result<String, String> {
        self.inner.hold(project, branch, issue, name)
    }

    fn leave(&self, handle: &str) -> Result<(), String> {
        self.inner.leave(handle)
    }
}

/// The notice about a red default branch: about the merge it went red after (the commit the
/// branch was at when it turned red, and the pull request its subject names, `(#N)`), to
/// whoever works on the default branch, which is normally nobody, so the owner. chappe takes
/// it once per pull request, commit and reason, which makes it once per red period however
/// often lineworker runs. An error says why there is no notice to send.
pub fn main_red(
    input: &MainInput,
    main: &MainState,
    default_branch: &str,
    to: &NotifyTo,
) -> Result<Notice, String> {
    let red = main.red.as_ref().ok_or("the default branch is not red")?;
    // A failed scheduled run names the first commit after the last passing run: the history read
    // anchors the red period, so it is the same commit (and one notice) on every red night.
    let commit = if red.reason == RedReason::ScheduledRunFailed {
        let green = input.scheduled_green_sha.as_deref().ok_or(
            "a failed scheduled run does not say after which merge the default branch turned red: \
             no passing scheduled run is in the history read",
        )?;
        let at = input.commits.iter().position(|c| c.sha == green).ok_or(
            "the commit of the last passing scheduled run is not among the recent commits",
        )?;
        input
            .commits
            .get(at + 1)
            .ok_or("no commit of the default branch came after the last passing scheduled run")?
    } else {
        input
            .commits
            .iter()
            .filter(|c| c.at <= red.since)
            .max_by_key(|c| c.at)
            .ok_or("no commit of the default branch is known from before it turned red")?
    };
    let short = &commit.sha[..commit.sha.len().min(7)];
    let number = pull_number(&commit.subject).ok_or(format!(
        "commit {short}, after which it turned red, names no pull request"
    ))?;
    let why = match red.reason {
        RedReason::SameFailureAcrossBatches => "different batches of the queue failed the same way",
        RedReason::ScheduledRunFailed => "the scheduled run failed",
    };
    let failure = red
        .failure
        .as_ref()
        .map_or(String::new(), |f| format!(": {}, {}", f.job, f.first_error));
    Ok(Notice {
        project: to.project.clone(),
        to: To::Branch(default_branch.to_string()),
        pull: format!("{}#{number}", to.repo, number = number),
        head: commit.sha.clone(),
        reason: Reason::MainRed,
        what: format!(
            "the default branch `{default_branch}` of {} is red since {} ({why}{failure})",
            to.repo,
            clock(red.since)
        ),
        why: format!(
            "it turned red after commit {short} of #{number}; lineworker leaves the pull requests \
             alone until it is green again"
        ),
        link: None,
    })
}

/// The pull request a merge commit's subject names: the last `(#N)`.
pub fn pull_number(subject: &str) -> Option<u64> {
    subject
        .match_indices("(#")
        .filter_map(|(i, _)| {
            let rest = &subject[i + 2..];
            let digits = &rest[..rest.find(')')?];
            digits.parse().ok()
        })
        .last()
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

    use crate::mainline::{DirectPushRules, MainCommit, MainInput, assess};
    use crate::model::tests::failure;

    const T: i64 = 1_800_000_000;
    const SHA: &str = "2222222222222222222222222222222222222222";

    fn commit(sha: &str, at: i64, subject: &str) -> MainCommit {
        MainCommit {
            sha: sha.into(),
            at,
            subject: subject.into(),
            authors: vec![],
            via_queue: true,
            touches_code: Some(true),
        }
    }

    fn notice_for(commits: Vec<MainCommit>) -> Result<Notice, String> {
        let run = |pulls: &[u64], at: i64, failed: bool| crate::mainline::QueueRun {
            pulls: pulls.iter().copied().collect(),
            finished_at: at,
            failure: failed.then(|| failure("build", "boom")),
        };
        // Two batches failing the same way: red since the first of them, at T.
        let input = MainInput {
            runs: vec![
                run(&[1], T - 300, false),
                run(&[2], T, true),
                run(&[3], T + 100, true),
            ],
            commits,
            ..MainInput::default()
        };
        let main = assess(&input, &DirectPushRules::default());
        let to = crate::decide::NotifyTo {
            project: "shop".into(),
            repo: "acme/shop".into(),
        };
        main_red(&input, &main, "main", &to)
    }

    #[test]
    fn a_red_default_branch_names_the_merge_it_followed() {
        let notice = notice_for(vec![
            commit(&"1".repeat(40), T - 200, "feat: a (#40)"),
            commit(
                SHA,
                T - 100,
                "Merge pull request 'b' (#41) from fix/b into main",
            ),
            commit(&"3".repeat(40), T + 50, "docs: c (#42)"),
        ])
        .unwrap();
        assert_eq!(notice.pull, "acme/shop#41");
        assert_eq!(notice.head, SHA);
        assert_eq!(notice.to, To::Branch("main".into()));
        assert_eq!(notice.reason, Reason::MainRed);
        assert!(
            notice.what.contains("`main`") && notice.what.contains("boom"),
            "{}",
            notice.what
        );
        assert!(
            notice.why.contains("2222222") && notice.why.contains("#41"),
            "{}",
            notice.why
        );
        assert_eq!(notice.link, None);
    }

    #[test]
    fn a_failed_scheduled_run_does_not_say_which_merge_turned_it_red() {
        // Only the latest scheduled run is known: the commit before it may have landed while
        // the branch was already red, so no merge is blamed.
        let input = MainInput {
            scheduled: Some((T, Some(failure("build", "boom")))),
            commits: vec![commit(SHA, T - 100, "fix: b (#41)")],
            ..MainInput::default()
        };
        let main = assess(&input, &DirectPushRules::default());
        let to = crate::decide::NotifyTo {
            project: "shop".into(),
            repo: "acme/shop".into(),
        };
        let error = main_red(&input, &main, "main", &to).unwrap_err();
        assert!(error.contains("scheduled run"), "{error}");
    }

    #[test]
    fn a_failed_scheduled_run_names_the_first_merge_after_the_last_passing_one() {
        let green = "1".repeat(40);
        let input = MainInput {
            scheduled: Some((T + 900, Some(failure("build", "boom")))),
            scheduled_streak_since: Some(T),
            scheduled_green_sha: Some(green.clone()),
            commits: vec![
                commit(&green, T - 200, "feat: a (#40)"),
                commit(SHA, T - 100, "fix: b (#41)"),
                commit(&"3".repeat(40), T + 50, "docs: c (#42)"),
            ],
            ..MainInput::default()
        };
        let main = assess(&input, &DirectPushRules::default());
        // The red period starts at the first failed run, not at the latest one.
        assert_eq!(main.red.as_ref().unwrap().since, T);
        let to = crate::decide::NotifyTo {
            project: "shop".into(),
            repo: "acme/shop".into(),
        };
        let notice = main_red(&input, &main, "main", &to).unwrap();
        assert_eq!(notice.pull, "acme/shop#41");
        assert_eq!(notice.head, SHA);
    }

    #[test]
    fn without_a_merge_to_name_there_is_no_notice() {
        let error = notice_for(vec![commit(&"3".repeat(40), T + 50, "docs (#42)")]).unwrap_err();
        assert!(error.contains("no commit"), "{error}");
        let error = notice_for(vec![commit(SHA, T - 100, "fix: pushed straight")]).unwrap_err();
        assert!(error.contains("2222222"), "{error}");
        assert_eq!(pull_number("chore: x (#12) and (#13)"), Some(13));
        assert_eq!(pull_number("chore: (#) (#x1)"), None);
    }
}
