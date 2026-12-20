//! The order for a stuck conflict or red pull request, without I/O.

use crate::classify::Class;
use crate::model::{PullRequest, Time};

/// The next recipient or action in the handover sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// Tell the live session registered on the pull request's branch.
    BranchSession,
    /// Leave the pull request alone until its session has had time to respond.
    WaitForSession,
    /// Start the configured model repair.
    ModelRepair,
    /// Add the pull request to the owner's next digest.
    OwnerDigest,
    /// This sequence does not apply to this class.
    NotApplicable,
}

/// Select the next step for the conflict and red handover sequence.
pub fn next_target(
    class: Class,
    live_session: bool,
    time_since_last_notice: Option<Time>,
    repair_attempts: usize,
    session_wait_secs: Time,
    max_repair_attempts: usize,
) -> Target {
    if !matches!(class, Class::Conflict | Class::Red) {
        return Target::NotApplicable;
    }
    if live_session && time_since_last_notice.is_none() {
        return Target::BranchSession;
    }
    if time_since_last_notice.is_some_and(|age| age < session_wait_secs) {
        return Target::WaitForSession;
    }
    if repair_attempts < max_repair_attempts {
        Target::ModelRepair
    } else {
        Target::OwnerDigest
    }
}

/// Select the target from the current pull request's session notice and model repair records.
pub fn target_for(
    pr: &PullRequest,
    class: Class,
    now: Time,
    live_session: bool,
    session_wait_secs: Time,
    max_repair_attempts: usize,
) -> Target {
    let attempts = pr
        .history
        .model_repairs
        .iter()
        .filter(|r| {
            r.from_head == pr.head
                && r.pushed_head.is_none()
                && r.why.as_deref() != Some("usage-limit")
        })
        .count();
    let notice_age = pr
        .history
        .notified_author_at
        .filter(|at| *at >= pr.head_pushed_at)
        .map(|at| now.saturating_sub(at));
    next_target(
        class,
        live_session,
        notice_age,
        attempts,
        session_wait_secs,
        max_repair_attempts,
    )
}

#[cfg(test)]
mod tests {
    use super::{Target, next_target, target_for};
    use crate::classify::Class;
    use crate::model::ModelRepairRecord;

    const WAIT: i64 = 600;
    const MAX_ATTEMPTS: usize = 2;

    fn target(
        class: Class,
        live_session: bool,
        since_notice: Option<i64>,
        attempts: usize,
    ) -> Target {
        next_target(
            class,
            live_session,
            since_notice,
            attempts,
            WAIT,
            MAX_ATTEMPTS,
        )
    }

    #[test]
    fn conflict_and_red_route_a_live_branch_session_first() {
        for class in [Class::Conflict, Class::Red] {
            assert_eq!(target(class, true, None, 0), Target::BranchSession);
            assert_eq!(
                target(class, true, None, MAX_ATTEMPTS),
                Target::BranchSession
            );
        }
    }

    #[test]
    fn a_session_notice_gets_the_configured_window_before_repair() {
        for class in [Class::Conflict, Class::Red] {
            assert_eq!(
                target(class, false, Some(WAIT - 1), 0),
                Target::WaitForSession
            );
            assert_eq!(target(class, false, Some(WAIT), 0), Target::ModelRepair);
        }
    }

    #[test]
    fn failed_model_attempts_end_in_one_owner_digest_target() {
        for class in [Class::Conflict, Class::Red] {
            assert_eq!(
                target(class, false, Some(WAIT), MAX_ATTEMPTS),
                Target::OwnerDigest
            );
            assert_eq!(
                target(class, false, None, MAX_ATTEMPTS),
                Target::OwnerDigest
            );
        }
    }

    #[test]
    fn every_other_class_is_outside_this_sequence() {
        for class in [
            Class::RemovedFromQueue,
            Class::NotQueued,
            Class::UnresolvedThreads,
            Class::NotReviewed,
        ] {
            assert_eq!(target(class, true, None, 0), Target::NotApplicable);
        }
    }

    #[test]
    fn a_pushed_repair_does_not_exhaust_the_handover_attempts() {
        let mut pr = crate::model::tests::pull(1_800_000_000);
        pr.history.model_repairs.push(ModelRepairRecord {
            at: pr.head_pushed_at + 2,
            from_head: pr.head.clone(),
            pushed_head: Some("new-head".into()),
            why: None,
            until: None,
        });
        assert_eq!(
            target_for(&pr, Class::Red, pr.head_pushed_at + 10, false, WAIT, 1),
            Target::ModelRepair
        );
    }
}
