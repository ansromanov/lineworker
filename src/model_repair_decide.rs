//! Whether lineworker may repair a conflict or red checks with a model, with what limits, which
//! paths the model's change may touch, and which logs of failed checks it is given. Pure, apart
//! from the process-wide [`Gate`] of a usage limit.
//!
//! A repository opts in with `[repository.repair.model]` (beside a top-level `[model]`, which
//! says how the model is paid for and whose pull requests may use it). The budgets are counted
//! from the `model-repair` markers on the pull requests (both cases together), so a restart
//! forgets nothing; a usage limit is a marker too (`why=usage-limit until=…`), so every pull
//! request of the repository waits for the reset.

use std::sync::atomic::{AtomicI64, Ordering};

use serde::{Deserialize, Serialize};

use crate::classify::Class;
use crate::model::{CheckState, PullRequest, Time};
use crate::model_access::ModelSection;
use crate::repair_decide::safe_branch;

pub(crate) const DAY: Time = 24 * 3600;

/// The most of the conflict diff a prompt may hold (and a workspace reads).
pub const MAX_DIFF_CAP: usize = 64 * 1024;

/// What a model's change may never touch unless a repository says otherwise.
pub const DEFAULT_DENY: &[&str] = &[".github/", "**/*.pem", "**/.env*"];

/// What a model may repair: a conflict (`"conflict"`), the failed required checks of a
/// pull request's head (`"red"`), or the unresolved review-bot threads (`"threads"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum Case {
    #[serde(rename = "conflict")]
    Conflict,
    #[serde(rename = "red")]
    RedChecks,
    /// The unresolved threads of the review bots on a green pull request (GitHub only).
    #[serde(rename = "threads")]
    Threads,
}

impl Case {
    /// The class of a pull request this case repairs.
    pub fn class(self) -> Class {
        match self {
            Case::Conflict => Class::Conflict,
            Case::RedChecks => Class::Red,
            Case::Threads => Class::UnresolvedThreads,
        }
    }
}

impl Case {
    /// What the repair of this case is, for people.
    pub fn repair_label(self) -> &'static str {
        match self {
            Case::Conflict => "repair the conflict with a model",
            Case::RedChecks => "repair the failed checks with a model",
            Case::Threads => "repair the review threads with a model",
        }
    }
}

/// The most review threads one prompt holds; the rest stay open for a person.
pub const MAX_THREADS: usize = 10;

/// One unresolved review thread a model is asked to fix or answer.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ThreadTask {
    /// The forge's node id; the model never sees it, lineworker resolves with it.
    pub id: String,
    pub path: String,
    pub line: Option<u64>,
    /// The text of the thread's first comment.
    pub text: String,
}

/// The unresolved threads of the review bots of `pr`, at most [`MAX_THREADS`], oldest first.
pub fn thread_tasks(pr: &PullRequest, rules: &crate::classify::Rules) -> Vec<ThreadTask> {
    crate::classify::bot_threads(pr, rules)
        .into_iter()
        .filter(|t| !t.id.is_empty())
        .take(MAX_THREADS)
        .map(|t| ThreadTask {
            id: t.id.clone(),
            path: t.path.clone(),
            line: t.line,
            text: t.body.clone(),
        })
        .collect()
}

/// The most failed required checks whose logs one prompt holds.
pub const MAX_FAILED_CHECKS: usize = 3;

/// Why the logs of a head's failed checks cannot go to a model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogProblem {
    /// A log is missing, empty, or the check keeps none the forge can read.
    Unreadable,
    /// More than [`MAX_FAILED_CHECKS`] required checks failed.
    TooMany,
}

impl LogProblem {
    /// The reason the pull request is handed to a person.
    pub fn hand_reason(self) -> crate::decide::HandReason {
        match self {
            LogProblem::Unreadable => crate::decide::HandReason::LogUnreadable,
            LogProblem::TooMany => crate::decide::HandReason::TooManyFailures,
        }
    }
}

/// The end of the log of one failed required check, as the forge gave it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct FailedLog {
    pub check: String,
    pub log: String,
}

/// The `[repository.repair.model]` section as written.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ModelRepairSection {
    /// The model (default `haiku`); a run that reports another model is a failure.
    pub model: Option<String>,
    /// Turns of one run (default 20).
    pub max_turns: Option<u32>,
    /// The time one run may take, in seconds (default 900).
    pub timeout_secs: Option<u64>,
    /// The most of the conflict diff the prompt holds (default 60000, at most 65536).
    pub max_diff_bytes: Option<usize>,
    /// Failed runs on one head before the hand-off (default 1).
    pub attempts_per_head: Option<usize>,
    /// Runs on one pull request within 24 hours (default 2).
    pub per_pull_per_day: Option<usize>,
    /// Runs in the repository within 24 hours, counted on its open pull requests (default 5).
    pub per_day: Option<usize>,
    /// Paths the change may touch; empty or unset: any path that is not denied.
    pub allowed_paths: Option<Vec<String>>,
    /// Paths it may never touch; replaces [`DEFAULT_DENY`].
    pub deny_paths: Option<Vec<String>>,
    /// Attempts of the repository in a row that pushed nothing before model repair is switched
    /// off for it until a repair pushes or the owner resets it (default 3; 0: never). Counted
    /// from the repair log, so it needs `[model] store_file`.
    pub disable_after_failures: Option<usize>,
    /// What the model repairs (default `["conflict"]`; `"red"` adds failed checks, `"threads"` review-bot threads).
    pub cases: Option<Vec<Case>>,
}

/// A repair with a model of one repository, with the defaults filled in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelRepairConfig {
    pub model: String,
    pub max_turns: u32,
    pub timeout_secs: u64,
    pub max_diff_bytes: usize,
    pub attempts_per_head: usize,
    pub per_pull_per_day: usize,
    pub per_day: usize,
    pub allowed_paths: Vec<String>,
    pub deny_paths: Vec<String>,
    pub cases: Vec<Case>,
    pub disable_after_failures: usize,
    /// The `[model]` section: how the model is paid for and whose pull requests may use it.
    pub access: ModelSection,
}

impl ModelRepairSection {
    /// The section checked and with its defaults; the error names `repo`.
    pub fn config(&self, repo: &str) -> Result<ModelRepairConfig, String> {
        let model = self.model.clone().unwrap_or_else(|| "haiku".into());
        if model.trim().is_empty() || model.starts_with('-') {
            return Err(format!("the model repair of {repo:?} names no model"));
        }
        let zero = [self.attempts_per_head, self.per_pull_per_day, self.per_day].contains(&Some(0))
            || self.max_turns == Some(0)
            || self.timeout_secs == Some(0)
            || self.max_diff_bytes == Some(0);
        if zero {
            return Err(format!(
                "the model repair of {repo:?} has a zero limit; remove the section to turn it off"
            ));
        }
        if self.max_diff_bytes.is_some_and(|b| b > MAX_DIFF_CAP) {
            return Err(format!(
                "the model repair of {repo:?} has max_diff_bytes above {MAX_DIFF_CAP}"
            ));
        }
        let lists = [&self.allowed_paths, &self.deny_paths];
        if lists
            .into_iter()
            .flatten()
            .any(|l| l.iter().any(|p| p.trim().is_empty()))
        {
            return Err(format!(
                "the model repair of {repo:?} has an empty entry in allowed_paths or deny_paths"
            ));
        }
        let mut cases = self.cases.clone().unwrap_or(vec![Case::Conflict]);
        if cases.is_empty() {
            return Err(format!(
                "the model repair of {repo:?} has no cases; remove the section to turn it off"
            ));
        }
        cases.dedup();
        Ok(ModelRepairConfig {
            model,
            max_turns: self.max_turns.unwrap_or(20),
            timeout_secs: self.timeout_secs.unwrap_or(900),
            max_diff_bytes: self.max_diff_bytes.unwrap_or(60_000),
            attempts_per_head: self.attempts_per_head.unwrap_or(1),
            per_pull_per_day: self.per_pull_per_day.unwrap_or(2),
            per_day: self.per_day.unwrap_or(5),
            allowed_paths: self.allowed_paths.clone().unwrap_or_default(),
            deny_paths: self
                .deny_paths
                .clone()
                .unwrap_or_else(|| DEFAULT_DENY.iter().map(|s| s.to_string()).collect()),
            cases,
            disable_after_failures: self.disable_after_failures.unwrap_or(3),
            access: ModelSection::default(),
        })
    }
}

/// Whether `path` matches `pattern`: a pattern ending in `/` is a directory and everything in
/// it; one starting with `**/` matches at any depth, the top included; otherwise it is the
/// whole path, `*` being any text (`/` included).
pub fn path_matches(pattern: &str, path: &str) -> bool {
    // Case does not count (a checkout on a case-insensitive file system reads `.GitHub/` as
    // `.github/`), nor a leading `./`.
    let pattern = normal(pattern.trim());
    let path = normal(path);
    let (p, path) = (pattern.as_str(), path.as_str());
    if p.ends_with('/') {
        return path.starts_with(p);
    }
    if let Some(rest) = p.strip_prefix("**/") {
        return crate::mainline::glob(rest, path)
            || crate::mainline::glob(&format!("*/{rest}"), path);
    }
    crate::mainline::glob(p, path)
}

/// `path` in lower case without leading `./`.
fn normal(path: &str) -> String {
    let mut p = path;
    while let Some(rest) = p.strip_prefix("./") {
        p = rest;
    }
    p.to_lowercase()
}

impl ModelRepairConfig {
    /// Whether the model's change may touch `path`.
    pub fn path_allowed(&self, path: &str) -> bool {
        let path = normal(path);
        let path = path.as_str();
        let sane = !path.is_empty()
            && !path.starts_with('/')
            && !path.split('/').any(|c| c == ".." || c == ".git");
        sane && !self.deny_paths.iter().any(|d| path_matches(d, path))
            && (self.allowed_paths.is_empty()
                || self.allowed_paths.iter().any(|a| path_matches(a, path)))
    }

    /// The paths of `paths` the change may not touch.
    pub fn refused(&self, paths: &[String]) -> Vec<String> {
        paths
            .iter()
            .filter(|p| !self.path_allowed(p))
            .cloned()
            .collect()
    }
}

/// What is known about the repository of a pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelFacts<'a> {
    pub name: &'a str,
    pub default_branch: &'a str,
    /// Model runs on the repository's open pull requests within 24 hours, including those
    /// planned earlier in this pass.
    pub runs_today: usize,
    /// The latest reset of a usage limit, from the markers or this process.
    pub blocked_until: Option<Time>,
    /// The repository is on Gitea and its repair section does not say `allow_gitea = true`.
    pub gitea_unverified: bool,
    /// What is left of `[model] repairs_per_day` across every repository, from the store.
    pub portfolio: Portfolio,
}

/// What is left of the limit of model repairs across every repository and forge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Portfolio {
    /// No `repairs_per_day`.
    Off,
    /// Runs that may still start within 24 hours.
    Left(usize),
    /// The store cannot be read: no model run starts (fail closed).
    Unreadable,
    /// The circuit breaker: this repository's attempts pushed nothing too often in a row.
    Disabled,
}

/// The portfolio of a `limit` given the runs the store counted in the last 24 hours (`used`).
pub fn portfolio(limit: Option<usize>, used: Result<usize, String>) -> Portfolio {
    match (limit, used) {
        (None, _) => Portfolio::Off,
        (Some(limit), Ok(used)) => Portfolio::Left(limit.saturating_sub(used)),
        (Some(_), Err(_)) => Portfolio::Unreadable,
    }
}

/// Why no model repair runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelSkip {
    GiteaUnverified,
    ProtectedBranch,
    Fork,
    BadBranchName,
    LiveSession,
    /// `[model]` is a subscription that does not serve this author.
    NotPermitted,
    AlreadyPushed,
    Handed,
    /// Nothing starts before this time: a usage limit.
    UsageLimit(Time),
    /// The model said it could not resolve this head: a person must.
    Unresolved,
    AttemptsSpent,
    PullBudgetSpent,
    DayBudgetSpent,
    /// The repository does not let the model repair this case.
    CaseOff,
    /// Red checks: no failed required check, or one failed because of the infrastructure.
    NotAChangeFailure,
    /// The store of the limit across repositories cannot be read: the run waits.
    StoreUnreadable,
    /// The circuit breaker switched model repair off for this repository.
    Disabled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelDecision {
    Repair,
    Skip(ModelSkip),
}

/// Whether lineworker may repair `case` of `pr` with a model now. `live` is the working
/// session the notifier knows on its branch.
pub fn model_repair_decision(
    pr: &PullRequest,
    config: &ModelRepairConfig,
    case: Case,
    live: Option<&str>,
    now: Time,
    repo: &ModelFacts<'_>,
) -> ModelDecision {
    let skip = ModelDecision::Skip;
    if !config.cases.contains(&case) {
        return skip(ModelSkip::CaseOff);
    }
    if case == Case::RedChecks && !change_failure(pr) {
        return skip(ModelSkip::NotAChangeFailure);
    }
    if repo.gitea_unverified {
        return skip(ModelSkip::GiteaUnverified);
    }
    let (head, base) = (pr.head_branch.as_str(), pr.base_branch.as_str());
    if head.is_empty()
        || base.is_empty()
        || head == base
        || head.eq_ignore_ascii_case(repo.default_branch)
    {
        return skip(ModelSkip::ProtectedBranch);
    }
    if pr.from_fork(repo.name) {
        return skip(ModelSkip::Fork);
    }
    if !safe_branch(head) || !safe_branch(base) {
        return skip(ModelSkip::BadBranchName);
    }
    if live.is_some() {
        return skip(ModelSkip::LiveSession);
    }
    if !config.access.permits(&pr.author) {
        return skip(ModelSkip::NotPermitted);
    }
    if repo.portfolio == Portfolio::Disabled {
        return skip(ModelSkip::Disabled);
    }
    let h = &pr.history;
    let from_head: Vec<_> = h
        .model_repairs
        .iter()
        .filter(|r| r.from_head == pr.head)
        .collect();
    if from_head.iter().any(|r| r.pushed_head.is_some()) {
        return skip(ModelSkip::AlreadyPushed);
    }
    // Threads were handed over before a model could take them (`no automatic fix`): the attempt
    // budgets bound the model, not that old hand-off.
    if case != Case::Threads
        && h.handed.iter().any(|x| {
            x.head == pr.head && x.class.as_deref().is_none_or(|c| c == case.class().slug())
        })
    {
        return skip(ModelSkip::Handed);
    }
    if let Some(until) = repo.blocked_until.filter(|u| *u > now) {
        return skip(ModelSkip::UsageLimit(until));
    }
    if from_head
        .iter()
        .any(|r| r.why.as_deref() == Some("unresolved"))
    {
        return skip(ModelSkip::Unresolved);
    }
    let attempts = from_head.iter().filter(|r| !limited(r)).count();
    if attempts >= config.attempts_per_head {
        return skip(ModelSkip::AttemptsSpent);
    }
    let today = h
        .model_repairs
        .iter()
        .filter(|r| !limited(r) && now - r.at < DAY)
        .count();
    if today >= config.per_pull_per_day {
        return skip(ModelSkip::PullBudgetSpent);
    }
    if repo.runs_today >= config.per_day {
        return skip(ModelSkip::DayBudgetSpent);
    }
    match repo.portfolio {
        Portfolio::Left(0) => skip(ModelSkip::DayBudgetSpent),
        Portfolio::Unreadable => skip(ModelSkip::StoreUnreadable),
        Portfolio::Off | Portfolio::Left(_) | Portfolio::Disabled => ModelDecision::Repair,
    }
}

/// A run that stopped at a usage limit: no attempt, no budget spent.
fn limited(r: &crate::model::ModelRepairRecord) -> bool {
    r.why.as_deref() == Some("usage-limit")
}

/// The failed required checks of `pr`'s head.
fn failed_required(pr: &PullRequest) -> impl Iterator<Item = &crate::model::Check> {
    pr.checks
        .iter()
        .filter(|c| c.required && c.state == CheckState::Failure)
}

/// Whether `pr`'s head failed a required check because of the change: at least one failed,
/// and none of them because of the infrastructure (that is rerun first, and a second failure a
/// rule still names the infrastructure's is left to a person).
fn change_failure(pr: &PullRequest) -> bool {
    let mut failed = failed_required(pr).peekable();
    failed.peek().is_some() && failed.all(|c| !c.infrastructure)
}

/// The end of the log of every failed required check of `pr`, read with `read` (the forge's
/// reader). [`LogProblem::Unreadable`] when one cannot be attributed to a job the forge can read
/// (no log reference: a status of another system) or the forge gives none or an empty one (and,
/// defensively, when none failed); [`LogProblem::TooMany`] when more than [`MAX_FAILED_CHECKS`]
/// failed. Then no model runs.
pub fn failed_logs(
    pr: &PullRequest,
    mut read: impl FnMut(&crate::model::Check) -> Option<String>,
) -> Result<Vec<FailedLog>, LogProblem> {
    let failed: Vec<_> = failed_required(pr).collect();
    if failed.is_empty() {
        return Err(LogProblem::Unreadable);
    }
    if failed.len() > MAX_FAILED_CHECKS {
        return Err(LogProblem::TooMany);
    }
    failed
        .into_iter()
        .map(|c| {
            c.log_ref.as_ref().ok_or(LogProblem::Unreadable)?;
            match read(c) {
                Some(log) if !log.trim().is_empty() => Ok(FailedLog {
                    check: c.name.clone(),
                    log,
                }),
                _ => Err(LogProblem::Unreadable),
            }
        })
        .collect()
}

/// Model runs recorded on `pulls` within 24 hours of `now`.
pub fn runs_today(pulls: &[PullRequest], now: Time) -> usize {
    pulls
        .iter()
        .flat_map(|p| &p.history.model_repairs)
        .filter(|r| !limited(r) && now - r.at < DAY)
        .count()
}

/// The latest usage-limit reset recorded on `pulls`.
pub fn blocked_until(pulls: &[PullRequest]) -> Option<Time> {
    pulls
        .iter()
        .flat_map(|p| &p.history.model_repairs)
        .filter_map(|r| r.until)
        .max()
}

/// The latest usage-limit reset this process saw, across repositories: a limit is the
/// account's, not one repository's.
#[derive(Debug, Default)]
pub struct Gate(AtomicI64);

impl Gate {
    pub fn note(&self, until: Time) {
        self.0.fetch_max(until, Ordering::Relaxed);
    }

    pub fn until(&self) -> Option<Time> {
        Some(self.0.load(Ordering::Relaxed)).filter(|t| *t > 0)
    }
}

/// The process's [`Gate`].
pub fn gate() -> &'static Gate {
    static GATE: Gate = Gate(AtomicI64::new(0));
    &GATE
}

impl ModelSkip {
    /// A line for the report.
    pub fn describe(self) -> String {
        match self {
            ModelSkip::UsageLimit(t) => format!(
                "the model's usage limit holds every model run until {}",
                crate::time::utc(t)
            ),
            ModelSkip::NotPermitted => {
                "the [model] subscription does not serve this pull request's author".into()
            }
            ModelSkip::Unresolved => "the model could not resolve this head".into(),
            ModelSkip::CaseOff => "the repository does not let the model repair this".into(),
            ModelSkip::NotAChangeFailure => "no required check failed because of the change".into(),
            ModelSkip::StoreUnreadable => {
                "the state store of the daily limit cannot be read".into()
            }
            other => format!("{other:?}"),
        }
    }
}

#[cfg(test)]
#[path = "model_repair_decide_test.rs"]
mod tests;
