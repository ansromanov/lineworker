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
use crate::mainline::{MainInput, MainState, RedReason, likely_cause};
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

/// The notice about a red default branch goes to the branch session of the merged pull request
/// most likely to have caused it. Missing forge facts fail closed, so this cannot fall through
/// to the owner through the default branch.
pub fn main_red(
    input: &MainInput,
    main: &MainState,
    default_branch: &str,
    to: &NotifyTo,
) -> Result<Notice, String> {
    let red = main.red.as_ref();
    let head = input
        .commits
        .last()
        .ok_or("no default-branch head is known")?;
    if !input
        .latest_ci
        .as_ref()
        .is_some_and(|run| run.head_sha == head.sha && run.conclusion == "failure")
    {
        return Err(
            "the latest completed default-branch CI run is not red on its current head".into(),
        );
    }
    let green_anchor = (red.is_some_and(|r| r.reason == RedReason::ScheduledRunFailed))
        .then_some(input.scheduled_green_sha.as_deref())
        .flatten();
    let red_since = red
        .map(|r| r.since)
        .or(main.head_red_since)
        .unwrap_or(head.at);
    let pull = likely_cause(
        &head.sha,
        red_since,
        green_anchor,
        &input.commits,
        &input.merged_pulls,
    )
    .ok_or("no merged pull request can be matched to the red default branch")?;
    let why = match red.map(|r| r.reason) {
        Some(RedReason::SameFailureAcrossBatches) => {
            "different batches of the queue failed the same way"
        }
        Some(RedReason::ScheduledRunFailed) => "the scheduled run failed",
        None => "the latest completed CI run failed on the default-branch head",
    };
    let failure = red
        .and_then(|r| r.failure.as_ref())
        .map_or(String::new(), |f| format!(": {}, {}", f.job, f.first_error));
    Ok(Notice {
        project: to.project.clone(),
        to: To::Branch(pull.head_branch.clone()),
        pull: format!("{}#{}", to.repo, pull.number),
        head: head.sha.clone(),
        reason: Reason::MainRed,
        what: format!(
            "the default branch `{default_branch}` of {} is red since {} ({why}{failure})",
            to.repo,
            clock(red_since)
        ),
        why: format!(
            "it turned red after the merge of #{}; lineworker leaves the pull requests alone \
             until it is green again",
            pull.number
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
        let merged_pulls = commits
            .iter()
            .filter_map(|commit| {
                Some(crate::mainline::MergedPull {
                    number: pull_number(&commit.subject)?,
                    merge_commit: commit.sha.clone(),
                    head_branch: format!("fix/{}", pull_number(&commit.subject)?),
                    merged_at: commit.at,
                })
            })
            .collect();
        let head_sha = commits
            .last()
            .map(|commit| commit.sha.clone())
            .unwrap_or_default();
        let input = MainInput {
            runs: vec![
                run(&[1], T - 300, false),
                run(&[2], T, true),
                run(&[3], T + 100, true),
            ],
            commits,
            latest_ci: Some(crate::mainline::CompletedRun {
                head_sha,
                conclusion: "failure".into(),
                completed_at: T + 100,
                attempt: 1,
            }),
            merged_pulls,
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
        assert_eq!(notice.pull, "acme/shop#42");
        assert_eq!(notice.head, "3".repeat(40));
        assert_eq!(notice.to, To::Branch("fix/42".into()));
        assert_eq!(notice.reason, Reason::MainRed);
        assert!(
            notice.what.contains("`main`") && notice.what.contains("boom"),
            "{}",
            notice.what
        );
        assert!(notice.why.contains("#42"), "{}", notice.why);
        assert_eq!(notice.link, None);
    }

    #[test]
    fn main_red_requires_a_failed_completed_run_on_the_current_head() {
        let mut input = MainInput {
            commits: vec![commit(SHA, T, "fix: b (#41)")],
            merged_pulls: vec![crate::mainline::MergedPull {
                number: 41,
                merge_commit: SHA.into(),
                head_branch: "fix/b".into(),
                merged_at: T,
            }],
            latest_ci: Some(crate::mainline::CompletedRun {
                head_sha: "old-head".into(),
                conclusion: "failure".into(),
                completed_at: T,
                attempt: 1,
            }),
            ..MainInput::default()
        };
        let main = assess(&input, &DirectPushRules::default());
        let to = crate::decide::NotifyTo {
            project: "shop".into(),
            repo: "acme/shop".into(),
        };
        assert!(main_red(&input, &main, "main", &to).is_err());
        input.latest_ci.as_mut().unwrap().head_sha = SHA.into();
        input.latest_ci.as_mut().unwrap().conclusion = "success".into();
        assert!(main_red(&input, &main, "main", &to).is_err());
    }

    #[test]
    fn a_failed_scheduled_run_does_not_say_which_merge_turned_it_red() {
        // Only the latest scheduled run is known: the commit before it may have landed while
        // the branch was already red, so no merge is blamed.
        let input = MainInput {
            scheduled: Some((T, Some(failure("build", "boom")))),
            commits: vec![commit(SHA, T - 100, "fix: b (#41)")],
            latest_ci: Some(crate::mainline::CompletedRun {
                head_sha: SHA.into(),
                conclusion: "failure".into(),
                completed_at: T,
                attempt: 1,
            }),
            ..MainInput::default()
        };
        let main = assess(&input, &DirectPushRules::default());
        let to = crate::decide::NotifyTo {
            project: "shop".into(),
            repo: "acme/shop".into(),
        };
        let error = main_red(&input, &main, "main", &to).unwrap_err();
        assert!(error.contains("no merged pull request"), "{error}");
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
            merged_pulls: vec![crate::mainline::MergedPull {
                number: 41,
                merge_commit: SHA.into(),
                head_branch: "fix/b".into(),
                merged_at: T - 100,
            }],
            latest_ci: Some(crate::mainline::CompletedRun {
                head_sha: "3".repeat(40),
                conclusion: "failure".into(),
                completed_at: T + 900,
                attempt: 1,
            }),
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
        assert_eq!(notice.head, "3".repeat(40));
    }

    #[test]
    fn an_exact_head_merge_is_used_but_a_direct_push_has_no_notice() {
        let notice = notice_for(vec![commit(&"3".repeat(40), T + 50, "docs (#42)")]).unwrap();
        assert_eq!(notice.pull, "acme/shop#42");
        let error = notice_for(vec![commit(SHA, T - 100, "fix: pushed straight")]).unwrap_err();
        assert!(error.contains("no merged pull request"), "{error}");
        assert_eq!(pull_number("chore: x (#12) and (#13)"), Some(13));
        assert_eq!(pull_number("chore: (#) (#x1)"), None);
    }
}
