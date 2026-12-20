//! Forge writes and proposal support, behind a fakeable interface.

use crate::act::Write;

/// Changes on the forge; every write of lineworker goes through this, so tests use a fake.
pub trait Writer {
    fn write(&self, repo: &str, write: &Write) -> Result<(), String>;
    /// Whether [`Write::Rerun`] is supported.
    fn can_rerun(&self) -> bool;
    /// The git remote of `repo` with the token that writes to it, for a repair's push; `None`
    /// where the writer cannot push.
    fn git_remote(&self, _repo: &str) -> Option<crate::workspace::Remote> {
        None
    }
    /// The repository's default branch, read now, right before a repair's push; `None` where
    /// the writer cannot read it, and then a repair pushes nothing.
    fn default_branch(&self, _repo: &str) -> Option<Result<String, String>> {
        None
    }
    /// The current head of a branch, read immediately before a proposal push.
    fn branch_head(&self, _repo: &str, _branch: &str) -> Option<Result<String, String>> {
        None
    }
    /// The head commit of pull request `number`, read now, right before a repair's push; `None`
    /// where the writer cannot read it (the push then rests on git refusing a branch that moved).
    fn pull_head(&self, _repo: &str, _number: u64) -> Option<Result<String, String>> {
        None
    }
    /// Opens a repair proposal from a pushed branch. Unsupported for forges without this API.
    fn create_proposal(
        &self,
        _repo: &str,
        _branch: &str,
        _base: &str,
        _title: &str,
        _body: &str,
    ) -> Result<(), String> {
        Err("this forge cannot open a repair proposal".into())
    }
}
