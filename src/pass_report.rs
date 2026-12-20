//! Small reporting helpers used by a repository pass.

use crate::act::Write;
use crate::decide::Config;
use crate::executor::{Done, Refused};
use crate::model::PullRequest;

/// The owner label follows the forge facts of every open pull request, with no state kept.
pub(crate) fn owner_label_items(
    pulls: &[PullRequest],
    main: &crate::mainline::MainState,
    can: crate::act::Abilities,
    config: &Config,
    now: crate::model::Time,
) -> Vec<crate::pass::Item> {
    let mut items = Vec::new();
    for pr in pulls {
        let Some(write) = crate::act::owner_label_write(pr, config) else {
            continue;
        };
        // A hand-over planned in this pass adds the label itself: do not take it off first.
        let handing = matches!(write, Write::Unlabel { .. })
            && crate::act::plan(
                pr,
                &crate::decide::decide(pr, main, now, config),
                can,
                config,
                now,
            )
            .iter()
            .any(|w| matches!(w, Write::Label { label, .. } if *label == config.label));
        if !handing {
            items.push(crate::pass::Item::Pull {
                pr: Box::new(pr.clone()),
                writes: vec![write],
            });
        }
    }
    items
}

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
        Write::Unlabel { .. } => "unlabel".into(),
        Write::ResolveThread { .. } => "resolve_thread".into(),
        Write::Notice { .. } => "notice".into(),
        Write::OwnerDigest(_) => "owner_digest_entry".into(),
        Write::Review { .. } => "review".into(),
        Write::Comment { body, .. } => match crate::markers::kind_of(body) {
            Some(kind) => format!("record_{kind}"),
            None => "comment".into(),
        },
    }
}

/// Counts writes in one executor batch, including a write that stopped the batch.
pub(crate) fn count_batch(writes: &[Write], result: &Result<Done, Refused<'_>>) {
    let ((lines, _), refused) = match result {
        Ok(done) => (done, None),
        Err(r) => (&r.done, Some(r.write)),
    };
    for (write, line) in writes.iter().zip(lines) {
        let outcome = if line.starts_with("failed to ") {
            "failed"
        } else if line.starts_with("left out ") {
            "skipped"
        } else {
            "done"
        };
        crate::metrics::action(&action_of(write), outcome, 1);
    }
    if let Some(write) = refused {
        crate::metrics::action(&action_of(write), "refused", 1);
    }
}

/// The report of a batch the executor stopped: what was done, then what failed.
pub(crate) fn stopped(refused: &Refused<'_>) -> String {
    let mut parts = refused.done.0.clone();
    parts.push(format!(
        "failed to {}: {}",
        crate::act::describe(refused.write),
        refused.error
    ));
    parts.join("; ")
}

/// How a line of the report ended, for the page.
pub(crate) fn outcome_of(apply: bool, line: &str, failed: bool) -> &'static str {
    if !apply {
        "would"
    } else if line.starts_with("did ") && !failed {
        "did"
    } else {
        "failed"
    }
}

/// A key for the store: one use of `kind` on a pull request.
pub(crate) fn key(repo: &str, number: u64, kind: &str) -> String {
    format!("{repo}#{number}:{kind}")
}
