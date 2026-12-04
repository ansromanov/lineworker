//! Whether a failed check failed because of the infrastructure (a lost runner, a cleaned action
//! cache, an image that could not be pulled, a run the forge cancelled) rather than because of
//! the change. Such a check is rerun once per head; a second failure is the change's.
//!
//! No model, no network: the signals are the check's name, how long it ran, whether it was
//! cancelled, its summary and, when an adapter can read it, the end of its log.

use crate::model::{Check, CheckState, PullRequest, Time};

/// What tells an infrastructure failure, from the configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InfraRules {
    /// A check that failed within this many seconds did not get to the repository's own
    /// commands (Gitea's "Failing after 1s" when the action cache was cleaned).
    pub fast_failure_secs: Time,
    /// Patterns of check names (`*` is any text) whose failure is always the infrastructure's,
    /// for example a job that only prepares a runner.
    pub jobs: Vec<String>,
    /// Texts, compared without case, that mark an infrastructure failure in the summary or the
    /// log of a check.
    pub log_patterns: Vec<String>,
}

/// The texts of [`InfraRules::log_patterns`] by default: runners that went away, caches and
/// registries that could not be reached.
pub const DEFAULT_LOG_PATTERNS: &[&str] = &[
    "remote not found",
    "the runner has received a shutdown signal",
    "lost communication with the server",
    "failed to pull image",
    "error response from daemon",
    "toomanyrequests",
    "could not resolve host",
];

impl Default for InfraRules {
    fn default() -> InfraRules {
        InfraRules {
            fast_failure_secs: 10,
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
                || self
                    .jobs
                    .iter()
                    .any(|j| crate::mainline::glob(j, &check.name))
                || check.duration.is_some_and(|d| d <= self.fast_failure_secs)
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
/// infrastructure. `log` reads the end of a check's log; it is asked only for a check the
/// other signals do not settle, and only while the head has not been rerun yet (after one
/// rerun a failure is the change's anyway).
pub fn mark(
    pulls: &mut [PullRequest],
    rules: &InfraRules,
    mut log: impl FnMut(&Check) -> Option<String>,
) {
    for pr in pulls.iter_mut() {
        let rerun = pr.history.reruns.contains(&pr.head);
        for check in pr.checks.iter_mut() {
            if !check.required || check.state != CheckState::Failure {
                continue;
            }
            check.infrastructure = rules.from_check(check)
                || (!rerun
                    && check.log_ref.is_some()
                    && !rules.log_patterns.is_empty()
                    && log(check).is_some_and(|text| rules.names(&text)));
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
        fast.duration = Some(2);
        fast.log_ref = Some("42".into());
        let mut optional = failed("docs");
        optional.required = false;
        optional.log_ref = Some("43".into());
        let no_log = failed("build");
        pr.checks = vec![with_log, fast, optional, no_log];
        let mut asked = vec![];
        let mut pulls = vec![pr];
        mark(&mut pulls, &rules, |c| {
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
        mark(&mut pulls, &rules, |_| panic!("the log is not needed"));
        assert!(!pulls[0].checks[0].infrastructure);
    }
}
