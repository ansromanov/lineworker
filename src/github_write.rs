//! GitHub: the writes of act mode. Queueing enables auto-merge through GraphQL with the head
//! lineworker decided for (`expectedHeadOid`), so a newer push is never queued by mistake;
//! a rerun reruns the failed jobs of each workflow run the checks belong to (GitHub refuses a
//! second job rerun while a run is re-running); labels and comments go to the issue of the pull
//! request.

use serde_json::{Value, json};

use crate::act::{Write, Writer};
use crate::github::GitHub;

/// A REST request: method, path, body.
pub type Request = (&'static str, String, Value);

pub fn proposal_request(repo: &str, branch: &str, base: &str, title: &str, body: &str) -> Request {
    (
        "POST",
        format!("/repos/{repo}/pulls"),
        json!({ "head": branch, "base": base, "title": title, "body": body }),
    )
}

/// The REST requests of a label or a comment; a queue goes through GraphQL and a rerun through
/// the workflow runs ([`rerun_requests`]).
pub fn rest_requests(repo: &str, write: &Write) -> Vec<Request> {
    let r = format!("/repos/{repo}");
    match write {
        Write::Queue { .. }
        | Write::Rerun { .. }
        | Write::ResolveThread { .. }
        | Write::Notice { .. }
        | Write::OwnerDigest(_) => vec![],
        Write::Unlabel { number, label } => vec![(
            "DELETE",
            format!(
                "{r}/issues/{number}/labels/{}",
                crate::chappe::encode(label)
            ),
            json!({}),
        )],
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
        // `commit_id` pins the review to the head the model read, and the event is always
        // COMMENT: lineworker never approves and never requests changes.
        Write::Review {
            number,
            head,
            body,
            comments,
        } => vec![(
            "POST",
            format!("{r}/pulls/{number}/reviews"),
            json!({
                "commit_id": head,
                "body": body,
                "event": "COMMENT",
                "comments": comments
                    .iter()
                    .map(|c| json!({"path": c.path, "line": c.line, "side": "RIGHT", "body": c.body}))
                    .collect::<Vec<_>>(),
            }),
        )],
    }
}

/// The answer of a forge writer asked to send a notice, which is the notifier's job.
pub const NOT_A_FORGE_WRITE: &str = "a notice goes through the notifier, not the forge";

/// The workflow runs of jobs (`GET /actions/jobs/{id}` answers), each once, in order.
pub fn run_ids(jobs: &[Value]) -> Vec<u64> {
    let mut ids = Vec::new();
    for id in jobs.iter().filter_map(|j| j["run_id"].as_u64()) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// The requests that rerun the failed jobs of workflow runs.
pub fn rerun_requests(repo: &str, runs: &[u64]) -> Vec<Request> {
    runs.iter()
        .map(|id| {
            (
                "POST",
                format!("/repos/{repo}/actions/runs/{id}/rerun-failed-jobs"),
                json!({}),
            )
        })
        .collect()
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

/// The two GraphQL requests that reply to review thread `thread` with `body` and resolve it.
pub fn resolve_thread_mutations(thread: &str, body: &str) -> [Value; 2] {
    [
        json!({
            "query": "mutation($thread: ID!, $body: String!) { addPullRequestReviewThreadReply(\
                      input: {pullRequestReviewThreadId: $thread, body: $body}) { \
                      clientMutationId } }",
            "variables": {"thread": thread, "body": body},
        }),
        json!({
            "query": "mutation($thread: ID!) { resolveReviewThread(input: {threadId: $thread}) { \
                      clientMutationId } }",
            "variables": {"thread": thread},
        }),
    ]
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
    fn create_proposal(
        &self,
        repo: &str,
        branch: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<(), String> {
        let (method, path, body) = proposal_request(repo, branch, base, title, body);
        self.send(method, &path, &body).map(|_| ())
    }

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
        if let Write::ResolveThread {
            thread_id, body, ..
        } = write
        {
            for mutation in resolve_thread_mutations(thread_id, body) {
                let answer = self.send("POST", &graphql_url(&self.api), &mutation)?;
                if let Some(e) = graphql_errors(&answer) {
                    return Err(format!("resolving a review thread: {e}"));
                }
            }
            return Ok(());
        }
        // Only as an App: a token-based GitHub next to an App one keeps its comments.
        if crate::github_checks::enabled()
            && self.app_slug().is_some()
            && let Some(head) = crate::github_checks::record_head(write)
            && let Write::Comment { body, .. } = write
        {
            let at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64);
            return self.write_record(repo, &head, body, at);
        }
        let requests = match write {
            Write::Rerun { checks, .. } => {
                let jobs = checks
                    .iter()
                    .map(|c| self.get(&format!("/repos/{repo}/actions/jobs/{}", c.log_ref)))
                    .collect::<Result<Vec<_>, _>>()?;
                let runs = run_ids(&jobs);
                if runs.is_empty() {
                    return Err("the jobs to rerun belong to no workflow run".into());
                }
                rerun_requests(repo, &runs)
            }
            Write::Notice { .. } => return Err(NOT_A_FORGE_WRITE.into()),
            _ => rest_requests(repo, write),
        };
        for (method, path, body) in requests {
            self.send(method, &format!("{}{path}", self.api), &body)?;
        }
        Ok(())
    }

    fn can_rerun(&self) -> bool {
        true
    }

    fn default_branch(&self, repo: &str) -> Option<Result<String, String>> {
        Some(self.get(&format!("/repos/{repo}")).and_then(|info| {
            info["default_branch"]
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| "the repository has no default branch".to_string())
        }))
    }

    fn branch_head(&self, repo: &str, branch: &str) -> Option<Result<String, String>> {
        Some(
            self.get(&format!("/repos/{repo}/commits/{branch}"))
                .and_then(|commit| {
                    commit["sha"]
                        .as_str()
                        .map(str::to_string)
                        .ok_or_else(|| "the branch has no readable head commit".to_string())
                }),
        )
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
        Some(crate::workspace::Remote::new(
            format!("{}/{repo}.git", web_of(&self.api)),
            self.token.clone(),
        ))
    }
}

/// The web address of GitHub (where git is served) from its API address:
/// `https://api.github.com` is `https://github.com`, GitHub Enterprise's `https://host/api/v3`
/// is `https://host`.
pub fn web_of(api: &str) -> String {
    let api = api.trim_end_matches('/');
    if let Some(host) = api.strip_prefix("https://api.") {
        return format!("https://{host}");
    }
    api.strip_suffix("/api/v3").unwrap_or(api).to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_red_main_proposal_opens_a_pr_from_the_repair_branch_into_default() {
        let request = super::proposal_request(
            "acme/shop",
            "lineworker/main-red-deadbeef1234",
            "main",
            "fix: repair red default branch at deadbee",
            "Proposed repair for red default branch head `deadbeef`.\n",
        );
        assert_eq!(request.0, "POST");
        assert_eq!(request.1, "/repos/acme/shop/pulls");
        assert_eq!(request.2["head"], "lineworker/main-red-deadbeef1234");
        assert_eq!(request.2["base"], "main");
    }

    #[test]
    fn an_unlabel_deletes_the_label_by_its_encoded_name() {
        let write = Write::Unlabel {
            number: 4,
            label: "needs owner".into(),
        };
        let requests = super::rest_requests("o/r", &write);
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].0, "DELETE");
        assert_eq!(requests[0].1, "/repos/o/r/issues/4/labels/needs%20owner");
    }

    use super::*;

    #[test]
    fn a_review_is_a_comment_event_pinned_to_the_head_with_inline_comments_on_the_right_side() {
        let write = Write::Review {
            number: 7,
            head: "abc".into(),
            body: "text".into(),
            comments: vec![crate::act::InlineComment {
                path: "src/a.rs".into(),
                line: 3,
                body: "bad".into(),
            }],
        };
        let [(method, path, body)] = rest_requests("acme/shop", &write).try_into().unwrap();
        assert_eq!(
            (method, path.as_str()),
            ("POST", "/repos/acme/shop/pulls/7/reviews")
        );
        assert_eq!(
            body,
            json!({"commit_id": "abc", "body": "text", "event": "COMMENT",
                   "comments": [{"path": "src/a.rs", "line": 3, "side": "RIGHT", "body": "bad"}]})
        );
    }

    #[test]
    fn git_is_served_from_the_web_address_with_the_writer_s_token() {
        assert_eq!(web_of("https://api.github.com"), "https://github.com");
        assert_eq!(
            web_of("https://ghe.example.com/api/v3/"),
            "https://ghe.example.com"
        );
        let gh = GitHub::new(None, Some("not-a-secret".into()));
        let remote = gh.git_remote("acme/shop").unwrap();
        assert_eq!(remote.url, "https://github.com/acme/shop.git");
        assert!(!format!("{remote:?}").contains("not-a-secret"));
        assert!(!remote.auth_env().is_empty());
    }

    #[test]
    fn writes_become_the_requests_of_the_rest_api() {
        // Trimmed from `GET /repos/{repo}/actions/jobs/{id}`: two jobs of one run, one of another.
        let jobs = [
            json!({"id": 41, "run_id": 900}),
            json!({"id": 42, "run_id": 900}),
            json!({"id": 43, "run_id": 901}),
        ];
        let paths: Vec<_> = rerun_requests("acme/shop", &run_ids(&jobs))
            .into_iter()
            .map(|(m, p, _)| format!("{m} {p}"))
            .collect();
        assert_eq!(
            paths,
            vec![
                "POST /repos/acme/shop/actions/runs/900/rerun-failed-jobs",
                "POST /repos/acme/shop/actions/runs/901/rerun-failed-jobs"
            ]
        );
        let label = Write::Label {
            number: 7,
            label: "needs-owner".into(),
        };
        assert_eq!(
            rest_requests("acme/shop", &label),
            vec![(
                "POST",
                "/repos/acme/shop/issues/7/labels".to_string(),
                json!({"labels": ["needs-owner"]})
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
    fn resolving_a_thread_replies_to_it_and_then_resolves_it_through_graphql() {
        let [reply, resolve] = resolve_thread_mutations("PRRT_1", "Fixed in abc: x");
        assert!(
            reply["query"]
                .as_str()
                .unwrap()
                .contains("addPullRequestReviewThreadReply")
        );
        assert_eq!(
            reply["variables"],
            json!({"thread": "PRRT_1", "body": "Fixed in abc: x"})
        );
        assert!(
            resolve["query"]
                .as_str()
                .unwrap()
                .contains("resolveReviewThread")
        );
        assert_eq!(resolve["variables"], json!({"thread": "PRRT_1"}));
        // Not a REST write.
        let w = Write::ResolveThread {
            number: 7,
            thread_id: "PRRT_1".into(),
            body: "x".into(),
        };
        assert!(rest_requests("acme/shop", &w).is_empty());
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
