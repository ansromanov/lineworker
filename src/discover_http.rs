//! The lists of repositories of an owner, from GitHub and from Gitea.

use serde_json::Value;

use crate::discover::{Found, Lister};
use crate::gitea::Gitea;
use crate::github::GitHub;

fn found(items: Vec<Value>) -> Vec<Found> {
    items
        .iter()
        .filter_map(|r| {
            Some(Found {
                name: r["full_name"].as_str()?.to_string(),
                archived: r["archived"] == true,
                fork: r["fork"] == true,
                mirror: r["mirror"] == true,
            })
        })
        .collect()
}

/// Whether an error is the forge saying there is no such organization.
fn not_found(e: &str) -> bool {
    e.contains("HTTP 404")
}

impl Lister for GitHub {
    /// An organization's repositories (the private ones too, for a token that sees them), else a
    /// user's.
    fn repositories(&self, owner: &str) -> Result<Vec<Found>, String> {
        match self.get_all(&format!("/orgs/{owner}/repos?type=all")) {
            Ok(items) => Ok(found(items)),
            Err(e) if not_found(&e) => self
                .get_all(&format!("/users/{owner}/repos?type=owner"))
                .map(found),
            Err(e) => Err(e),
        }
    }
}

/// What an installation token sees: `GET /installation/repositories` answers with an object.
pub struct Installations(pub Vec<GitHub>);

impl Lister for Installations {
    fn installed(&self) -> Result<Vec<Found>, String> {
        const PAGE: usize = 100;
        let mut out = Vec::new();
        for api in &self.0 {
            for page in 1.. {
                let answer = api.get(&format!(
                    "/installation/repositories?per_page={PAGE}&page={page}"
                ))?;
                let items = answer["repositories"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let last = items.len() < PAGE;
                out.extend(found(items));
                if last {
                    break;
                }
            }
        }
        Ok(out)
    }

    fn repositories(&self, _owner: &str) -> Result<Vec<Found>, String> {
        Err("an app's repositories are those of its installations".into())
    }
}

impl Lister for Gitea {
    fn repositories(&self, owner: &str) -> Result<Vec<Found>, String> {
        match self.get_all(&format!("/orgs/{owner}/repos?")) {
            Ok(items) => Ok(found(items)),
            Err(e) if not_found(&e) => self.get_all(&format!("/users/{owner}/repos?")).map(found),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_listing_keeps_the_name_and_the_three_flags() {
        let items = vec![
            json!({"full_name": "o/a", "archived": true, "fork": false}),
            json!({"full_name": "o/b", "fork": true, "mirror": true}),
            json!({"no": "name"}),
        ];
        let f = found(items);
        assert_eq!(f.len(), 2);
        assert!(f[0].archived && !f[0].fork && !f[0].mirror);
        assert!(!f[1].archived && f[1].fork && f[1].mirror);
        assert!(not_found("GET /orgs/x/repos: HTTP 404 not found"));
        assert!(!not_found("GET /orgs/x/repos: HTTP 500"));
    }
}
