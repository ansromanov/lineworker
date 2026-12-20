//! Gitea: the writes of act mode. Queueing schedules a merge "when checks succeed" with the head
//! lineworker decided for (`head_commit_id`), which `gitea-mq` picks up; the plan does this only
//! where `gitea-mq` is a required check, so Gitea cannot merge at once, and the head's statuses
//! are read again right before, in case the queue passed it meanwhile. Labels are added by id;
//! a label missing on the repository is created first (Gitea does not create it when adding),
//! and when the token may not create it, that is a problem of the configuration
//! ([`crate::act::CONFIG`]). Gitea 1.2x has no API to rerun an Actions job, so reruns are
//! handed to a person.

use serde_json::{Value, json};

use crate::act::{Write, Writer};
use crate::gitea::{Gitea, checks};
use crate::model::CheckState;

/// The id of the label `name` among a repository's labels.
pub fn label_id(labels: &[Value], name: &str) -> Option<u64> {
    labels
        .iter()
        .find(|l| l["name"].as_str() == Some(name))
        .and_then(|l| l["id"].as_u64())
}

/// The colour and description of a label lineworker creates.
pub const LABEL_COLOR: &str = "#d93f0b";
pub const LABEL_DESCRIPTION: &str = "lineworker handed this pull request to a person";

/// The request that creates the label `name` on `repo`: path (under `/api/v1`) and body, `POST`.
pub fn create_label_request(repo: &str, name: &str) -> (String, Value) {
    (
        format!("/repos/{repo}/labels"),
        json!({"name": name, "color": LABEL_COLOR, "description": LABEL_DESCRIPTION}),
    )
}

/// The id of the label `name` among `labels` (the repository's), created through `post` when
/// the repository has none. A creation the forge refuses as not allowed (HTTP 4xx) is a problem
/// of the configuration; any other error is the forge's.
pub fn label_or_create(
    repo: &str,
    name: &str,
    labels: &[Value],
    post: &dyn Fn(&str, &Value) -> Result<Value, String>,
) -> Result<u64, String> {
    if let Some(id) = label_id(labels, name) {
        return Ok(id);
    }
    let (path, body) = create_label_request(repo, name);
    match post(&path, &body) {
        Ok(created) => created["id"]
            .as_u64()
            .ok_or(format!("the label {name:?} was created without an id")),
        Err(e) if e.contains(" HTTP 4") => Err(crate::act::config_problem(&format!(
            "{repo} has no label {name:?} and the token may not create it ({e})"
        ))),
        Err(e) => Err(e),
    }
}

/// Whether the queue already passed a head (its combined status): scheduling a merge would
/// merge it at once.
pub fn queue_passed(combined: &Value) -> bool {
    checks(combined, &[])
        .iter()
        .any(|c| c.name.starts_with("gitea-mq") && c.state == CheckState::Success)
}

/// The requests of a write: path (under `/api/v1`) and body, all `POST`. A label is given by
/// its id, `label` the id of the write's label.
pub fn requests(
    repo: &str,
    write: &Write,
    label: Option<u64>,
) -> Result<Vec<(String, Value)>, String> {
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
        Write::ResolveThread { .. } => return Err("Gitea has no review threads to resolve".into()),
        Write::Notice { .. } | Write::OwnerDigest(_) | Write::Unlabel { .. } => {
            return Err(crate::github_write::NOT_A_FORGE_WRITE.into());
        }
        Write::Label {
            number,
            label: name,
        } => {
            let id = label.ok_or(format!("the repository has no label {name:?}"))?;
            vec![(
                format!("{r}/issues/{number}/labels"),
                json!({ "labels": [id] }),
            )]
        }
        Write::Comment { number, body } => vec![(
            format!("{r}/issues/{number}/comments"),
            json!({ "body": body }),
        )],
        // No inline review here: one comment holds the inline findings in its text.
        Write::Review {
            number,
            body,
            comments,
            ..
        } => {
            let mut text = body.clone();
            for c in comments {
                text.push_str(&format!("\n- `{}:{}`: {}", c.path, c.line, c.body));
            }
            vec![(
                format!("{r}/issues/{number}/comments"),
                json!({ "body": text }),
            )]
        }
    })
}

impl Writer for Gitea {
    fn write(&self, repo: &str, write: &Write) -> Result<(), String> {
        let label = match write {
            Write::Label { label, .. } => {
                let labels = self.get_all(&format!("/repos/{repo}/labels?"))?;
                Some(label_or_create(repo, label, &labels, &|path, body| {
                    self.post(path, body)
                })?)
            }
            // Nothing to remove when the repository has no such label.
            Write::Unlabel { number, label } => {
                let labels = self.get_all(&format!("/repos/{repo}/labels?"))?;
                return match label_id(&labels, label) {
                    Some(id) => self.delete(&format!("/repos/{repo}/issues/{number}/labels/{id}")),
                    None => Ok(()),
                };
            }
            Write::Queue { head, .. } => {
                let combined = self.get(&format!("/repos/{repo}/commits/{head}/status"))?;
                if queue_passed(&combined) {
                    return Err(
                        "gitea-mq already passed this head: scheduling would merge it".into(),
                    );
                }
                None
            }
            _ => None,
        };
        for (path, body) in requests(repo, write, label)? {
            self.post(&path, &body)?;
        }
        Ok(())
    }

    fn can_rerun(&self) -> bool {
        false
    }

    fn default_branch(&self, repo: &str) -> Option<Result<String, String>> {
        Some(self.get(&format!("/repos/{repo}")).and_then(|info| {
            info["default_branch"]
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| "the repository has no default branch".to_string())
        }))
    }

    fn pull_head(&self, repo: &str, number: u64) -> Option<Result<String, String>> {
        Some(
            self.get(&format!("/repos/{repo}/pulls/{number}"))
                .and_then(|pull| {
                    pull["head"]["sha"]
                        .as_str()
                        .map(str::to_string)
                        .ok_or_else(|| "the pull request has no head commit".to_string())
                }),
        )
    }

    fn git_remote(&self, repo: &str) -> Option<crate::workspace::Remote> {
        let web = self.api.strip_suffix("/api/v1").unwrap_or(&self.api);
        Some(crate::workspace::Remote::new(
            format!("{web}/{repo}.git"),
            self.token.clone(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    #[test]
    fn a_review_is_one_comment_that_holds_the_inline_findings() {
        let write = crate::act::Write::Review {
            number: 4,
            head: "abc".into(),
            body: "<!-- lineworker: review head=abc findings=1 -->\nbody".into(),
            comments: vec![crate::act::InlineComment {
                path: "a.rs".into(),
                line: 3,
                body: "bad".into(),
            }],
        };
        let [(path, body)] = super::requests("o/r", &write, None)
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(path, "/repos/o/r/issues/4/comments");
        let text = body["body"].as_str().unwrap();
        assert!(text.starts_with("<!-- lineworker: review") && text.contains("`a.rs:3`: bad"));
    }

    #[test]
    fn git_is_served_beside_the_api() {
        use crate::act::Writer;
        let gitea = crate::gitea::Gitea::new("https://git.example.com/", None);
        let remote = gitea.git_remote("team/service").unwrap();
        assert_eq!(remote.url, "https://git.example.com/team/service.git");
        assert!(remote.auth_env().is_empty());
    }

    use super::*;

    #[test]
    fn a_notice_is_no_write_of_the_forge() {
        let notice = Write::Notice {
            number: 1,
            notice: crate::notify::Notice {
                project: "shop".into(),
                to: crate::notify::To::Branch("x".into()),
                pull: "acme/shop#1".into(),
                head: "abc".into(),
                reason: crate::notify::Reason::NotMerging,
                what: "w".into(),
                why: "y".into(),
                link: None,
            },
            required: true,
        };
        let error = requests("acme/shop", &notice, None).unwrap_err();
        assert!(error.contains("notifier"), "{error}");
        assert!(crate::github_write::rest_requests("acme/shop", &notice).is_empty());
    }

    #[test]
    fn queueing_schedules_a_merge_at_the_decided_head() {
        let queue = Write::Queue {
            number: 12,
            head: "abc".into(),
            method: "squash".into(),
        };
        assert_eq!(
            requests("acme/shop", &queue, None).unwrap(),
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
            label: "needs-owner".into(),
        };
        // Trimmed from `GET /repos/{repo}/labels`.
        let labels = [
            json!({"id": 3, "name": "bug"}),
            json!({"id": 9, "name": "needs-owner"}),
        ];
        let id = label_id(&labels, "needs-owner");
        assert_eq!(id, Some(9));
        assert_eq!(
            requests("acme/shop", &label, id).unwrap()[0],
            (
                "/repos/acme/shop/issues/12/labels".to_string(),
                json!({"labels": [9]})
            )
        );
        let missing = requests("acme/shop", &label, label_id(&labels, "other")).unwrap_err();
        assert!(missing.contains("no label"), "{missing}");
        let comment = Write::Comment {
            number: 12,
            body: "hi".into(),
        };
        assert_eq!(
            requests("acme/shop", &comment, None).unwrap()[0].0,
            "/repos/acme/shop/issues/12/comments"
        );
        let rerun = Write::Rerun {
            number: 12,
            head: "abc".into(),
            checks: vec![],
        };
        assert!(requests("acme/shop", &rerun, None).is_err());
    }

    #[test]
    fn a_missing_label_is_created_then_added_by_its_id() {
        let name = "needs-owner";
        assert_eq!(
            create_label_request("acme/shop", name),
            (
                "/repos/acme/shop/labels".to_string(),
                json!({"name": name, "color": LABEL_COLOR, "description": LABEL_DESCRIPTION})
            )
        );
        let sent = RefCell::new(vec![]);
        // Trimmed from the answer of `POST /repos/{repo}/labels`.
        let created = |path: &str, body: &Value| {
            sent.borrow_mut().push((path.to_string(), body.clone()));
            Ok(json!({"id": 14, "name": name}))
        };
        let labels = [json!({"id": 3, "name": "bug"})];
        assert_eq!(
            label_or_create("acme/shop", name, &labels, &created),
            Ok(14)
        );
        assert_eq!(
            sent.borrow().as_slice(),
            &[create_label_request("acme/shop", name)]
        );
        // A label the repository has is not created again.
        let present = [json!({"id": 9, "name": name})];
        sent.borrow_mut().clear();
        assert_eq!(
            label_or_create("acme/shop", name, &present, &created),
            Ok(9)
        );
        assert!(sent.borrow().is_empty());
    }

    #[test]
    fn a_label_the_token_may_not_create_is_a_problem_of_the_configuration() {
        let name = "needs-owner";
        let refused = |path: &str, _: &Value| -> Result<Value, String> {
            Err(format!(
                "POST {path}: HTTP 403 token does not have the required scope"
            ))
        };
        let error = label_or_create("acme/shop", name, &[], &refused).unwrap_err();
        assert!(
            error.starts_with(
                "config: acme/shop has no label \"needs-owner\" and the token may \
                 not create it"
            ),
            "{error}"
        );
        assert!(error.contains("HTTP 403"), "{error}");
        // The forge failing is not the configuration: said as it is, each time.
        let down = |path: &str, _: &Value| -> Result<Value, String> {
            Err(format!("POST {path}: HTTP 502"))
        };
        let error = label_or_create("acme/shop", name, &[], &down).unwrap_err();
        assert!(!error.starts_with("config: "), "{error}");
        assert!(error.contains("HTTP 502"), "{error}");
    }

    #[test]
    fn a_head_the_queue_passed_is_not_scheduled() {
        let passed = json!({"statuses": [{"context": "gitea-mq", "status": "success"}]});
        let waiting = json!({"statuses": [{"context": "gitea-mq", "status": "pending"},
            {"context": "CI / check (pull_request)", "status": "success"}]});
        assert!(queue_passed(&passed));
        assert!(!queue_passed(&waiting));
    }
}
