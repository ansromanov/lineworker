//! The current owner-stage rows from one repository pass.

use crate::decide::Config;
use crate::forge::Snapshot;
use crate::stats::OwnerRow;

pub(super) fn rows(snapshot: &Snapshot, config: &Config) -> Vec<OwnerRow> {
    snapshot
        .pulls
        .iter()
        .filter_map(|pr| {
            let stage = crate::owner_stage::owner_stage(pr, config)?;
            Some(OwnerRow {
                repo: snapshot.repo.clone(),
                number: pr.number,
                title: pr.title.clone(),
                url: pr.url.clone(),
                class: stage.class.slug().to_string(),
                reason: stage.reason,
                since: stage.since,
            })
        })
        .collect()
}
