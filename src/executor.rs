//! Doing the planned work. See docs/adr/0001-planner-executor-state.md.
//!
//! The planner ([`crate::pass::plan`]) emits [`Write`]s; an [`Executor`] performs them. The
//! in-process executor does the forge writes and notices through a [`Writer`] and a
//! [`Notifier`]; a runner for model work (a process, a container, a Kubernetes Job) is another
//! implementation, and tests use a fake.

use crate::act::{Write, Writer, execute};
use crate::notify::{Notice, Notifier, Sent};

/// What an executor reports for a list of writes: a line about each write done and the number
/// of notices that failed without stopping the rest; or the write that failed and the error.
pub type Done = (Vec<String>, usize);
pub type Refused<'a> = (&'a Write, String);

pub trait Executor {
    /// Performs `writes` of `repo` in order, stopping at the first that fails.
    fn run<'a>(&self, repo: &str, writes: &'a [Write]) -> Result<Done, Refused<'a>>;
    /// Whether [`Write::Rerun`] is supported.
    fn can_rerun(&self) -> bool;
    /// Sends a notice that belongs to no pull request (the default branch is red).
    fn notice(&self, notice: &Notice) -> Result<Sent, String>;
}

/// Forge writes and notices in this process.
pub struct InProcess<'a> {
    pub writer: &'a dyn Writer,
    pub notifier: Option<&'a dyn Notifier>,
}

impl Executor for InProcess<'_> {
    fn run<'a>(&self, repo: &str, writes: &'a [Write]) -> Result<Done, Refused<'a>> {
        execute(self.writer, self.notifier, repo, writes)
    }

    fn can_rerun(&self) -> bool {
        self.writer.can_rerun()
    }

    fn notice(&self, notice: &Notice) -> Result<Sent, String> {
        self.notifier
            .ok_or_else(|| "no notifier is configured".to_string())?
            .notice(notice)
    }
}
