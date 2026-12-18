//! Where a pass applies `repair_coordination` ([`crate::repair_coord`]) to a model repair it
//! was about to plan: start it (claiming the branch first), hold it back, or offer the pull
//! request to the project's developers first.

use crate::act::{Write, offer_repair};
use crate::classify::Class;
use crate::decide::{Action, Config, Decision, HandReason};
use crate::model::{PullRequest, Time};
use crate::model_repair_decide::{Case, FailedLog, ModelFacts, Portfolio};
use crate::repair::Task;
use crate::repair_coord::{Gate, Mode, coordinate};
use crate::repair_decide::RepairConfig;

/// What a pass does with a model repair it decided on.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// Plan the repair.
    Go,
    /// Not now: nothing is written, the next pass looks again.
    Hold,
    /// Offer the pull request to the developers first; the repair follows once the offer ran out.
    Offer(Vec<Write>),
}

/// The class a decision wants repaired with a model, if it does: a conflict (also one handed
/// over for a budget the model's own limits may still allow) or failed required checks.
pub fn repair_class(decision: &Decision) -> Option<Class> {
    match decision {
        Decision::Act(Action::RepairConflict)
        | Decision::HandToOwner {
            class: Class::Conflict,
            why: HandReason::RepairFailed | HandReason::BudgetSpent,
        } => Some(Class::Conflict),
        Decision::Act(Action::RepairFailure { class: Class::Red }) => Some(Class::Red),
        _ => None,
    }
}

/// Whether the model repair of `class` of `pr` may be planned now. `down`: who works on the
/// branch could not be read, so only the idle rule can allow it.
///
/// With `off` this is always [`Step::Go`]: today's behaviour, where the decision itself leaves a
/// pull request with a working session alone.
pub fn step(pr: &PullRequest, class: Class, config: &Config, down: bool, now: Time) -> Step {
    let c = &config.coordination;
    if c.mode == Mode::Off {
        return Step::Go;
    }
    let to = config
        .notify
        .as_ref()
        .filter(|_| !down && config.offer_secs.is_some());
    match coordinate(pr, class, c, to.is_some(), now) {
        // A working session is the decision's to handle: it is told, and never repaired over.
        Gate::Repair | Gate::Live => Step::Go,
        Gate::Wait { .. } => Step::Hold,
        Gate::Offer { until } => match to {
            Some(to) => Step::Offer(offer_repair(pr, class, config, to, until, now)),
            None => Step::Hold,
        },
    }
}

/// `task` claiming the branch before the repair starts, where the repository coordinates.
pub fn claiming(mut task: Box<Task>, config: &Config) -> Box<Task> {
    task.claim_first = config.coordination.mode != Mode::Off;
    task
}

// Helpers of the planning of a repair, kept here so that `pass` stays small.

/// Whether the repository has a model repair that `repair_coordination` may let go on with an
/// unreadable notifier, and `decision` wants it.
pub(crate) fn wants_model(
    repair: Option<&RepairConfig>,
    decision: &Decision,
    config: &Config,
) -> bool {
    config.coordination.mode != crate::repair_coord::Mode::Off
        && repair.is_some_and(|rc| rc.model.is_some())
        && repair_class(decision).is_some()
}

/// The repair of `case` of `pr`.
pub(crate) fn task_of(
    snapshot: &crate::forge::Snapshot,
    pr: &PullRequest,
    config: &Config,
    rc: &RepairConfig,
    case: Case,
    logs: Vec<FailedLog>,
) -> Box<Task> {
    Box::new(Task {
        repo: snapshot.repo.clone(),
        number: pr.number,
        head: pr.head.clone(),
        branch: pr.head_branch.clone(),
        base: pr.base_branch.clone(),
        default_branch: snapshot.default_branch.clone(),
        project: config.notify.as_ref().map(|n| n.project.clone()),
        config: rc.clone(),
        case,
        logs,
        claim_first: false,
    })
}

/// What the decision of a model repair knows about the repository.
pub(crate) fn model_facts<'a>(
    snapshot: &'a crate::forge::Snapshot,
    rc: &RepairConfig,
    runs_today: usize,
    blocked_until: Option<Time>,
    portfolio: Portfolio,
) -> ModelFacts<'a> {
    ModelFacts {
        name: &snapshot.repo,
        default_branch: &snapshot.default_branch,
        runs_today,
        blocked_until,
        gitea_unverified: rc.on_gitea && !rc.allow_gitea,
        portfolio,
    }
}

/// One model run planned: one less left of the limit across repositories.
pub(crate) fn spend(portfolio: &mut Portfolio) {
    if let Portfolio::Left(n) = portfolio {
        *n = n.saturating_sub(1);
    }
}

#[cfg(test)]
#[path = "pass_coord_test.rs"]
mod tests;
