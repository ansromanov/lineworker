//! Small reporting helpers used by a repository pass.

use crate::act::Write;
use crate::decide::Config;
use crate::model::PullRequest;

/// The row of the stats page for a pull request that is stuck (not healthy, not skipped).
pub(super) fn stuck_row(
    pr: &PullRequest,
    decision: &crate::decide::Decision,
    config: &Config,
) -> Option<crate::stats::PullRow> {
    let class = decision.class_label();
    if matches!(class, "healthy" | "skipped") {
        return None;
    }
    let since = match crate::classify::classify(pr, &config.rules) {
        crate::classify::State::Stuck { since, .. } => Some(since),
        _ => None,
    };
    Some(crate::stats::PullRow {
        number: pr.number,
        title: pr.title.clone(),
        url: pr.url.clone(),
        class: class.to_string(),
        since,
    })
}

/// The `action` label of a write for metrics.
pub fn action_of(write: &Write) -> String {
    match write {
        Write::Queue { .. } => "queue".into(),
        Write::Rerun { .. } => "rerun".into(),
        Write::Label { .. } => "label".into(),
        Write::ResolveThread { .. } => "resolve_thread".into(),
        Write::Notice { .. } => "notice".into(),
        Write::Review { .. } => "review".into(),
        Write::Comment { body, .. } => match crate::markers::kind_of(body) {
            Some(kind) => format!("record_{kind}"),
            None => "comment".into(),
        },
    }
}
