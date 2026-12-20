//! Which class a pull request is in, and since when. No model, no network: only the
//! snapshot a forge adapter made.

use crate::model::{CheckState, Mergeable, PullRequest, Queue, RemovalReason, ReviewThread, Time};

/// Why a pull request is stuck.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// It cannot be merged cleanly into the default branch.
    Conflict,
    /// The merge queue removed its current head (for a reason other than a conflict).
    RemovedFromQueue,
    /// A required check of its current head failed.
    Red,
    /// Every required check is green and nothing scheduled a merge.
    NotQueued,
    /// Green, but review threads of a review bot are unresolved, which blocks a merge where the
    /// rules require resolved threads.
    UnresolvedThreads,
    /// Green, but its author has not left the configured code review marker.
    NotReviewed,
    /// The required code-review check is waiting only for the current head's review marker.
    AwaitingReview,
}

impl Class {
    /// A stable name for markers.
    pub fn slug(self) -> &'static str {
        match self {
            Class::Conflict => "conflict",
            Class::RemovedFromQueue => "removed",
            Class::Red => "red",
            Class::NotQueued => "not-queued",
            Class::UnresolvedThreads => "threads",
            Class::NotReviewed => "not-reviewed",
            Class::AwaitingReview => "awaiting-review",
        }
    }
}

/// Why lineworker leaves a pull request alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkipReason {
    Draft,
    /// The title starts with one of the prefixes that mean "not ready".
    WorkInProgress,
    /// A person asked for changes.
    ChangesRequested,
    /// It carries a label that tells lineworker to stay away (or that a person has it).
    Label(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Skip(SkipReason),
    /// Nothing is wrong yet: checks are running, or it waits in the queue.
    Moving,
    Stuck {
        class: Class,
        since: Time,
    },
}

/// What the classifier needs from the configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rules {
    /// Title prefixes that mean "not ready", compared without case.
    pub not_ready_prefixes: Vec<String>,
    /// Labels that keep lineworker away.
    pub skip_labels: Vec<String>,
    /// Accounts of review bots whose unresolved threads lineworker watches, compared without
    /// case.
    pub review_bots: Vec<String>,
    /// Text that a comment of the author contains once it reviewed its pull request (for example
    /// with `/code-review`); `None` does not check it.
    pub review_marker: Option<String>,
}

/// Titles of the usual release tools (git-cliff flows, release-please): the default of
/// `release_titles`. A release pull request is the owner's to merge, so lineworker never queues it.
pub const DEFAULT_RELEASE_TITLES: [&str; 4] = [
    "chore(release)",
    "chore: release",
    "chore(main): release",
    "chore(master): release",
];

/// The label of release-please, the default of `release_labels`.
pub const DEFAULT_RELEASE_LABELS: [&str; 1] = ["autorelease: pending"];

/// How many leading entries of the two lists are not release patterns (`wip:`, `draft:`;
/// lineworker's own labels).
pub const OWN: usize = 2;

impl Rules {
    /// Replaces the release patterns (titles and labels of release pull requests) and keeps the
    /// rest: `wip:`, `draft:` and lineworker's own labels.
    pub fn set_release(&mut self, titles: &[String], labels: &[String]) {
        self.not_ready_prefixes.truncate(OWN);
        self.not_ready_prefixes.extend(titles.iter().cloned());
        self.skip_labels.truncate(OWN);
        self.skip_labels.extend(labels.iter().cloned());
    }
}

impl Default for Rules {
    fn default() -> Rules {
        let mut rules = Rules {
            not_ready_prefixes: vec!["wip:".into(), "draft:".into()],
            skip_labels: vec!["lineworker: off".into(), "lineworker: owner".into()],
            review_bots: vec![],
            review_marker: None,
        };
        rules.set_release(
            &DEFAULT_RELEASE_TITLES.map(String::from),
            &DEFAULT_RELEASE_LABELS.map(String::from),
        );
        rules
    }
}

pub fn classify(pr: &PullRequest, rules: &Rules) -> State {
    if pr.draft {
        return State::Skip(SkipReason::Draft);
    }
    let title = pr.title.trim_start().to_lowercase();
    if rules
        .not_ready_prefixes
        .iter()
        .any(|p| title.starts_with(&p.to_lowercase()))
    {
        return State::Skip(SkipReason::WorkInProgress);
    }
    if pr.changes_requested {
        return State::Skip(SkipReason::ChangesRequested);
    }
    if let Some(label) = pr
        .labels
        .iter()
        .find(|l| rules.skip_labels.iter().any(|s| s.eq_ignore_ascii_case(l)))
    {
        return State::Skip(SkipReason::Label(label.clone()));
    }

    // What the queue said about the current head, if it removed it.
    let removed = match &pr.queue {
        Queue::Removed {
            at, head, reason, ..
        } if *head == pr.head => Some((*at, *reason)),
        _ => None,
    };

    if pr.mergeable == Mergeable::Conflict {
        // A conflict is at least as old as the push and the last move of the default branch.
        let since = pr.head_pushed_at.max(pr.base_moved_at);
        return stuck(Class::Conflict, since);
    }
    if let Some((at, reason)) = removed {
        return match reason {
            RemovalReason::Conflict => stuck(Class::Conflict, at),
            // New commits change the head, so a removal of this head for new commits is the
            // forge being late; anything else is a removal for a failure.
            RemovalReason::NewCommits => State::Moving,
            RemovalReason::FailedCheck | RemovalReason::Other => stuck(Class::RemovedFromQueue, at),
        };
    }

    let required: Vec<_> = pr.checks.iter().filter(|c| c.required).collect();
    let latest = |states: &[CheckState]| {
        required
            .iter()
            .filter(|c| states.contains(&c.state))
            .filter_map(|c| c.completed_at)
            .max()
            .unwrap_or(pr.head_pushed_at)
            .max(pr.head_pushed_at)
    };
    if awaiting_review(pr, rules, &required) {
        let since = required
            .iter()
            .filter(|c| c.name.eq_ignore_ascii_case("code-review"))
            .filter_map(|c| c.completed_at)
            .max()
            .unwrap_or(pr.head_pushed_at)
            .max(pr.head_pushed_at);
        return stuck(Class::AwaitingReview, since);
    }
    if required.iter().any(|c| c.state == CheckState::Failure) {
        return stuck(Class::Red, latest(&[CheckState::Failure]));
    }
    if required.iter().any(|c| c.state == CheckState::Pending) {
        return State::Moving;
    }
    if pr.mergeable == Mergeable::Unknown {
        // The forge will say soon whether it merges cleanly; queueing now could be wasted.
        return State::Moving;
    }
    let green_since = latest(&[CheckState::Success, CheckState::Skipped]);
    // Even a queued pull request waits for these.
    let threads = bot_threads(pr, rules);
    if !threads.is_empty() {
        // A late review gets its own time, from its newest thread.
        let newest = threads.iter().filter_map(|t| t.created_at).max();
        return stuck(
            Class::UnresolvedThreads,
            green_since.max(newest.unwrap_or(0)),
        );
    }
    // A review counts for the head it was made on or a later push: a marker older than the
    // head is about older code.
    if let Some(marker) = &rules.review_marker
        && !pr
            .author_comments
            .iter()
            .any(|(at, c)| *at >= pr.head_pushed_at && c.contains(marker.as_str()))
    {
        return stuck(Class::NotReviewed, green_since);
    }
    match pr.queue {
        Queue::Queued { .. } => State::Moving,
        // Not queued, or removed with an older head.
        _ => stuck(Class::NotQueued, green_since),
    }
}

/// Whether the required `code-review` check is the only failed or pending cause.
fn awaiting_review(pr: &PullRequest, rules: &Rules, required: &[&crate::model::Check]) -> bool {
    let Some(marker) = &rules.review_marker else {
        return false;
    };
    let expected = format!("{marker} head {}", pr.head);
    let has_current_marker = pr
        .author_comments
        .iter()
        .any(|(at, comment)| *at >= pr.head_pushed_at && comment.contains(&expected));
    if has_current_marker {
        return false;
    }
    let review_checks: Vec<_> = required
        .iter()
        .filter(|c| c.name.eq_ignore_ascii_case("code-review"))
        .collect();
    !review_checks.is_empty()
        && review_checks
            .iter()
            .any(|c| matches!(c.state, CheckState::Failure | CheckState::Pending))
        && required.iter().all(|c| {
            c.name.eq_ignore_ascii_case("code-review")
                || matches!(
                    c.state,
                    CheckState::Success | CheckState::Skipped | CheckState::Pending
                )
        })
}

/// The unresolved review threads of the configured review bots.
pub fn unresolved_bot_threads(pr: &PullRequest, rules: &Rules) -> usize {
    bot_threads(pr, rules).len()
}

/// The unresolved review threads of the configured review bots, themselves.
pub fn bot_threads<'a>(pr: &'a PullRequest, rules: &Rules) -> Vec<&'a ReviewThread> {
    // GraphQL names a bot without the `[bot]` that REST and the web show.
    let bare = |login: &str| login.trim_end_matches("[bot]").to_ascii_lowercase();
    pr.review_threads
        .iter()
        .filter(|t| !t.resolved && rules.review_bots.iter().any(|b| bare(b) == bare(&t.author)))
        .collect()
}

fn stuck(class: Class, since: Time) -> State {
    State::Stuck { class, since }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tests::{check, failure, pull};

    const T: Time = 1_800_000_000;

    /// The rules of a repository that names the review bot its tests use.
    fn rules() -> Rules {
        Rules {
            review_bots: vec!["kilo-code-bot".into()],
            ..Rules::default()
        }
    }

    fn class_of(pr: &PullRequest) -> State {
        classify(pr, &rules())
    }

    #[test]
    fn a_green_queued_pull_request_is_moving() {
        assert_eq!(class_of(&pull(T)), State::Moving);
    }

    #[test]
    fn drafts_unready_titles_requested_changes_and_labels_are_skipped() {
        let mut pr = pull(T);
        pr.draft = true;
        assert_eq!(class_of(&pr), State::Skip(SkipReason::Draft));

        let mut pr = pull(T);
        pr.title = "  WIP: half done".into();
        assert_eq!(class_of(&pr), State::Skip(SkipReason::WorkInProgress));
        pr.title = "Draft: later".into();
        assert_eq!(class_of(&pr), State::Skip(SkipReason::WorkInProgress));
        for release in [
            "chore(release): v0.3.0",
            "chore(release)!: v1.0.0",
            "chore(main): release 0.3.0",
            "chore: release main",
        ] {
            pr.title = release.into();
            assert_eq!(
                class_of(&pr),
                State::Skip(SkipReason::WorkInProgress),
                "{release}"
            );
        }
        // Only a prefix counts.
        pr.title = "fix: the draft: parser".into();
        assert_ne!(class_of(&pr), State::Skip(SkipReason::WorkInProgress));

        let mut pr = pull(T);
        pr.changes_requested = true;
        assert_eq!(class_of(&pr), State::Skip(SkipReason::ChangesRequested));

        let mut pr = pull(T);
        pr.labels = vec!["bug".into(), "Lineworker: Owner".into()];
        assert_eq!(
            class_of(&pr),
            State::Skip(SkipReason::Label("Lineworker: Owner".into()))
        );
    }

    #[test]
    fn a_conflict_dates_from_the_push_or_the_move_of_the_default_branch() {
        let mut pr = pull(T);
        pr.mergeable = Mergeable::Conflict;
        pr.base_moved_at = T + 500;
        assert_eq!(
            class_of(&pr),
            State::Stuck {
                class: Class::Conflict,
                since: T + 500
            }
        );
        pr.base_moved_at = T - 500;
        assert_eq!(
            class_of(&pr),
            State::Stuck {
                class: Class::Conflict,
                since: T
            }
        );
    }

    #[test]
    fn a_removal_of_the_current_head_is_a_class_and_of_an_old_head_is_history() {
        let mut pr = pull(T);
        pr.queue = Queue::Removed {
            at: T + 900,
            head: "h1".into(),
            reason: RemovalReason::FailedCheck,
            failure: Some(failure("test", "assertion failed")),
        };
        assert_eq!(
            class_of(&pr),
            State::Stuck {
                class: Class::RemovedFromQueue,
                since: T + 900
            }
        );
        // Removed for a conflict: a conflict.
        if let Queue::Removed { reason, .. } = &mut pr.queue {
            *reason = RemovalReason::Conflict;
        }
        assert_eq!(
            class_of(&pr),
            State::Stuck {
                class: Class::Conflict,
                since: T + 900
            }
        );
        // An older head was removed; this one is green and not queued.
        pr.head = "h2".into();
        assert_eq!(
            class_of(&pr),
            State::Stuck {
                class: Class::NotQueued,
                since: T + 60
            }
        );
    }

    #[test]
    fn a_failed_required_check_is_red_and_an_optional_one_is_not() {
        let mut pr = pull(T);
        pr.queue = Queue::NotQueued;
        pr.checks = vec![
            check("lint", CheckState::Success, Some(T + 30)),
            check("test", CheckState::Failure, Some(T + 400)),
        ];
        assert_eq!(
            class_of(&pr),
            State::Stuck {
                class: Class::Red,
                since: T + 400
            }
        );
        pr.checks[1].required = false;
        assert_eq!(
            class_of(&pr),
            State::Stuck {
                class: Class::NotQueued,
                since: T + 30
            }
        );
    }

    #[test]
    fn running_checks_and_an_unknown_merge_state_are_moving() {
        let mut pr = pull(T);
        pr.queue = Queue::NotQueued;
        pr.checks.push(check("slow", CheckState::Pending, None));
        assert_eq!(class_of(&pr), State::Moving);
        let mut pr = pull(T);
        pr.queue = Queue::NotQueued;
        pr.mergeable = Mergeable::Unknown;
        assert_eq!(class_of(&pr), State::Moving);
    }

    #[test]
    fn without_required_checks_a_pull_request_waits_since_its_push() {
        let mut pr = pull(T);
        pr.queue = Queue::NotQueued;
        pr.checks.clear();
        assert_eq!(
            class_of(&pr),
            State::Stuck {
                class: Class::NotQueued,
                since: T
            }
        );
    }

    fn thread(author: &str, resolved: bool) -> ReviewThread {
        ReviewThread {
            author: author.into(),
            resolved,
            created_at: None,
            ..Default::default()
        }
    }

    #[test]
    fn a_green_pull_request_with_unresolved_bot_threads_is_blocked_even_when_queued() {
        let mut pr = pull(T);
        pr.review_threads = vec![
            thread("kilo-code-bot", false),
            thread("kilo-code-bot", true),
            thread("ann", false),
        ];
        assert_eq!(
            class_of(&pr),
            State::Stuck {
                class: Class::UnresolvedThreads,
                since: T + 60
            }
        );
        assert_eq!(unresolved_bot_threads(&pr, &rules()), 1);
        // No bot is assumed: without `review_bots` nothing is unresolved.
        assert_eq!(unresolved_bot_threads(&pr, &Rules::default()), 0);
        // A bot named as REST shows it is the same bot.
        let rest_name = Rules {
            review_bots: vec!["Kilo-Code-Bot[bot]".into()],
            ..Rules::default()
        };
        assert_eq!(unresolved_bot_threads(&pr, &rest_name), 1);
        // A review that came late is stuck since its thread, not since the checks.
        pr.review_threads[0].created_at = Some(T + 5000);
        assert_eq!(
            class_of(&pr),
            State::Stuck {
                class: Class::UnresolvedThreads,
                since: T + 5000
            }
        );
        // A person's thread is a conversation, not a bot review lineworker watches.
        pr.review_threads = vec![thread("ann", false), thread("kilo-code-bot", true)];
        assert_eq!(class_of(&pr), State::Moving);
        // Red comes first: the threads wait for the checks.
        pr.review_threads = vec![thread("kilo-code-bot", false)];
        pr.checks = vec![check("ci", CheckState::Failure, Some(T + 60))];
        assert!(matches!(
            class_of(&pr),
            State::Stuck {
                class: Class::Red,
                ..
            }
        ));
    }

    #[test]
    fn without_the_author_s_review_marker_a_green_pull_request_is_not_reviewed() {
        let rules = Rules {
            review_marker: Some("<!-- code-review -->".into()),
            ..Rules::default()
        };
        let mut pr = pull(T);
        assert_eq!(
            classify(&pr, &rules),
            State::Stuck {
                class: Class::NotReviewed,
                since: T + 60
            }
        );
        pr.author_comments = vec![(T + 10, "Reviewed. <!-- code-review -->".into())];
        assert_eq!(classify(&pr, &rules), State::Moving);
        // A review of an older head does not cover a later push.
        pr.head_pushed_at = T + 20;
        assert!(matches!(
            classify(&pr, &rules),
            State::Stuck {
                class: Class::NotReviewed,
                ..
            }
        ));
        // Without a configured marker it is not checked.
        assert_eq!(classify(&pull(T), &Rules::default()), State::Moving);
    }

    #[test]
    fn a_required_code_review_check_waiting_only_for_this_heads_marker_is_awaiting_review() {
        let mut pr = pull(T);
        pr.head = "0123456789abcdef".into();
        pr.checks = vec![
            check("test", CheckState::Success, Some(T + 60)),
            check("code-review", CheckState::Failure, Some(T + 70)),
        ];
        let mut configured = rules();
        configured.review_marker = Some("<!-- code-review: done -->".into());

        assert_eq!(
            classify(&pr, &configured),
            State::Stuck {
                class: Class::AwaitingReview,
                since: T + 70,
            }
        );
    }

    #[test]
    fn code_review_marker_for_an_older_head_does_not_clear_awaiting_review() {
        let mut pr = pull(T);
        pr.head = "0123456789abcdef".into();
        pr.checks = vec![check("code-review", CheckState::Pending, None)];
        pr.author_comments = vec![(T + 1, "<!-- code-review: done --> head oldhead".into())];
        let mut configured = rules();
        configured.review_marker = Some("<!-- code-review: done -->".into());

        assert!(matches!(
            classify(&pr, &configured),
            State::Stuck {
                class: Class::AwaitingReview,
                ..
            }
        ));
    }

    #[test]
    fn code_review_marker_before_the_push_does_not_clear_awaiting_review() {
        let mut pr = pull(T);
        pr.head = "0123456789abcdef".into();
        pr.checks = vec![check("code-review", CheckState::Pending, None)];
        pr.author_comments = vec![(
            T - 1,
            "<!-- code-review: done --> head 0123456789abcdef".into(),
        )];
        let mut configured = rules();
        configured.review_marker = Some("<!-- code-review: done -->".into());

        assert!(matches!(
            classify(&pr, &configured),
            State::Stuck {
                class: Class::AwaitingReview,
                ..
            }
        ));
    }

    #[test]
    fn a_marker_for_the_current_head_leaves_a_code_review_failure_red() {
        let mut pr = pull(T);
        pr.head = "0123456789abcdef".into();
        pr.checks = vec![check("code-review", CheckState::Failure, Some(T + 70))];
        pr.author_comments = vec![(
            T + 1,
            "<!-- code-review: done --> head 0123456789abcdef".into(),
        )];
        let mut configured = rules();
        configured.review_marker = Some("<!-- code-review: done -->".into());

        assert_eq!(
            classify(&pr, &configured),
            State::Stuck {
                class: Class::Red,
                since: T + 70,
            }
        );
    }
}
