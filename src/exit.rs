//! What a `run` over many repositories says about its failures.
//!
//! A repository can fail on its own (a 404 for one the token cannot see, a refused connection)
//! while the others are served. By default any failure fails the run, so a scheduler notices.
//! With `fail_on_repository_error = false` the failures are still printed, with one summary
//! line, and the run succeeds.

/// The summary line of `failed` repositories out of `total`; `None` when none failed.
pub fn summary(failed: usize, total: usize) -> Option<String> {
    (failed > 0).then(|| format!("{failed} of {total} repositories failed"))
}

/// Whether the run as a whole fails.
pub fn fails(failed: usize, fail_on_repository_error: bool) -> bool {
    failed > 0 && fail_on_repository_error
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_said_when_nothing_failed() {
        assert_eq!(summary(0, 49), None);
        assert!(!fails(0, true));
    }

    #[test]
    fn failures_are_counted_in_one_line() {
        assert_eq!(
            summary(5, 49).as_deref(),
            Some("5 of 49 repositories failed")
        );
    }

    #[test]
    fn a_failure_fails_the_run_unless_the_configuration_says_otherwise() {
        assert!(fails(1, true));
        assert!(!fails(1, false));
    }
}
