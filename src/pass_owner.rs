//! The current owner-stage rows from one repository pass.

use crate::decide::Config;
use crate::forge::Snapshot;
use crate::notify::Notifier;
use crate::stats::OwnerRow;

pub(super) fn rows(
    snapshot: &Snapshot,
    config: &Config,
    notifier: Option<&dyn Notifier>,
) -> Vec<OwnerRow> {
    snapshot
        .pulls
        .iter()
        .filter_map(|pr| {
            let stage = crate::owner_stage::owner_stage(pr, config)?;
            let session = match (config.notify.as_ref(), notifier) {
                _ if pr.from_fork(&snapshot.repo) => "fork: session lookup skipped".into(),
                (None, _) => "session lookup not configured".into(),
                (Some(_), None) => "session lookup unavailable for this pass".into(),
                (Some(to), Some(notifier)) => {
                    match notifier.working_session(&to.project, &pr.head_branch) {
                        Ok(Some(_)) => "active branch session".into(),
                        Ok(None) => "no active branch session".into(),
                        Err(error) => format!("branch-session lookup failed: {error}"),
                    }
                }
            };
            Some(OwnerRow {
                repo: snapshot.repo.clone(),
                number: pr.number,
                title: pr.title.clone(),
                url: pr.url.clone(),
                class: stage.class.slug().to_string(),
                reason: format!("{}; {}; {}", stage.class.slug(), session, stage.reason),
                since: stage.since,
            })
        })
        .collect()
}
