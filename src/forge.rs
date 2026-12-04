//! What a forge adapter offers: a read of one repository into the forge-neutral model.
//!
//! The scan and later steps depend on this trait, so the network stays behind it and tests
//! use a fake.

use crate::mainline::MainInput;
use crate::model::PullRequest;

/// Everything the detector needs about one repository.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub repo: String,
    pub default_branch: String,
    pub pulls: Vec<PullRequest>,
    pub main: MainInput,
}

pub trait Forge {
    /// Reads `owner/name` into a snapshot.
    fn snapshot(&self, repo: &str) -> Result<Snapshot, String>;

    /// The paths a commit of `repo` changed, when the snapshot did not say and the answer is
    /// complete; `None` otherwise.
    fn commit_files(&self, _repo: &str, _sha: &str) -> Option<Vec<String>> {
        None
    }
}
