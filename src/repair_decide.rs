//! Whether lineworker may repair a conflicting pull request without a model, and with what.
//!
//! A repository opts in with a `[repository.repair]` section that names the files it can
//! regenerate (lock files, generated indexes), the command that regenerates them and the fast
//! check a repair must pass before it is pushed. [`repair_decision`] is pure: every safety rule
//! of a repair (never the default branch, never a fork, never a branch somebody works on, one
//! push per head, the budgets) is decided here from what was read, and tested with plain values.
//! The budgets are counted from the `repair` markers on the pull requests (see
//! [`crate::markers`]), so a restart forgets nothing.

use serde::Deserialize;

use crate::model::{History, PullRequest, Time};

const DAY: Time = 24 * 3600;

/// The `[repository.repair]` section as written.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RepairSection {
    /// Patterns of the whole path (`*` is any text, `/` included) of files the repository
    /// regenerates.
    #[serde(default)]
    pub regenerable: Vec<String>,
    /// The command that regenerates them, as argv (no shell).
    #[serde(default)]
    pub regenerate: Vec<String>,
    /// The repository's fast check, as argv (no shell); a repair is pushed only when it passes.
    #[serde(default)]
    pub fast_check: Vec<String>,
    /// Failed attempts on one head before the pull request goes to a person (default 2).
    pub attempts_per_head: Option<usize>,
    /// Repairs of one pull request within 24 hours (default 3).
    pub per_pull_per_day: Option<usize>,
    /// Repairs in the repository within 24 hours, counted on its open pull requests (default 10).
    pub per_day: Option<usize>,
    /// The time each command may take, in seconds (default 600).
    pub timeout_secs: Option<u64>,
    /// Repair on a Gitea forge, where pushing with the token was not verified (default false).
    pub allow_gitea: Option<bool>,
    /// Repairing with a model what the repair without one cannot (needs a top-level
    /// `[model]`); with it, `regenerable` and `regenerate` may be left out.
    pub model: Option<crate::model_repair_decide::ModelRepairSection>,
    /// Where the repair runs (default: in lineworker's process).
    pub runner: Option<crate::repair_job::RunnerSection>,
}

/// What a repair of a repository may do, with the defaults filled in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepairConfig {
    pub regenerable: Vec<String>,
    pub regenerate: Vec<String>,
    pub fast_check: Vec<String>,
    pub attempts_per_head: usize,
    pub per_pull_per_day: usize,
    pub per_day: usize,
    pub timeout_secs: u64,
    /// The repository lives on a Gitea forge.
    pub on_gitea: bool,
    pub allow_gitea: bool,
    /// The repair with a model, when configured.
    pub model: Option<crate::model_repair_decide::ModelRepairConfig>,
    /// Where the repair runs.
    pub runner: crate::repair_job::RepairRunner,
}

impl RepairSection {
    /// The section checked and with its defaults; the error names `repo`.
    pub fn config(&self, repo: &str) -> Result<RepairConfig, String> {
        let blank = |v: &[String]| v.is_empty() || v.iter().any(|s| s.trim().is_empty());
        // With a model, the repair without one is optional: both of its keys or neither.
        let without_model =
            self.model.is_none() || !self.regenerable.is_empty() || !self.regenerate.is_empty();
        for (key, v, required) in [
            ("regenerable", &self.regenerable, without_model),
            ("regenerate", &self.regenerate, without_model),
            ("fast_check", &self.fast_check, true),
        ] {
            if required && blank(v) {
                return Err(format!(
                    "the repair of {repo:?} needs a non-empty {key} without empty entries"
                ));
            }
        }
        if [self.attempts_per_head, self.per_pull_per_day, self.per_day].contains(&Some(0))
            || self.timeout_secs == Some(0)
        {
            return Err(format!(
                "the repair of {repo:?} has a zero limit; remove the section to turn repair off"
            ));
        }
        let model = self.model.as_ref().map(|m| m.config(repo)).transpose()?;
        let timeout_secs = self.timeout_secs.unwrap_or(600);
        // The regeneration and the fast check, and the model's run.
        // `None` when they add up beyond what a deadline can hold: a Job runner refuses that.
        let budget = timeout_secs
            .checked_mul(2)
            .and_then(|c| c.checked_add(model.as_ref().map_or(0, |m| m.timeout_secs)));
        let runner = match &self.runner {
            Some(r) => r.config(repo, model.is_some(), budget)?,
            None => crate::repair_job::RepairRunner::Local,
        };
        Ok(RepairConfig {
            regenerable: self.regenerable.clone(),
            regenerate: self.regenerate.clone(),
            fast_check: self.fast_check.clone(),
            attempts_per_head: self.attempts_per_head.unwrap_or(2),
            per_pull_per_day: self.per_pull_per_day.unwrap_or(3),
            per_day: self.per_day.unwrap_or(10),
            timeout_secs,
            on_gitea: false,
            allow_gitea: self.allow_gitea.unwrap_or(false),
            model,
            runner,
        })
    }
}

impl RepairConfig {
    /// Whether `path` is a file the repository regenerates.
    pub fn regenerable(&self, path: &str) -> bool {
        self.regenerable
            .iter()
            .any(|p| crate::mainline::glob(p.trim(), path))
    }
}

/// What is known about the repository of a pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoFacts<'a> {
    /// `owner/name`.
    pub name: &'a str,
    pub default_branch: &'a str,
    /// Repairs recorded on the repository's open pull requests within the last 24 hours,
    /// including those planned earlier in this pass.
    pub repairs_today: usize,
}

/// Why no repair runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    /// The repository has no `[repository.repair]`.
    Off,
    /// The head branch is the default branch or the base itself (or either is unknown).
    ProtectedBranch,
    /// The head branch lives in a fork: lineworker cannot push to it.
    Fork,
    /// A branch name git could read as an option or a refspec.
    BadBranchName,
    /// A session works on the branch: it is told instead (the notifier's path).
    LiveSession,
    /// lineworker already pushed a repair from this head; the forge has not caught up.
    AlreadyPushed,
    /// The repository is on Gitea, where a repair's push is not verified yet, and its section
    /// does not say `allow_gitea = true`.
    GiteaUnverified,
    /// The head was handed to a person in conflict already: nothing more is written about it.
    Handed,
    /// A conflict of this head is outside the regenerable files: no retry can help.
    Unfit,
    /// The failed attempts on this head are spent.
    AttemptsSpent,
    /// The repairs of this pull request in 24 hours are spent.
    PullBudgetSpent,
    /// The repairs of the repository in 24 hours are spent.
    DayBudgetSpent,
}

impl Skip {
    /// A line for the report.
    pub fn describe(self) -> &'static str {
        match self {
            Skip::Off => "repair is off for this repository",
            Skip::GiteaUnverified => {
                "repair on Gitea is not verified yet; allow_gitea = true turns it on"
            }
            Skip::ProtectedBranch => "its branch is the default branch or its base",
            Skip::Fork => "its branch is in a fork, where lineworker cannot push",
            Skip::BadBranchName => "a branch name git could misread",
            Skip::LiveSession => "a session works on its branch",
            Skip::AlreadyPushed => "a repair from this head was pushed already",
            Skip::Handed => "this head was handed to a person already",
            Skip::Unfit => {
                "a conflict of this head is in a file the repository does not regenerate"
            }
            Skip::AttemptsSpent => "the attempts on this head are spent",
            Skip::PullBudgetSpent => "the repairs of this pull request today are spent",
            Skip::DayBudgetSpent => "the repairs of this repository today are spent",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepairDecision {
    Repair,
    Skip(Skip),
}

/// Whether a branch name is safe to hand to git as a plain branch: not an option, not a
/// refspec, not a range, nothing git refuses in a ref name.
pub fn safe_branch(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['-', '+', '/', '.'])
        && !name.ends_with(['/', '.'])
        && !name.ends_with(".lock")
        && !name.contains("..")
        && !name.contains("@{")
        && !name.contains("//")
        && !name
            .chars()
            .any(|c| c.is_control() || " ~^:?*[\\".contains(c))
}

/// Whether lineworker may repair the conflict of `pr` now. `history` is what its markers say,
/// `live_session` the working session the notifier knows on its branch.
pub fn repair_decision(
    pr: &PullRequest,
    config: Option<&RepairConfig>,
    history: &History,
    live_session: Option<&str>,
    now: Time,
    repo: &RepoFacts<'_>,
) -> RepairDecision {
    let Some(config) = config else {
        return RepairDecision::Skip(Skip::Off);
    };
    let skip = RepairDecision::Skip;
    if config.on_gitea && !config.allow_gitea {
        return skip(Skip::GiteaUnverified);
    }
    let (head, base) = (pr.head_branch.as_str(), pr.base_branch.as_str());
    if head.is_empty()
        || base.is_empty()
        || head == base
        || head.eq_ignore_ascii_case(repo.default_branch)
    {
        return skip(Skip::ProtectedBranch);
    }
    if pr.from_fork(repo.name) {
        return skip(Skip::Fork);
    }
    if !safe_branch(head) || !safe_branch(base) {
        return skip(Skip::BadBranchName);
    }
    if live_session.is_some() {
        return skip(Skip::LiveSession);
    }
    let from_head: Vec<_> = history
        .repairs
        .iter()
        .filter(|r| r.from_head == pr.head)
        .collect();
    if from_head.iter().any(|r| r.pushed_head.is_some()) {
        return skip(Skip::AlreadyPushed);
    }
    if history.handed.iter().any(|h| {
        h.head == pr.head
            && h.class
                .as_deref()
                .is_none_or(|c| c == crate::classify::Class::Conflict.slug())
    }) {
        return skip(Skip::Handed);
    }
    if from_head.iter().any(|r| r.why.as_deref() == Some("unfit")) {
        return skip(Skip::Unfit);
    }
    if from_head.len() >= config.attempts_per_head {
        return skip(Skip::AttemptsSpent);
    }
    let today = history.repairs.iter().filter(|r| now - r.at < DAY).count();
    if today >= config.per_pull_per_day {
        return skip(Skip::PullBudgetSpent);
    }
    if repo.repairs_today >= config.per_day {
        return skip(Skip::DayBudgetSpent);
    }
    RepairDecision::Repair
}

/// Repairs recorded on `pulls` within 24 hours of `now`.
pub fn repairs_today(pulls: &[PullRequest], now: Time) -> usize {
    pulls
        .iter()
        .flat_map(|p| &p.history.repairs)
        .filter(|r| now - r.at < DAY)
        .count()
}

#[cfg(test)]
#[path = "repair_decide_test.rs"]
mod tests;
