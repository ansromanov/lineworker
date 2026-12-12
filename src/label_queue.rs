//! A generic merge queue that reacts to a label (`merge_queue = "label"` with `queue_label`),
//! on any forge.
//!
//! Queueing adds the label, and a pull request carrying it counts as queued, whoever added it.
//! lineworker writes a `queued head=SHA` record before it adds the label; a head with that
//! record and without the label is one the queue took the label off (it failed there, or a
//! person removed it), so it counts as removed from the queue and is not labelled again: a
//! queue that drops the label is never fed the same head in a loop. A new push starts over.
//!
//! The forge's own reading of its queue (auto-merge, `gitea-mq` statuses) does not count here:
//! the label is the queue.

use crate::forge::Snapshot;
use crate::model::{PullRequest, Queue, RemovalReason};

/// Where a pull request is with respect to the label queue `label` (compared without case).
pub fn queue_of(pr: &PullRequest, label: &str) -> Queue {
    let queued_at = pr
        .history
        .queued
        .iter()
        .filter(|q| q.head == pr.head)
        .map(|q| q.at)
        .max();
    if pr.labels.iter().any(|l| l.eq_ignore_ascii_case(label)) {
        return Queue::Queued {
            since: queued_at.unwrap_or(pr.head_pushed_at),
        };
    }
    match queued_at {
        // When the label went is not read; the record is the latest the queue had it.
        Some(at) => Queue::Removed {
            at,
            head: pr.head.clone(),
            reason: RemovalReason::Other,
            failure: None,
        },
        None => Queue::NotQueued,
    }
}

/// Reads a snapshot through the label queue `label`: every pull request's place in it, and
/// queueing is always possible, since adding a label cannot merge at once.
pub fn apply(snapshot: &mut Snapshot, label: &str) {
    snapshot.can_queue = true;
    for pr in &mut snapshot.pulls {
        pr.queue = queue_of(pr, label);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::act::Write;
    use crate::decide::Config;
    use crate::forge::Forge;
    use crate::mainline::MainInput;
    use crate::markers::marker;
    use crate::model::tests::pull;
    use crate::model::{QueueRecord, RemovalReason, Time};
    use crate::pass::{Item, plan};

    const T: Time = 1_800_000_000;
    const LATER: Time = T + 7200;

    fn green() -> PullRequest {
        let mut pr = pull(T);
        pr.queue = Queue::NotQueued;
        pr
    }

    fn recorded(mut pr: PullRequest, head: &str, at: Time) -> PullRequest {
        pr.history.queued.push(QueueRecord {
            head: head.into(),
            at,
        });
        pr
    }

    #[test]
    fn a_pull_request_carrying_the_label_is_queued() {
        let mut pr = green();
        pr.labels = vec!["Queue".into()];
        assert_eq!(queue_of(&pr, "queue"), Queue::Queued { since: T });
        let pr = recorded(pr, "h1", T + 300);
        assert_eq!(queue_of(&pr, "queue"), Queue::Queued { since: T + 300 });
    }

    #[test]
    fn a_head_the_queue_took_the_label_off_is_removed_from_it() {
        let pr = recorded(green(), "h1", T + 300);
        assert_eq!(
            queue_of(&pr, "queue"),
            Queue::Removed {
                at: T + 300,
                head: "h1".into(),
                reason: RemovalReason::Other,
                failure: None,
            }
        );
        // Queued again later (the default branch was fixed since): the latest record counts.
        let pr = recorded(pr, "h1", T + 900);
        assert!(matches!(queue_of(&pr, "queue"), Queue::Removed { at, .. } if at == T + 900));
    }

    #[test]
    fn without_the_label_and_a_record_of_this_head_it_is_not_queued() {
        assert_eq!(queue_of(&green(), "queue"), Queue::NotQueued);
        // A record of an older head says nothing about a new push.
        let pr = recorded(green(), "h0", T - 300);
        assert_eq!(queue_of(&pr, "queue"), Queue::NotQueued);
        // The forge's own word does not count: the label is the queue.
        let mut auto = green();
        auto.queue = Queue::Queued { since: T };
        assert_eq!(queue_of(&auto, "queue"), Queue::NotQueued);
    }

    #[test]
    fn the_label_queue_can_always_be_fed() {
        let mut labelled = green();
        labelled.labels = vec!["queue".into()];
        let mut snapshot = snapshot(vec![labelled]);
        apply(&mut snapshot, "queue");
        assert!(snapshot.can_queue);
        assert_eq!(snapshot.pulls[0].queue, Queue::Queued { since: T });
    }

    fn snapshot(pulls: Vec<PullRequest>) -> Snapshot {
        Snapshot {
            repo: "acme/shop".into(),
            default_branch: "main".into(),
            pulls,
            main: MainInput::default(),
            can_queue: false,
            warnings: vec![],
        }
    }

    struct Repo(Snapshot);

    impl Forge for Repo {
        fn snapshot(&self, _repo: &str) -> Result<Snapshot, String> {
            Ok(self.0.clone())
        }
    }

    /// The writes a pass plans for each pull request of the snapshot, with a label queue.
    fn planned(pulls: Vec<PullRequest>) -> Vec<(u64, Vec<Write>)> {
        let config = Config {
            queue_label: Some("queue".into()),
            ..Config::default()
        };
        let forge = Repo(snapshot(pulls));
        plan(&forge, None, "acme/shop", LATER, &config, true)
            .unwrap()
            .items
            .into_iter()
            .filter_map(|i| match i {
                Item::Pull { pr, writes } => Some((pr.number, writes)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_pass_labels_a_green_head_once_and_never_again_after_the_queue_dropped_it() {
        let mut fresh = green();
        fresh.number = 1;
        let mut queued = green();
        queued.number = 2;
        queued.labels = vec!["queue".into()];
        queued = recorded(queued, "h1", T + 300);
        let mut dropped = recorded(green(), "h1", T + 300);
        dropped.number = 3;
        let plans = planned(vec![fresh, queued, dropped]);
        let label = |writes: &[Write]| {
            writes
                .iter()
                .any(|w| matches!(w, Write::Label { label, .. } if label == "queue"))
        };
        // A green head nobody queued: the record, then the label.
        let (number, writes) = &plans[0];
        assert_eq!(*number, 1);
        assert!(label(writes), "{writes:?}");
        assert!(
            matches!(&writes[0], Write::Comment { body, .. }
                if body.starts_with(&marker("queued", &[("head", "h1")]))),
            "{writes:?}"
        );
        // One carrying the label is moving: nothing is planned for it.
        assert!(plans.iter().all(|(n, _)| *n != 2), "{plans:?}");
        // One the queue dropped goes to a person instead of back into the queue.
        let (number, writes) = &plans[1];
        assert_eq!(*number, 3);
        assert!(!label(writes), "{writes:?}");
        assert!(
            writes.iter().any(
                |w| matches!(w, Write::Label { label, .. } if label == "lineworker: needs a person")
            ),
            "{writes:?}"
        );
    }
}
