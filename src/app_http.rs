//! [`AppApi`] over the network: the GitHub REST calls of the app flow.

use std::time::Duration;

use serde_json::Value;

use crate::app::{AppApi, Issued};
use crate::time::parse_rfc3339;

/// The most an answer of the app flow may be.
const MAX_ANSWER: u64 = 1024 * 1024;

/// The app flow against `api` (normally `https://api.github.com`).
pub struct UreqApp {
    api: String,
    agent: ureq::Agent,
}

impl UreqApp {
    pub fn new(api: &str) -> UreqApp {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build()
            .into();
        UreqApp {
            api: api.trim_end_matches('/').to_string(),
            agent,
        }
    }

    /// `(status, JSON)` of `method path`, authenticated with the app's JWT.
    fn call(&self, method: &str, path: &str, jwt: &str) -> Result<(u16, Value), String> {
        self.call_with(method, path, jwt, String::new())
    }

    /// [`UreqApp::call`] with a JSON `body`.
    fn call_with(
        &self,
        method: &str,
        path: &str,
        jwt: &str,
        body: String,
    ) -> Result<(u16, Value), String> {
        let req = ureq::http::Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.api))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .header("User-Agent", "lineworker")
            .header("Authorization", format!("Bearer {jwt}"))
            .header("Content-Type", "application/json")
            .body(body)
            .map_err(|e| format!("{method} {path}: {e}"))?;
        let mut res = self.agent.run(req).map_err(|e| {
            crate::metrics::failed_request("github");
            format!("{method} {path}: {e}")
        })?;
        let status = res.status().as_u16();
        crate::metrics::request("github", status, crate::metrics::Conditional::None);
        crate::metrics::refused("github", method, path, status);
        // No answer of the app flow is near this; a larger one is refused, not read.
        let text = res
            .body_mut()
            .with_config()
            .limit(MAX_ANSWER)
            .read_to_string()
            .map_err(|e| format!("{method} {path}: the answer cannot be read: {e}"))?;
        Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
    }

    fn ok(method: &str, path: &str, status: u16, answer: &Value) -> String {
        let message = answer["message"].as_str().unwrap_or_default();
        format!("{method} {path}: HTTP {status} {message}")
            .trim()
            .to_string()
    }
}

impl AppApi for UreqApp {
    fn slug(&self, jwt: &str) -> Result<String, String> {
        let (status, answer) = self.call("GET", "/app", jwt)?;
        match (status, answer["slug"].as_str()) {
            (200, Some(slug)) => Ok(slug.to_string()),
            _ => Err(Self::ok("GET", "/app", status, &answer)),
        }
    }

    fn installation(&self, jwt: &str, repo: &str) -> Result<Option<u64>, String> {
        let path = format!("/repos/{repo}/installation");
        let (status, answer) = self.call("GET", &path, jwt)?;
        match (status, answer["id"].as_u64()) {
            (200, Some(id)) => Ok(Some(id)),
            (404, _) => Ok(None),
            _ => Err(Self::ok("GET", &path, status, &answer)),
        }
    }

    fn installations(&self, jwt: &str) -> Result<Vec<u64>, String> {
        const PAGE: usize = 100;
        let mut ids = Vec::new();
        for page in 1.. {
            let path = format!("/app/installations?per_page={PAGE}&page={page}");
            let (status, answer) = self.call("GET", &path, jwt)?;
            let Some(items) = answer.as_array().filter(|_| status == 200) else {
                return Err(Self::ok("GET", &path, status, &answer));
            };
            ids.extend(items.iter().filter_map(|i| i["id"].as_u64()));
            if items.len() < PAGE {
                break;
            }
        }
        Ok(ids)
    }

    fn read_token(&self, jwt: &str, installation: u64, name: &str) -> Result<Value, String> {
        let path = format!("/app/installations/{installation}/access_tokens");
        let body = crate::app::read_token_request(name).to_string();
        let (status, answer) = self.call_with("POST", &path, jwt, body)?;
        if status == 201 {
            Ok(answer)
        } else {
            // GitHub's message, never the answer: it may hold a token.
            let message = answer["message"].as_str().unwrap_or_default();
            Err(format!("POST {path}: HTTP {status} {message}")
                .trim()
                .to_string())
        }
    }

    fn access_token(&self, jwt: &str, installation: u64) -> Result<Issued, String> {
        let path = format!("/app/installations/{installation}/access_tokens");
        let (status, answer) = self.call("POST", &path, jwt)?;
        let token = answer["token"].as_str();
        let expires_at = answer["expires_at"].as_str().and_then(parse_rfc3339);
        match (status, token, expires_at) {
            (201, Some(token), Some(expires_at)) => Ok(Issued {
                token: token.to_string(),
                expires_at,
            }),
            _ => Err(Self::ok("POST", &path, status, &Value::Null)),
        }
    }
}

#[cfg(test)]
#[path = "app_http_test.rs"]
mod tests;
