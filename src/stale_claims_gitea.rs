//! Gitea's side of [`crate::stale_claims`]: the issues that carry the claim label, the time of
//! a branch's last commit, the pull requests from a branch, and the release (a comment, then
//! the label removed; a label left behind is removed by the next sweep).

use serde_json::{Value, json};

use crate::chappe::encode;
use crate::gitea::Gitea;
use crate::gitea_write::label_id;
use crate::model::Time;
use crate::stale_claims::{ClaimForge, LABEL, LockComment, commit_time};
use crate::time::parse_rfc3339;

/// The comments of an issue as lock comments.
pub fn lock_comments(comments: &[Value]) -> Vec<LockComment> {
    comments
        .iter()
        .filter_map(|c| {
            Some(LockComment {
                body: c["body"].as_str()?.to_string(),
                at: parse_rfc3339(c["created_at"].as_str()?)?,
            })
        })
        .collect()
}

/// A pull request of the list is from `branch` of the repository itself (a fork's branch of
/// the same name is another branch).
pub fn from_branch(pull: &Value, repo: &str, branch: &str) -> bool {
    pull["head"]["ref"].as_str() == Some(branch)
        && pull["head"]["repo"]["full_name"]
            .as_str()
            .is_none_or(|r| r.eq_ignore_ascii_case(repo))
}

/// The path of a branch: its name percent-encoded, slashes kept.
fn branch_path(repo: &str, branch: &str) -> String {
    format!(
        "/repos/{repo}/branches/{}",
        encode(branch).replace("%2F", "/")
    )
}

impl ClaimForge for Gitea {
    fn claimed_issues(&self, repo: &str) -> Result<Vec<(u64, Vec<LockComment>)>, String> {
        let path = format!(
            "/repos/{repo}/issues?state=open&type=issues&labels={}",
            encode(LABEL)
        );
        let mut out = Vec::new();
        for issue in self.get_all(&path)? {
            let Some(number) = issue["number"].as_u64() else {
                continue;
            };
            let comments = self.get_all(&format!("/repos/{repo}/issues/{number}/comments?"))?;
            out.push((number, lock_comments(&comments)));
        }
        Ok(out)
    }

    fn branch_commit_at(&self, repo: &str, branch: &str) -> Result<Option<Time>, String> {
        match self.get(&branch_path(repo, branch)) {
            Ok(b) => Ok(commit_time(&b)),
            Err(e) if e.contains("HTTP 404") => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn has_open_pull(&self, repo: &str, branch: &str) -> Result<bool, String> {
        Ok(self
            .get_all(&format!("/repos/{repo}/pulls?state=open"))?
            .iter()
            .any(|p| from_branch(p, repo, branch)))
    }

    fn post_release(&self, repo: &str, number: u64, body: &str) -> Result<(), String> {
        self.post(
            &format!("/repos/{repo}/issues/{number}/comments"),
            &json!({ "body": body }),
        )
        .map(|_| ())
    }

    fn remove_label(&self, repo: &str, number: u64) -> Result<(), String> {
        let labels = self.get_all(&format!("/repos/{repo}/labels?"))?;
        let Some(id) = label_id(&labels, LABEL) else {
            return Ok(());
        };
        match self.delete(&format!("/repos/{repo}/issues/{number}/labels/{id}")) {
            Err(e) if e.contains("HTTP 404") => Ok(()),
            r => r,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_are_read_with_their_time_and_unreadable_ones_are_left_out() {
        let comments = [
            json!({"body": "x", "created_at": "2026-12-20T20:00:00Z"}),
            json!({"body": "no time"}),
        ];
        let got = lock_comments(&comments);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].at, parse_rfc3339("2026-12-20T20:00:00Z").unwrap());
    }

    #[test]
    fn a_pull_request_counts_only_from_the_branch_of_this_repository() {
        let p = |r: &str, name: &str| json!({"head": {"ref": r, "repo": {"full_name": name}}});
        assert!(from_branch(
            &p("feat/x", "Acme/Shop"),
            "acme/shop",
            "feat/x"
        ));
        assert!(!from_branch(&p("feat/x", "me/shop"), "acme/shop", "feat/x"));
        assert!(!from_branch(
            &p("other", "acme/shop"),
            "acme/shop",
            "feat/x"
        ));
    }

    #[test]
    fn a_branch_path_keeps_the_slashes_and_encodes_the_rest() {
        assert_eq!(
            branch_path("a/b", "feat/x y"),
            "/repos/a/b/branches/feat/x%20y"
        );
    }

    #[test]
    fn the_commit_time_is_the_branch_commit_timestamp() {
        let b = json!({"commit": {"timestamp": "2026-12-20T20:00:00Z"}});
        assert_eq!(commit_time(&b), parse_rfc3339("2026-12-20T20:00:00Z"));
    }

    #[test]
    fn a_404_of_the_real_client_reads_as_http_404() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut s, _) = listener.accept().unwrap();
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf);
                s.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                )
                .unwrap();
            }
        });
        let gitea = Gitea::new(&url, None);
        let del = gitea.delete("/repos/a/b/issues/1/labels/2").unwrap_err();
        let get = gitea.get("/repos/a/b/branches/x").unwrap_err();
        server.join().unwrap();
        assert!(del.contains("HTTP 404"), "{del}");
        assert!(get.contains("HTTP 404"), "{get}");
    }
}
