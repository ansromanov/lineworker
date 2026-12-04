//! GitHub: the writes of act mode. Queueing enables auto-merge through GraphQL with the head
//! lineworker decided for (`expectedHeadOid`), so a newer push is never queued by mistake;
//! reruns go to the Actions job; labels and comments to the issue of the pull request.

use serde_json::{Value, json};

use crate::act::{Write, Writer};
use crate::github::GitHub;

/// A REST request: method, path, body.
pub type Request = (&'static str, String, Value);

/// The REST requests of a write other than [`Write::Queue`], which goes through GraphQL.
pub fn rest_requests(repo: &str, write: &Write) -> Vec<Request> {
    let r = format!("/repos/{repo}");
    match write {
        Write::Queue { .. } => vec![],
        Write::Rerun { checks, .. } => checks
            .iter()
            .map(|c| {
                (
                    "POST",
                    format!("{r}/actions/jobs/{}/rerun", c.log_ref),
                    json!({}),
                )
            })
            .collect(),
        Write::Label { number, label } => vec![(
            "POST",
            format!("{r}/issues/{number}/labels"),
            json!({ "labels": [label] }),
        )],
        Write::Comment { number, body } => vec![(
            "POST",
            format!("{r}/issues/{number}/comments"),
            json!({ "body": body }),
        )],
    }
}

/// The GraphQL request that enables auto-merge of the pull request `node_id` at `head`.
pub fn auto_merge_mutation(node_id: &str, head: &str, method: &str) -> Value {
    json!({
        "query": "mutation($id: ID!, $head: GitObjectID!, $method: PullRequestMergeMethod!) { \
                  enablePullRequestAutoMerge(input: {pullRequestId: $id, expectedHeadOid: $head, \
                  mergeMethod: $method}) { clientMutationId } }",
        "variables": {"id": node_id, "head": head, "method": method.to_uppercase()},
    })
}

/// The GraphQL endpoint next to a REST API: `https://api.github.com/graphql`, or
/// `https://host/api/graphql` for GitHub Enterprise (`https://host/api/v3`).
pub fn graphql_url(api: &str) -> String {
    match api.strip_suffix("/api/v3") {
        Some(host) => format!("{host}/api/graphql"),
        None => format!("{api}/graphql"),
    }
}

/// An answer of GraphQL is an error when it lists errors, even with HTTP 200.
pub fn graphql_errors(answer: &Value) -> Option<String> {
    let errors = answer["errors"].as_array().filter(|e| !e.is_empty())?;
    Some(
        errors
            .iter()
            .filter_map(|e| e["message"].as_str())
            .collect::<Vec<_>>()
            .join("; "),
    )
}

impl Writer for GitHub {
    fn write(&self, repo: &str, write: &Write) -> Result<(), String> {
        if let Write::Queue {
            number,
            head,
            method,
        } = write
        {
            let pr = self.get(&format!("/repos/{repo}/pulls/{number}"))?;
            let node_id = pr["node_id"]
                .as_str()
                .ok_or("the pull request has no node id")?;
            let answer = self.send(
                "POST",
                &graphql_url(&self.api),
                &auto_merge_mutation(node_id, head, method),
            )?;
            return match graphql_errors(&answer) {
                Some(e) => Err(format!("enabling auto-merge: {e}")),
                None => Ok(()),
            };
        }
        for (method, path, body) in rest_requests(repo, write) {
            self.send(method, &format!("{}{path}", self.api), &body)?;
        }
        Ok(())
    }

    fn can_rerun(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::act::Rerun;

    #[test]
    fn writes_become_the_requests_of_the_rest_api() {
        let rerun = Write::Rerun {
            number: 7,
            head: "abc".into(),
            checks: vec![
                Rerun {
                    name: "test".into(),
                    log_ref: "41".into(),
                },
                Rerun {
                    name: "build".into(),
                    log_ref: "42".into(),
                },
            ],
        };
        let paths: Vec<_> = rest_requests("acme/shop", &rerun)
            .into_iter()
            .map(|(m, p, _)| format!("{m} {p}"))
            .collect();
        assert_eq!(
            paths,
            vec![
                "POST /repos/acme/shop/actions/jobs/41/rerun",
                "POST /repos/acme/shop/actions/jobs/42/rerun"
            ]
        );
        let label = Write::Label {
            number: 7,
            label: "lineworker: needs a person".into(),
        };
        assert_eq!(
            rest_requests("acme/shop", &label),
            vec![(
                "POST",
                "/repos/acme/shop/issues/7/labels".to_string(),
                json!({"labels": ["lineworker: needs a person"]})
            )]
        );
        let comment = Write::Comment {
            number: 7,
            body: "hi".into(),
        };
        assert_eq!(
            rest_requests("acme/shop", &comment)[0].2,
            json!({"body": "hi"})
        );
    }

    #[test]
    fn queueing_enables_auto_merge_at_the_decided_head() {
        let m = auto_merge_mutation("PR_kw1", "abc", "squash");
        assert!(m["query"].as_str().unwrap().contains("expectedHeadOid"));
        assert_eq!(
            m["variables"],
            json!({"id": "PR_kw1", "head": "abc", "method": "SQUASH"})
        );
        assert_eq!(
            graphql_url("https://api.github.com"),
            "https://api.github.com/graphql"
        );
        assert_eq!(
            graphql_url("https://git.example.com/api/v3"),
            "https://git.example.com/api/graphql"
        );
        // Recorded answer for a pull request that is ready to merge.
        let refused = json!({"data": {"enablePullRequestAutoMerge": null},
            "errors": [{"type": "UNPROCESSABLE", "message": "Pull request is in clean status"}]});
        assert_eq!(
            graphql_errors(&refused).as_deref(),
            Some("Pull request is in clean status")
        );
        assert_eq!(
            graphql_errors(
                &json!({"data": {"enablePullRequestAutoMerge": {"clientMutationId": null}}})
            ),
            None
        );
    }
}
