//! Text helpers for a red-default-branch repair proposal.

use crate::repair::Task;

/// What the repair of `task` is, for people.
pub(crate) fn what(task: &Task) -> &'static str {
    if task.proposal {
        "propose a repair for the red default branch"
    } else {
        task.case.repair_label()
    }
}

/// The failed checks of `task`, quoted.
pub(crate) fn checks(task: &Task) -> String {
    // A check's name comes from the pull request's workflow: it cannot break out of its quote.
    let names: Vec<String> = task
        .logs
        .iter()
        .map(|l| format!("`{}`", l.check.replace('`', "'")))
        .collect();
    if names.is_empty() {
        "the failed checks".into()
    } else {
        names.join(", ")
    }
}
