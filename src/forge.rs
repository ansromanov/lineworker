//! What a forge adapter offers: a read of one repository into the forge-neutral model.
//!
//! The scan and later steps depend on this trait, so the network stays behind it and tests
//! use a fake.

use crate::mainline::MainInput;
use crate::model::{Check, PullRequest};

/// Everything the detector needs about one repository.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub repo: String,
    pub default_branch: String,
    pub pulls: Vec<PullRequest>,
    pub main: MainInput,
    /// Putting a pull request into the merge queue cannot merge it at once (see
    /// [`crate::act::Abilities::queue`]).
    pub can_queue: bool,
    /// What could not be read, for the report.
    pub warnings: Vec<String>,
}

pub trait Forge {
    /// Reads `owner/name` into a snapshot.
    fn snapshot(&self, repo: &str) -> Result<Snapshot, String>;

    /// The paths a commit of `repo` changed, when the snapshot did not say and the answer is
    /// complete; `None` otherwise.
    fn commit_files(&self, _repo: &str, _sha: &str) -> Option<Vec<String>> {
        None
    }

    /// The end of the log of a check of `repo` (see [`Check::log_ref`]), when the forge can
    /// give it; `None` otherwise.
    fn check_log(&self, _repo: &str, _check: &Check) -> Option<String> {
        None
    }

    /// Whether a branch exists. `None` means the forge could not establish this; callers that
    /// use branch existence for deduplication must fail closed in that case.
    fn branch_exists(&self, _repo: &str, _branch: &str) -> Option<bool> {
        None
    }
}

/// Whether an error of a request says the forge rejected the token (HTTP 401): every other
/// repository of that forge would be rejected the same way.
pub fn token_rejected(error: &str) -> bool {
    error.contains("HTTP 401 ") || error.ends_with("HTTP 401")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_401_is_a_rejected_token() {
        assert!(token_rejected("GET /repos/a/b: HTTP 401 invalid token"));
        assert!(!token_rejected("GET /repos/a/b: HTTP 404 Not Found"));
        assert!(!token_rejected("HTTP 403 rate limited"));
    }
}
