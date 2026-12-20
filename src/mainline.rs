//! The default branch first: whether it is red, and which commits came past the queue.
//!
//! A broken default branch looks like many broken pull requests: every batch of the queue
//! fails in the same place and the queue removes pull request after pull request. Repairing
//! them one by one would spend the whole budget on the wrong thing, so this is checked
//! before any pull request.

use std::collections::BTreeSet;

use crate::model::{Failure, Time};

/// One finished run of the merge queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueRun {
    /// The pull requests the run held.
    pub pulls: BTreeSet<u64>,
    pub finished_at: Time,
    /// `None` for a green run.
    pub failure: Option<Failure>,
}

/// A commit on the default branch, oldest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MainCommit {
    pub sha: String,
    pub at: Time,
    /// The first line of its message.
    pub subject: String,
    /// What names its author, whichever are known: the forge account, and the name and e-mail
    /// written in the commit.
    pub authors: Vec<String>,
    /// It came through the merge queue.
    pub via_queue: bool,
    /// It changes more than documentation (see [`touches_code`]); `None` while its files are
    /// not known, which counts as code.
    pub touches_code: Option<bool>,
}

/// A recently merged pull request, as read from the forge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergedPull {
    pub number: u64,
    pub merge_commit: String,
    pub head_branch: String,
    pub merged_at: Time,
}

/// The newest completed CI workflow run that reported on the default branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletedRun {
    pub head_sha: String,
    pub conclusion: String,
    pub completed_at: Time,
    /// GitHub increments this when an Actions run is rerun. Missing on older forge APIs means
    /// the initial attempt.
    pub attempt: u64,
}

/// The merged pull request most likely to have made the default branch red.
/// Prefer a PR whose merge commit is the current head; otherwise choose the first known merge
/// in the red window, anchored after the last scheduled green commit when known.
pub fn likely_cause<'a>(
    head_sha: &str,
    red_since: Time,
    green_anchor: Option<&str>,
    commits: &[MainCommit],
    merged: &'a [MergedPull],
) -> Option<&'a MergedPull> {
    if let Some(pull) = merged.iter().find(|pull| pull.merge_commit == head_sha) {
        return Some(pull);
    }
    let first_red = green_anchor
        .and_then(|green| commits.iter().position(|commit| commit.sha == green))
        .and_then(|at| commits.get(at + 1))
        .or_else(|| {
            commits
                .iter()
                .filter(|commit| commit.at >= red_since)
                .min_by_key(|commit| commit.at)
        });
    first_red.and_then(|commit| merged.iter().find(|pull| pull.merge_commit == commit.sha))
}

/// Whose direct pushes to the default branch are expected, so they are not bypass merges: for
/// example the image updates an automation pushes straight to `main`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirectPushRules {
    /// Accounts, commit author names or e-mail addresses, compared without case.
    pub authors: Vec<String>,
    /// Patterns of the whole subject; `*` stands for any text.
    pub subjects: Vec<String>,
}

impl DirectPushRules {
    pub fn allows(&self, commit: &MainCommit) -> bool {
        let named = |a: &String| {
            !a.trim().is_empty() && commit.authors.iter().any(|c| c.eq_ignore_ascii_case(a))
        };
        self.authors.iter().any(named) || self.subjects.iter().any(|p| glob(p, &commit.subject))
    }
}

/// Whether `text` matches `pattern` as a whole, where `*` stands for any text.
pub fn glob(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(i) => rest = &rest[i + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

/// Whether a commit that changed `files` changes more than documentation: Markdown,
/// reStructuredText and AsciiDoc files and licence files are documentation. An empty list
/// counts as code, since an adapter may get one for a merge commit.
pub fn touches_code(files: &[String]) -> bool {
    files.is_empty()
        || files.iter().any(|f| {
            let name = f.rsplit('/').next().unwrap_or_default().to_lowercase();
            let stem = name.split(['.', '-', '_']).next().unwrap_or_default();
            let licence = ["license", "licence", "copying"].contains(&stem)
                && (!name.contains('.') || name.ends_with(".txt"));
            let docs = [".md", ".markdown", ".rst", ".adoc"]
                .iter()
                .any(|ext| name.ends_with(ext));
            !(licence || docs)
        })
}

/// Fills in which commits touch code where the adapter could not tell, asking `files` only for
/// the commits that could be bypass merges (not from the queue, not expected by the rules).
pub fn read_files(
    commits: &mut [MainCommit],
    rules: &DirectPushRules,
    mut files: impl FnMut(&str) -> Option<Vec<String>>,
) {
    for c in commits.iter_mut() {
        if !c.via_queue && c.touches_code.is_none() && !rules.allows(c) {
            c.touches_code = files(&c.sha).map(|f| touches_code(&f));
        }
    }
}

/// What the forge adapter knows about the default branch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MainInput {
    /// Recent queue runs, in any order.
    pub runs: Vec<QueueRun>,
    /// The latest scheduled run of the default branch (a nightly build), if there is one:
    /// its time and its failure, `None` when it passed.
    pub scheduled: Option<(Time, Option<Failure>)>,
    /// When the first failed scheduled run of the current streak finished, when a passing one
    /// before it is in the history read; the streak does not move with each failing night.
    pub scheduled_streak_since: Option<Time>,
    /// The commit the last passing scheduled run ran on: the failure began after it.
    pub scheduled_green_sha: Option<String>,
    pub commits: Vec<MainCommit>,
    /// Recently merged pull requests that may explain a red default branch.
    pub merged_pulls: Vec<MergedPull>,
    /// Newest completed workflow run on the default branch, if the forge exposed one.
    pub latest_ci: Option<CompletedRun>,
    /// A workflow retry can be running while `latest_ci` still describes its failed attempt.
    pub in_progress_ci: Option<(String, u64)>,
    /// The checks of the newest commit of the default branch.
    pub head_checks: Vec<crate::model::Check>,
    /// When the last "main is red" issue was closed.
    pub red_issue_closed_at: Option<Time>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedReason {
    /// Consecutive queue runs that held different pull requests failed the same way.
    SameFailureAcrossBatches,
    /// The scheduled run of the default branch failed.
    ScheduledRunFailed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedMain {
    pub reason: RedReason,
    pub failure: Option<Failure>,
    pub since: Time,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MainState {
    pub red: Option<RedMain>,
    /// Commits that changed code without the queue: the likely cause of a red default branch,
    /// and worth reporting even while it is green.
    pub bypass_merges: Vec<String>,
    pub red_cleared_at: Option<Time>,
    /// The required checks that failed on the newest commit (a cancelled one left out), and
    /// since when: reported, not a reason to stop, since one push run may be flaky.
    pub head_failed: Vec<String>,
    pub head_red_since: Option<Time>,
}

impl MainState {
    /// Whether a failure is the failure of the red default branch.
    pub fn explains(&self, failure: Option<&crate::model::Failure>) -> bool {
        matches!((&self.red, failure), (Some(red), Some(f)) if red.failure.as_ref() == Some(f))
    }
}

pub fn assess(input: &MainInput, direct_pushes: &DirectPushRules) -> MainState {
    let mut runs: Vec<&QueueRun> = input.runs.iter().collect();
    runs.sort_by_key(|r| r.finished_at);
    // The failed runs since the last green one, newest first.
    let failed: Vec<&QueueRun> = runs
        .iter()
        .rev()
        .take_while(|r| r.failure.is_some())
        .copied()
        .collect();

    let mut red = None;
    if let Some(latest) = failed.first() {
        let same: Vec<&&QueueRun> = failed
            .iter()
            .filter(|r| r.failure == latest.failure)
            .collect();
        let distinct_batches: BTreeSet<&BTreeSet<u64>> = same.iter().map(|r| &r.pulls).collect();
        if same.len() >= 2 && distinct_batches.len() >= 2 {
            red = Some(RedMain {
                reason: RedReason::SameFailureAcrossBatches,
                failure: latest.failure.clone(),
                since: same
                    .iter()
                    .map(|r| r.finished_at)
                    .min()
                    .unwrap_or(latest.finished_at),
            });
        }
    }
    // The latest failing night: closing the red issue before it does not clear a scheduled red,
    // whose `since` is the start of the streak.
    let mut latest_failure = None;
    if red.is_none()
        && let Some((at, Some(failure))) = &input.scheduled
    {
        latest_failure = Some(*at);
        red = Some(RedMain {
            reason: RedReason::ScheduledRunFailed,
            failure: Some(failure.clone()),
            since: input.scheduled_streak_since.unwrap_or(*at),
        });
    }
    // A red default branch that was declared fixed after the failure began is not red any
    // more: the next queue run will tell.
    if let (Some(r), Some(closed)) = (&red, input.red_issue_closed_at)
        && closed > latest_failure.unwrap_or(r.since)
        && failed.iter().all(|run| run.finished_at < closed)
    {
        red = None;
    }

    let head_failed: Vec<&crate::model::Check> = input
        .head_checks
        .iter()
        .filter(|c| c.required && c.state == crate::model::CheckState::Failure && !c.cancelled)
        .collect();
    MainState {
        red,
        bypass_merges: input
            .commits
            .iter()
            .filter(|c| !c.via_queue && c.touches_code != Some(false) && !direct_pushes.allows(c))
            .map(|c| c.sha.clone())
            .collect(),
        red_cleared_at: input.red_issue_closed_at,
        head_failed: head_failed.iter().map(|c| c.name.clone()).collect(),
        head_red_since: head_failed.iter().filter_map(|c| c.completed_at).min(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tests::failure;

    const T: Time = 1_800_000_000;

    fn run(pulls: &[u64], at: Time, failed: Option<&str>) -> QueueRun {
        QueueRun {
            pulls: pulls.iter().copied().collect(),
            finished_at: at,
            failure: failed.map(|e| failure("qemu", e)),
        }
    }

    #[test]
    fn one_failed_batch_is_a_broken_pull_request_not_a_broken_main() {
        let input = MainInput {
            runs: vec![run(&[1, 2], T, None), run(&[3], T + 100, Some("boom"))],
            ..Default::default()
        };
        assert_eq!(assess(&input, &DirectPushRules::default()).red, None);
    }

    #[test]
    fn different_batches_failing_the_same_way_make_main_red() {
        let input = MainInput {
            runs: vec![
                run(&[1], T, None),
                run(&[2, 3], T + 100, Some("boom")),
                run(&[4], T + 200, Some("boom")),
            ],
            ..Default::default()
        };
        let state = assess(&input, &DirectPushRules::default());
        let red = state.red.clone().unwrap();
        assert_eq!(red.reason, RedReason::SameFailureAcrossBatches);
        assert_eq!(red.since, T + 100);
        assert!(state.explains(Some(&failure("qemu", "boom"))));
        assert!(!state.explains(Some(&failure("qemu", "other"))));
        assert!(!state.explains(None));
    }

    #[test]
    fn the_same_batch_failing_twice_or_different_failures_do_not() {
        let same_batch = MainInput {
            runs: vec![run(&[2], T, Some("boom")), run(&[2], T + 100, Some("boom"))],
            ..Default::default()
        };
        assert_eq!(assess(&same_batch, &DirectPushRules::default()).red, None);
        let different = MainInput {
            runs: vec![run(&[2], T, Some("boom")), run(&[3], T + 100, Some("bang"))],
            ..Default::default()
        };
        assert_eq!(assess(&different, &DirectPushRules::default()).red, None);
    }

    #[test]
    fn a_green_run_ends_the_streak() {
        let input = MainInput {
            runs: vec![
                run(&[2], T, Some("boom")),
                run(&[3], T + 100, Some("boom")),
                run(&[4], T + 200, None),
            ],
            ..Default::default()
        };
        assert_eq!(assess(&input, &DirectPushRules::default()).red, None);
    }

    #[test]
    fn a_failed_scheduled_run_makes_main_red() {
        let input = MainInput {
            scheduled: Some((T, Some(failure("nightly", "timeout")))),
            ..Default::default()
        };
        assert_eq!(
            assess(&input, &DirectPushRules::default())
                .red
                .unwrap()
                .reason,
            RedReason::ScheduledRunFailed
        );
        let passed = MainInput {
            scheduled: Some((T, None)),
            ..Default::default()
        };
        assert_eq!(assess(&passed, &DirectPushRules::default()).red, None);
    }

    #[test]
    fn a_red_issue_closed_before_the_latest_failing_night_does_not_clear_a_scheduled_red() {
        let mut input = MainInput {
            scheduled: Some((T + 2000, Some(failure("nightly", "timeout")))),
            scheduled_streak_since: Some(T),
            scheduled_green_sha: Some("a".into()),
            red_issue_closed_at: Some(T + 500),
            ..Default::default()
        };
        let main = assess(&input, &DirectPushRules::default());
        assert_eq!(main.red.map(|r| r.since), Some(T));
        // Closed after the latest failing night: declared fixed, until the next run tells.
        input.red_issue_closed_at = Some(T + 3000);
        assert_eq!(assess(&input, &DirectPushRules::default()).red, None);
    }

    #[test]
    fn closing_the_red_issue_clears_it_until_the_queue_fails_again() {
        let mut input = MainInput {
            runs: vec![run(&[2], T, Some("boom")), run(&[3], T + 100, Some("boom"))],
            red_issue_closed_at: Some(T + 500),
            ..Default::default()
        };
        assert_eq!(assess(&input, &DirectPushRules::default()).red, None);
        input.runs.push(run(&[4], T + 600, Some("boom")));
        assert!(assess(&input, &DirectPushRules::default()).red.is_some());
    }

    fn commit(sha: &str, via_queue: bool, touches_code: bool) -> MainCommit {
        MainCommit {
            sha: sha.into(),
            at: T,
            subject: "fix: something".into(),
            authors: vec!["ann".into(), "Ann".into(), "ann@example.com".into()],
            via_queue,
            touches_code: Some(touches_code),
        }
    }

    #[test]
    fn code_merged_past_the_queue_is_named() {
        let input = MainInput {
            commits: vec![
                commit("a", true, true),
                commit("b", false, true),
                commit("c", false, false),
            ],
            ..Default::default()
        };
        assert_eq!(
            assess(&input, &DirectPushRules::default()).bypass_merges,
            vec!["b".to_string()]
        );
    }

    #[test]
    fn direct_pushes_of_named_automation_are_not_bypass_merges() {
        let mut flux = commit("f", false, true);
        flux.authors = vec![
            "fluxcdbot".into(),
            "Flux Bot".into(),
            "fluxcdbot@users.noreply.github.com".into(),
        ];
        flux.subject = "chore(apps): update image to 1.2.3".into();
        let mut by_mail = commit("m", false, true);
        by_mail.authors = vec!["Image Bot".into(), "Bot@Example.com".into()];
        let mut by_subject = commit("s", false, true);
        by_subject.subject = "chore(web): update image to 2.0".into();
        let person = commit("p", false, true);
        let input = MainInput {
            commits: vec![flux, by_mail, by_subject, person],
            ..Default::default()
        };
        let by_author = DirectPushRules {
            authors: vec!["FluxCDBot".into(), "bot@example.com".into()],
            subjects: vec![],
        };
        assert_eq!(
            assess(&input, &by_author).bypass_merges,
            vec!["s".to_string(), "p".to_string()]
        );
        // A blank entry names nobody, not every commit without an e-mail.
        let mut nameless = commit("n", false, true);
        nameless.authors = vec![String::new()];
        let blank = DirectPushRules {
            authors: vec![String::new(), " ".into()],
            subjects: vec![],
        };
        assert!(!blank.allows(&nameless));
        let by_name = DirectPushRules {
            authors: vec!["flux bot".into()],
            subjects: vec![],
        };
        assert!(by_name.allows(&input.commits[0]));
        let by_pattern = DirectPushRules {
            authors: vec![],
            subjects: vec!["chore(*): update image to *".into()],
        };
        assert_eq!(
            assess(&input, &by_pattern).bypass_merges,
            vec!["m".to_string(), "p".to_string()]
        );
    }

    #[test]
    fn subject_patterns_match_the_whole_subject_with_stars() {
        assert!(glob(
            "chore(*): update image to *",
            "chore(a): update image to 1"
        ));
        assert!(glob("release", "release"));
        assert!(glob("*", ""));
        assert!(glob("a*b*c", "a-b-b-c"));
        assert!(!glob("release", "release 2"));
        assert!(!glob(
            "chore(*): update image to *",
            "fix: update image to 1"
        ));
        assert!(!glob("a*b", "a-c"));
    }

    #[test]
    fn only_documentation_does_not_touch_code() {
        let files = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert!(!touches_code(&files(&[
            "README.md",
            "guide/intro.rst",
            "LICENSE-MIT",
            "LICENCE",
            "COPYING.txt"
        ])));
        assert!(touches_code(&[]));
        assert!(touches_code(&files(&["README.md", "src/main.rs"])));
        assert!(touches_code(&files(&["requirements.txt"])));
        assert!(touches_code(&files(&["deploy/app.yaml"])));
        assert!(touches_code(&files(&["src/license.rs"])));
        assert!(touches_code(&files(&["src/licensecheck/validator.go"])));
        assert!(touches_code(&files(&["docs/conf.py"])));
    }

    #[test]
    fn files_are_asked_only_for_commits_that_could_be_bypass_merges() {
        let unknown = |sha: &str, via_queue: bool| {
            let mut c = commit(sha, via_queue, true);
            c.touches_code = None;
            c
        };
        let mut flux = unknown("f", false);
        flux.authors = vec!["fluxcdbot".into()];
        let mut commits = vec![
            unknown("q", true),
            flux,
            commit("k", false, true),
            unknown("d", false),
            unknown("x", false),
        ];
        let rules = DirectPushRules {
            authors: vec!["fluxcdbot".into()],
            subjects: vec![],
        };
        let mut asked = vec![];
        read_files(&mut commits, &rules, |sha| {
            asked.push(sha.to_string());
            (sha == "d").then(|| vec!["README.md".to_string()])
        });
        assert_eq!(asked, vec!["d".to_string(), "x".to_string()]);
        let known: Vec<_> = commits.iter().map(|c| c.touches_code).collect();
        assert_eq!(known, vec![None, None, Some(true), Some(false), None]);
        // Unknown counts as code.
        let input = MainInput {
            commits,
            ..Default::default()
        };
        assert_eq!(
            assess(&input, &rules).bypass_merges,
            vec!["k".to_string(), "x".to_string()]
        );
    }

    #[test]
    fn a_red_newest_commit_is_named_with_its_failed_checks() {
        use crate::model::CheckState;
        use crate::model::tests::check;
        let mut cancelled = check("build", CheckState::Failure, Some(T + 5));
        cancelled.cancelled = true;
        let mut optional = check("docs", CheckState::Failure, Some(T + 1));
        optional.required = false;
        let input = MainInput {
            head_checks: vec![
                check("test", CheckState::Failure, Some(T + 10)),
                check("lint", CheckState::Success, Some(T)),
                cancelled,
                optional,
            ],
            ..Default::default()
        };
        let state = assess(&input, &DirectPushRules::default());
        assert_eq!(state.head_failed, vec!["test".to_string()]);
        assert_eq!(state.head_red_since, Some(T + 10));
        // Reported, not a reason to stop every pull request.
        assert_eq!(state.red, None);
    }

    #[test]
    fn red_main_cause_prefers_merge_at_head_then_earliest_merge_in_red_window() {
        let merged = vec![
            MergedPull {
                number: 10,
                merge_commit: "old".into(),
                head_branch: "fix/old".into(),
                merged_at: T - 20,
            },
            MergedPull {
                number: 11,
                merge_commit: "red-first".into(),
                head_branch: "fix/first".into(),
                merged_at: T + 1,
            },
            MergedPull {
                number: 12,
                merge_commit: "head".into(),
                head_branch: "fix/head".into(),
                merged_at: T + 2,
            },
        ];
        let commits = vec![
            MainCommit {
                sha: "old".into(),
                at: T - 20,
                subject: "Merge pull request #10".into(),
                authors: vec![],
                via_queue: true,
                touches_code: Some(true),
            },
            MainCommit {
                sha: "red-first".into(),
                at: T + 1,
                subject: "Merge pull request #11".into(),
                authors: vec![],
                via_queue: true,
                touches_code: Some(true),
            },
            MainCommit {
                sha: "head".into(),
                at: T + 2,
                subject: "Merge pull request #12".into(),
                authors: vec![],
                via_queue: true,
                touches_code: Some(true),
            },
        ];
        assert_eq!(
            likely_cause("head", T, None, &commits, &merged)
                .unwrap()
                .number,
            12
        );
        assert_eq!(
            likely_cause("unknown", T, None, &commits, &merged)
                .unwrap()
                .number,
            11
        );
        assert_eq!(
            likely_cause("unknown", T + 3, None, &commits, &merged),
            None
        );
        assert_eq!(
            likely_cause("unknown", T + 3, Some("old"), &commits, &merged)
                .unwrap()
                .number,
            11
        );
    }
}
