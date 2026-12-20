//! Whether a failed check failed because of the infrastructure (a lost runner, a cleaned action
//! cache, an image that could not be pulled, a run the forge cancelled) rather than because of
//! the change. Such a check is rerun once per head; a second failure is the change's.
//!
//! No model, no network: the signals are the check's name, how long it ran, whether it was
//! cancelled, its summary and, when an adapter can read it, the end of its log.

use crate::classify::{Class, Rules, State, classify};
use crate::mainline::glob;
use crate::model::{Check, CheckState, PullRequest, Time};

/// What tells an infrastructure failure, from the configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InfraRules {
    /// A check that failed in less than this many seconds did not get to the repository's own
    /// commands (Gitea's "Failing after 1s" when the action cache was cleaned); 0 turns this
    /// signal off. Keep it below the time of the fastest real job: a policy check that fails
    /// in 3 s is the change's failure.
    pub fast_failure_secs: Time,
    /// Patterns of check names (`*` is any text) whose failure is always the infrastructure's,
    /// for example a job that only prepares a runner.
    pub jobs: Vec<String>,
    /// Texts, compared without case, that mark an infrastructure failure in the summary or the
    /// log of a check.
    pub log_patterns: Vec<String>,
}

/// The texts of [`InfraRules::log_patterns`] by default: runners that went away, a cleaned
/// action cache, a registry's rate limit. Texts a change can cause too (a missing image, an
/// unknown host) are left to the configuration.
pub const DEFAULT_LOG_PATTERNS: &[&str] = &[
    "remote not found",
    "the runner has received a shutdown signal",
    "lost communication with the server",
    "toomanyrequests",
    "exit code 137",
    "sccache: error",
];

impl Default for InfraRules {
    fn default() -> InfraRules {
        InfraRules {
            fast_failure_secs: 2,
            jobs: vec![],
            log_patterns: DEFAULT_LOG_PATTERNS.iter().map(|p| p.to_string()).collect(),
        }
    }
}

impl InfraRules {
    /// Whether `check` failed because of the infrastructure, from what the forge said about it
    /// (without its log).
    pub fn from_check(&self, check: &Check) -> bool {
        check.state == CheckState::Failure
            && (check.cancelled
                || self.jobs.iter().any(|j| glob(j, &check.name))
                || check.duration.is_some_and(|d| d < self.fast_failure_secs)
                || self.names(&check.summary))
    }

    /// Whether a log (or any text about a failure) names an infrastructure failure.
    pub fn names(&self, text: &str) -> bool {
        let text = text.to_lowercase();
        self.log_patterns
            .iter()
            .any(|p| !p.trim().is_empty() && text.contains(&p.to_lowercase()))
    }
}

/// Marks the failed required checks of each pull request that failed because of the
/// infrastructure. Only pull requests that are red or were removed from the queue are looked
/// at. `log` reads the end of a check's log; it is asked only for a check the other signals
/// do not settle, only while the head has not been rerun yet (after one rerun a failure is the
/// change's anyway), and no more once one failure of the head is known to be the change's (a
/// rerun would not help then).
pub fn mark(
    pulls: &mut [PullRequest],
    rules: &InfraRules,
    classes: &Rules,
    mut log: impl FnMut(&Check) -> Option<String>,
) {
    for pr in pulls.iter_mut() {
        if !matches!(
            classify(pr, classes),
            State::Stuck {
                class: Class::Red | Class::RemovedFromQueue,
                ..
            }
        ) {
            continue;
        }
        let mut may_read = !pr.history.reruns.contains(&pr.head);
        let failed = pr
            .checks
            .iter_mut()
            .filter(|c| c.required && c.state == CheckState::Failure);
        for check in failed {
            check.infrastructure = rules.from_check(check)
                || (may_read
                    && check.log_ref.is_some()
                    && log(check).is_some_and(|text| rules.names(&text)));
            may_read &= check.infrastructure;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tests::{check, pull};

    const T: Time = 1_800_000_000;

    fn failed(name: &str) -> Check {
        let mut c = check(name, CheckState::Failure, Some(T));
        c.duration = Some(300);
        c
    }

    #[test]
    fn a_failure_of_the_change_is_not_the_infrastructure() {
        let rules = InfraRules::default();
        let mut c = failed("test");
        c.summary = "Failing after 5m0s".into();
        assert!(!rules.from_check(&c));
        // Timing out is not a sign of the infrastructure: a test can hang.
        c.duration = Some(3600);
        assert!(!rules.from_check(&c));
        // Only failures count.
        let mut green = check("test", CheckState::Success, Some(T));
        green.duration = Some(1);
        assert!(!rules.from_check(&green));
    }

    #[test]
    fn a_fast_failure_a_cancelled_run_a_named_job_or_a_known_text_is_the_infrastructure() {
        let rules = InfraRules {
            jobs: vec!["setup *".into()],
            ..InfraRules::default()
        };
        let mut fast = failed("test");
        fast.duration = Some(1);
        assert!(rules.from_check(&fast));
        // A policy check that fails in a few seconds is the change's failure.
        let mut policy = failed("tests accompany the change");
        policy.duration = Some(3);
        assert!(!rules.from_check(&policy));
        // 0 turns the signal off.
        let off = InfraRules {
            fast_failure_secs: 0,
            ..InfraRules::default()
        };
        fast.duration = Some(0);
        assert!(!off.from_check(&fast));
        let mut cancelled = failed("test");
        cancelled.cancelled = true;
        assert!(rules.from_check(&cancelled));
        assert!(rules.from_check(&failed("setup runner")));
        let mut cache = failed("test");
        cache.summary = "Error: Remote Not Found".into();
        assert!(rules.from_check(&cache));
        // A blank pattern names nothing.
        let blank = InfraRules {
            log_patterns: vec![" ".into()],
            ..InfraRules::default()
        };
        assert!(!blank.from_check(&failed("test")));
    }

    #[test]
    fn logs_are_read_only_when_the_other_signals_do_not_settle_it_and_before_a_rerun() {
        let rules = InfraRules::default();
        let mut pr = pull(T);
        let mut with_log = failed("test");
        with_log.log_ref = Some("41".into());
        let mut fast = failed("lint");
        fast.duration = Some(1);
        fast.log_ref = Some("42".into());
        let mut optional = failed("docs");
        optional.required = false;
        optional.log_ref = Some("43".into());
        let no_log = failed("build");
        pr.checks = vec![with_log, fast, optional, no_log];
        let mut asked = vec![];
        let mut pulls = vec![pr];
        mark(&mut pulls, &rules, &Rules::default(), |c| {
            asked.push(c.log_ref.clone().unwrap_or_default());
            Some("##[error] The runner has received a shutdown signal.".into())
        });
        assert_eq!(asked, vec!["41".to_string()]);
        let infra: Vec<_> = pulls[0].checks.iter().map(|c| c.infrastructure).collect();
        assert_eq!(infra, vec![true, true, false, false]);

        // After one rerun of this head the log is not read: a failure is the change's.
        let mut pulls = vec![pull(T)];
        let mut c = failed("test");
        c.log_ref = Some("41".into());
        pulls[0].checks = vec![c];
        let head = pulls[0].head.clone();
        pulls[0].history.reruns.push(head);
        mark(&mut pulls, &rules, &Rules::default(), |_| {
            panic!("the log is not needed")
        });
        assert!(!pulls[0].checks[0].infrastructure);

        // Once one failure is the change's, no more logs are read; nor for a draft.
        let mut pr = pull(T);
        let mut first = failed("lint");
        first.log_ref = Some("1".into());
        let mut second = failed("test");
        second.log_ref = Some("2".into());
        pr.checks = vec![first, second];
        let mut draft = pr.clone();
        draft.draft = true;
        let mut pulls = vec![pr, draft];
        let mut asked = vec![];
        mark(&mut pulls, &rules, &Rules::default(), |c| {
            asked.push(c.log_ref.clone().unwrap_or_default());
            Some("error: unused variable".into())
        });
        assert_eq!(asked, vec!["1".to_string()]);
    }
}

#[cfg(test)]
mod default_pattern_tests {
    use super::*;

    #[test]
    fn known_runner_failures_are_named_by_default() {
        let rules = InfraRules::default();
        assert!(rules.names("Process completed with exit code 137."));
        assert!(rules.names("sccache: error: Failed to create temp dir"));
        assert!(!rules.names("error[E0308]: mismatched types"));
    }
}
