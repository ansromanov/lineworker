//! Doing the planned work. See docs/adr/0001-planner-executor-state.md.
//!
//! The planner ([`crate::pass::plan`]) emits [`Write`]s; an [`Executor`] performs them. The
//! in-process executor does the forge writes and notices through a [`Writer`] and a
//! [`Notifier`]; a runner for model work (a process, a container, a Kubernetes Job) is another
//! implementation, and tests use a fake.

use crate::act::{Write, Writer, execute};
use crate::model::Time;
use crate::notify::{Notice, Notifier, Sent};
use crate::repair::{Report, Task};
use crate::workspace::Workspaces;

/// What an executor reports for a list of writes: a line about each write attempted (`did …`,
/// `failed to …`) and the number of parts that failed without stopping the rest.
pub type Done = (Vec<String>, usize);

/// A write whose failure stopped the writes after it, with what was done before.
#[derive(Debug)]
pub struct Refused<'a> {
    pub done: Done,
    pub write: &'a Write,
    pub error: String,
}

pub trait Executor {
    /// Performs `writes` of `repo` in order, each on its own, stopping at a failed write that
    /// the rest depends on (see [`execute`]).
    fn run<'a>(&self, repo: &str, writes: &'a [Write]) -> Result<Done, Refused<'a>>;
    /// Whether [`Write::Rerun`] is supported.
    fn can_rerun(&self) -> bool;
    /// Sends a notice that belongs to no pull request (the default branch is red).
    fn notice(&self, notice: &Notice) -> Result<Sent, String>;
    /// Attempts a repair and writes its result comment (see [`crate::repair::run`]); `Err`
    /// when it could not start or its record could not be written.
    fn repair(&self, _repo: &str, _task: &Task, _now: Time) -> Result<Report, String> {
        Err("no repair runner is configured".into())
    }
    /// Attempts a repair with a model and writes its result comment (see
    /// [`crate::model_repair::run`]); `Err` when it could not start or its record could not be
    /// written.
    fn model_repair(&self, _repo: &str, _task: &Task, _now: Time) -> Result<Report, String> {
        Err("no model runner is configured".into())
    }
    /// The time now: a repair takes minutes, so what it spent is recorded when it returns,
    /// not when the pass began.
    fn clock(&self) -> Time {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as Time)
    }
}

/// Forge writes and notices in this process.
pub struct InProcess<'a> {
    pub writer: &'a dyn Writer,
    pub notifier: Option<&'a dyn Notifier>,
    /// Configuration problems already reported by this process.
    pub reported: &'a crate::store::Reported,
    /// Where repairs run; `None`: no repair runs.
    pub workspaces: Option<&'a dyn Workspaces>,
    /// What runs a model; `None`: no repair with a model runs.
    pub runner: Option<&'a dyn crate::model_run::ModelRunner>,
    /// What runs a repair's Kubernetes Job; `None` where lineworker cannot reach the
    /// Kubernetes API (outside a cluster), and a repository that names a Job fails closed.
    pub jobs: Option<&'a crate::repair_job_run::Jobs<'a>>,
}

impl Executor for InProcess<'_> {
    fn run<'a>(&self, repo: &str, writes: &'a [Write]) -> Result<Done, Refused<'a>> {
        execute(self.writer, self.notifier, self.reported, repo, writes)
    }

    fn can_rerun(&self) -> bool {
        self.writer.can_rerun()
    }

    fn notice(&self, notice: &Notice) -> Result<Sent, String> {
        self.notifier
            .ok_or_else(|| "no notifier is configured".to_string())?
            .notice(notice)
    }

    fn repair(&self, repo: &str, task: &Task, now: Time) -> Result<Report, String> {
        let jobs = match self.jobs_for(task) {
            Ok(jobs) => jobs,
            Err(e) => return self.once(repo, e),
        };
        let workspaces = self.workspaces.ok_or("no repair runner is configured")?;
        let remote = self
            .writer
            .git_remote(repo)
            .ok_or("this forge gives no git remote to push to")?;
        if let Some(jobs) = jobs {
            return crate::repair_job_run::repair(
                jobs,
                workspaces,
                self.writer,
                self.notifier,
                &remote,
                task,
                &crate::repair::agent(),
                now,
            );
        }
        crate::repair::run(
            workspaces,
            self.writer,
            self.notifier,
            &remote,
            task,
            &crate::repair::agent(),
            now,
        )
    }

    fn model_repair(&self, repo: &str, task: &Task, now: Time) -> Result<Report, String> {
        let jobs = match self.jobs_for(task) {
            Ok(jobs) => jobs,
            Err(e) => return self.once(repo, e),
        };
        let workspaces = self.workspaces.ok_or("no repair runner is configured")?;
        if let Some(jobs) = jobs {
            // The model runs in the Job with the credential of its Secret: lineworker's own
            // model credential is not read.
            let remote = self
                .writer
                .git_remote(repo)
                .ok_or("this forge gives no git remote to push to")?;
            return match crate::repair_job_run::model_repair(
                jobs,
                workspaces,
                self.writer,
                self.notifier,
                &remote,
                task,
                &crate::repair::agent(),
                now,
                crate::model_repair_decide::gate(),
            ) {
                Err(e) if e.starts_with(crate::act::CONFIG) => self.once(repo, e),
                other => other,
            };
        }
        let runner = self.runner.ok_or("no model runner is configured")?;
        // A credential that cannot be read or is refused is the configuration's problem: said
        // once per repository and process, then quietly; no attempt is recorded, so nothing is
        // spent and nothing is handed to a person.
        if let Err(e) = runner.ready() {
            let e = crate::act::config_problem(&format!("the model cannot run: {e}"));
            return self.once(repo, e);
        }
        let remote = self
            .writer
            .git_remote(repo)
            .ok_or("this forge gives no git remote to push to")?;
        match crate::model_repair::run(
            workspaces,
            runner,
            self.writer,
            self.notifier,
            &remote,
            task,
            &crate::repair::agent(),
            now,
            crate::model_repair_decide::gate(),
        ) {
            Err(e) if e.starts_with(crate::act::CONFIG) => self.once(repo, e),
            other => other,
        }
    }
}

impl<'a> InProcess<'a> {
    /// Where the repair of `task` runs: `None` in this process, the Job runner for a repository
    /// that names a Kubernetes Job, or the configuration problem of one that cannot start here.
    fn jobs_for(&self, task: &Task) -> Result<Option<&'a crate::repair_job_run::Jobs<'a>>, String> {
        match (&task.config.runner, self.jobs) {
            (crate::repair_job::RepairRunner::Local, _) => Ok(None),
            (crate::repair_job::RepairRunner::KubernetesJob(_), Some(jobs)) => Ok(Some(jobs)),
            (crate::repair_job::RepairRunner::KubernetesJob(_), None) => {
                Err(crate::act::config_problem(
                    "the repair names the runner kind \"kubernetes-job\", and lineworker cannot \
                     reach the Kubernetes API here (it runs outside a cluster or without its \
                     service account); nothing of the repair runs in lineworker's process",
                ))
            }
        }
    }

    /// A configuration problem `e`: the error the first time for `repo`, a quiet line after.
    fn once(&self, repo: &str, e: String) -> Result<Report, String> {
        if self.reported.first(&format!("{repo}: {e}")) {
            return Err(e);
        }
        Ok(Report {
            pushed: None,
            line: "left out the repair (a configuration problem reported before)".into(),
            spent: false,
            record: None,
        })
    }
}
