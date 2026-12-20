//! The stateless fact used by both the needs-owner label and dashboard.

use crate::classify::{Class, State, classify};
use crate::decide::Config;
use crate::model::PullRequest;

/// The pass facts for a pull request currently handed to a person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerStage {
    pub class: Class,
    pub since: crate::model::Time,
    pub reason: String,
}

/// Whether the pull request is with a person: stuck in a class it was handed over in at this head.
pub fn owner_stage(pr: &PullRequest, config: &Config) -> Option<OwnerStage> {
    let State::Stuck { class, since } = classify(pr, &config.rules) else {
        return None;
    };
    if !handed_in(pr, class) {
        return None;
    }
    let session = if pr.author_session.is_some() && pr.history.notified_author_at.is_some() {
        "branch session reported for this pass after prior notification"
    } else if pr.author_session.is_some() {
        "branch session reported for this pass"
    } else if pr.history.notified_author_at.is_some() {
        "branch session was previously notified; current status unknown"
    } else {
        "branch-session status not recorded"
    };
    Some(OwnerStage {
        class,
        since,
        reason: format!("{}; {}; {}", class.slug(), session, current_head_repair(pr)),
    })
}

/// Whether lineworker already handed this head to a person while it was in `class`.
pub(crate) fn handed_in(pr: &PullRequest, class: Class) -> bool {
    pr.history
        .handed
        .iter()
        .any(|h| h.head == pr.head && h.class.as_deref().is_none_or(|c| c == class.slug()))
}

fn current_head_repair(pr: &PullRequest) -> String {
    let repair = pr
        .history
        .repairs
        .iter()
        .filter(|r| r.from_head == pr.head)
        .map(|r| {
            (
                r.at,
                r.why.as_ref().map_or_else(
                    || "repair from this head did not resolve it".into(),
                    |why| format!("repair from this head ended: {why}"),
                ),
            )
        })
        .max_by_key(|(at, _)| *at);
    let model = pr
        .history
        .model_repairs
        .iter()
        .filter(|r| r.from_head == pr.head)
        .map(|r| {
            let detail = match &r.why {
                Some(why) => format!("model repair from this head ended: {why}"),
                None if r.pushed_head.is_some() => {
                    "model repair pushed a head, but this head still needs attention".into()
                }
                None => "model repair from this head did not resolve it".into(),
            };
            (r.at, detail)
        })
        .max_by_key(|(at, _)| *at);
    repair
        .into_iter()
        .chain(model)
        .max_by_key(|(at, _)| *at)
        .map(|(_, detail)| detail)
        .unwrap_or_else(|| {
            "no repair failure is recorded for this head; repair may not have been configured or needed"
                .into()
        })
}

#[cfg(test)]
mod tests {
    use super::owner_stage;
    use crate::decide::Config;
    use crate::model::{Handed, Mergeable, ModelRepairRecord, Repair};

    #[test]
    fn owner_reason_uses_current_head_repair_and_session_facts() {
        let mut pr = crate::model::tests::pull(1_800_000_000);
        pr.mergeable = Mergeable::Conflict;
        pr.author_session = Some("dev-1".into());
        pr.history.notified_author_at = Some(1_800_000_100);
        pr.history.handed.push(Handed {
            head: pr.head.clone(),
            class: Some("conflict".into()),
        });
        pr.history.repairs.push(Repair {
            at: 1_800_000_200,
            from_head: pr.head.clone(),
            pushed_head: None,
            why: Some("unfit".into()),
        });

        let reason = owner_stage(&pr, &Config::default()).unwrap().reason;
        assert!(reason.contains("conflict"));
        assert!(reason.contains("branch session reported for this pass"));
        assert!(reason.contains("repair from this head ended: unfit"));
    }

    #[test]
    fn missing_session_lookup_is_reported_as_unknown() {
        let mut pr = crate::model::tests::pull(1_800_000_000);
        pr.mergeable = Mergeable::Conflict;
        pr.history.handed.push(Handed {
            head: pr.head.clone(),
            class: Some("conflict".into()),
        });

        let reason = owner_stage(&pr, &Config::default()).unwrap().reason;
        assert!(reason.contains("branch-session status not recorded"));
        assert!(!reason.contains("no branch session was found"));
    }

    #[test]
    fn owner_reason_uses_latest_current_head_repair_across_both_histories() {
        let mut pr = crate::model::tests::pull(1_800_000_000);
        pr.mergeable = Mergeable::Conflict;
        pr.history.handed.push(Handed {
            head: pr.head.clone(),
            class: Some("conflict".into()),
        });
        pr.history.repairs.push(Repair {
            at: 1_800_000_200,
            from_head: pr.head.clone(),
            pushed_head: None,
            why: Some("older repair".into()),
        });
        pr.history.model_repairs.push(ModelRepairRecord {
            at: 1_800_000_300,
            from_head: pr.head.clone(),
            pushed_head: None,
            why: Some("newer model repair".into()),
            until: None,
        });

        let reason = owner_stage(&pr, &Config::default()).unwrap().reason;
        assert!(reason.contains("model repair from this head ended: newer model repair"));
        assert!(!reason.contains("older repair"));

        pr.history.repairs[0].at = 1_800_000_400;
        let reason = owner_stage(&pr, &Config::default()).unwrap().reason;
        assert!(reason.contains("repair from this head ended: older repair"));
        assert!(!reason.contains("newer model repair"));
    }
}
