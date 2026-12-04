//! Gitea: the writes of act mode. Queueing schedules a merge "when checks succeed" with the head
//! lineworker decided for (`head_commit_id`), which `gitea-mq` picks up; the plan does this only
//! where `gitea-mq` is a required check, so Gitea cannot merge at once. Gitea 1.2x has no API to
//! rerun an Actions job, so reruns are handed to a person.

use serde_json::{Value, json};

use crate::act::{Write, Writer};
use crate::gitea::Gitea;

/// The requests of a write: path (under `/api/v1`) and body, all `POST`.
pub fn requests(repo: &str, write: &Write) -> Result<Vec<(String, Value)>, String> {
    let r = format!("/repos/{repo}");
    Ok(match write {
        Write::Queue {
            number,
            head,
            method,
        } => vec![(
            format!("{r}/pulls/{number}/merge"),
            json!({"Do": method, "merge_when_checks_succeed": true, "head_commit_id": head}),
        )],
        Write::Rerun { .. } => return Err("Gitea cannot rerun a job through its API".into()),
        // Gitea takes label names as well as ids.
        Write::Label { number, label } => vec![(
            format!("{r}/issues/{number}/labels"),
            json!({ "labels": [label] }),
        )],
        Write::Comment { number, body } => vec![(
            format!("{r}/issues/{number}/comments"),
            json!({ "body": body }),
        )],
    })
}

impl Writer for Gitea {
    fn write(&self, repo: &str, write: &Write) -> Result<(), String> {
        for (path, body) in requests(repo, write)? {
            self.post(&path, &body)?;
        }
        Ok(())
    }

    fn can_rerun(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queueing_schedules_a_merge_at_the_decided_head() {
        let queue = Write::Queue {
            number: 12,
            head: "abc".into(),
            method: "squash".into(),
        };
        assert_eq!(
            requests("acme/shop", &queue).unwrap(),
            vec![(
                "/repos/acme/shop/pulls/12/merge".to_string(),
                json!({"Do": "squash", "merge_when_checks_succeed": true, "head_commit_id": "abc"})
            )]
        );
    }

    #[test]
    fn labels_and_comments_go_to_the_issue_and_reruns_are_refused() {
        let label = Write::Label {
            number: 12,
            label: "lineworker: needs a person".into(),
        };
        assert_eq!(
            requests("acme/shop", &label).unwrap()[0],
            (
                "/repos/acme/shop/issues/12/labels".to_string(),
                json!({"labels": ["lineworker: needs a person"]})
            )
        );
        let comment = Write::Comment {
            number: 12,
            body: "hi".into(),
        };
        assert_eq!(
            requests("acme/shop", &comment).unwrap()[0].0,
            "/repos/acme/shop/issues/12/comments"
        );
        let rerun = Write::Rerun {
            number: 12,
            head: "abc".into(),
            checks: vec![],
        };
        assert!(requests("acme/shop", &rerun).is_err());
    }
}
