//! [`JobApi`] in a cluster: the Kubernetes REST API at the address Kubernetes gives every pod
//! (`KUBERNETES_SERVICE_HOST`, `KUBERNETES_SERVICE_PORT`), authenticated with the pod's service
//! account token and trusting only the cluster's CA, both from the standard files. The token
//! file is read for each call (Kubernetes rotates it) and is never logged; an error quotes the
//! API's status and message only. Every answer is read with a size limit, every call with a
//! timeout.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::kube::JobApi;

/// Where Kubernetes mounts a pod's service account.
pub const SERVICE_ACCOUNT: &str = "/var/run/secrets/kubernetes.io/serviceaccount";
const TIMEOUT: Duration = Duration::from_secs(30);
/// The most an answer about a Job, a Secret or a list of pods may be.
const MAX_ANSWER: u64 = 4 * 1024 * 1024;
/// How much of the API's message an error keeps.
const MESSAGE_CHARS: usize = 300;

/// The API's address.
pub fn api_url(host: &str, port: &str) -> String {
    if host.contains(':') {
        format!("https://[{host}]:{port}")
    } else {
        format!("https://{host}:{port}")
    }
}

pub fn jobs_path(ns: &str) -> String {
    format!("/apis/batch/v1/namespaces/{ns}/jobs")
}

pub fn job_path(ns: &str, name: &str) -> String {
    format!("{}/{name}", jobs_path(ns))
}

pub fn delete_job_path(ns: &str, name: &str) -> String {
    format!("{}?propagationPolicy=Background", job_path(ns, name))
}

pub fn secrets_path(ns: &str) -> String {
    format!("/api/v1/namespaces/{ns}/secrets")
}

pub fn secret_path(ns: &str, name: &str) -> String {
    format!("{}/{name}", secrets_path(ns))
}

/// `text` for a query: what is not a letter, a digit or `-._~` percent-encoded.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

pub fn pods_path(ns: &str, selector: &str) -> String {
    format!(
        "/api/v1/namespaces/{ns}/pods?labelSelector={}",
        encode(selector)
    )
}

pub fn log_path(ns: &str, pod: &str, container: &str, limit: usize) -> String {
    format!(
        "/api/v1/namespaces/{ns}/pods/{pod}/log?container={}&limitBytes={limit}",
        encode(container)
    )
}

/// The error of a refused call: the status and the API's message, bounded. The message may
/// echo what was sent (an admission webhook that reflects the Secret): every value in `secrets`
/// is blanked out, then every word that may be a secret ([`crate::repair::sensitive`]). Words,
/// not lines, so that a refusal about Secrets stays readable.
pub fn refused(method: &str, path: &str, status: u16, body: &[u8], secrets: &[&str]) -> String {
    let mut message = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v["message"].as_str().map(str::to_string))
        .unwrap_or_default();
    for s in secrets.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        message = message.replace(s, "***");
    }
    let message: String = message
        .split_whitespace()
        .map(|w| {
            if crate::repair::sensitive(w) {
                "***"
            } else {
                w
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MESSAGE_CHARS)
        .collect();
    format!("{method} {path}: HTTP {status} {message}")
        .trim()
        .to_string()
}

/// The error of a refused call whose body carried secret material (a Secret): the status and the
/// API's `reason` and `code`, which are enumerations, and never its message, which may reflect
/// any part of what was sent.
pub fn refused_carrying_secrets(method: &str, path: &str, status: u16, body: &[u8]) -> String {
    let answer = serde_json::from_slice::<Value>(body).unwrap_or(Value::Null);
    let reason = answer["reason"]
        .as_str()
        .filter(|r| !r.is_empty() && r.len() <= 64 && r.chars().all(|c| c.is_ascii_alphanumeric()));
    let code = answer["code"].as_u64().map(|c| c.to_string());
    let fields: Vec<String> = reason.map(str::to_string).into_iter().chain(code).collect();
    if fields.is_empty() {
        format!("{method} {path}: HTTP {status}")
    } else {
        format!("{method} {path}: HTTP {status} ({})", fields.join(", "))
    }
}

/// The `uid` of a created object.
pub fn uid_of(body: &[u8]) -> Result<String, String> {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v["metadata"]["uid"].as_str().map(str::to_string))
        .ok_or_else(|| "the API's answer names no uid".to_string())
}

/// The Kubernetes API of the cluster lineworker runs in.
pub struct InCluster {
    api: String,
    agent: ureq::Agent,
    token_file: PathBuf,
}

impl InCluster {
    /// The client of this pod's cluster; `Err` outside one.
    pub fn from_env() -> Result<InCluster, String> {
        InCluster::from_parts(
            std::env::var("KUBERNETES_SERVICE_HOST").ok(),
            std::env::var("KUBERNETES_SERVICE_PORT").ok(),
            Path::new(SERVICE_ACCOUNT),
        )
    }

    /// The client of the API at `host`:`port` with the service account in `dir`.
    pub fn from_parts(
        host: Option<String>,
        port: Option<String>,
        dir: &Path,
    ) -> Result<InCluster, String> {
        let host = host
            .filter(|h| !h.trim().is_empty())
            .ok_or("KUBERNETES_SERVICE_HOST is not set: lineworker is not in a cluster")?;
        let port = port.unwrap_or_else(|| "443".into());
        let ca_file = dir.join("ca.crt");
        let pem = std::fs::read(&ca_file)
            .map_err(|e| format!("cannot read {}: {e}", ca_file.display()))?;
        let certs: Vec<ureq::tls::Certificate<'static>> = ureq::tls::parse_pem(&pem)
            .filter_map(|item| match item {
                Ok(ureq::tls::PemItem::Certificate(c)) => Some(c),
                _ => None,
            })
            .collect();
        if certs.is_empty() {
            return Err(format!("{} holds no certificate", ca_file.display()));
        }
        let token_file = dir.join("token");
        if !token_file.is_file() {
            return Err(format!("{} is missing", token_file.display()));
        }
        let tls = ureq::tls::TlsConfig::builder()
            .root_certs(ureq::tls::RootCerts::Specific(Arc::new(certs)))
            .build();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            .tls_config(tls)
            .build()
            .into();
        Ok(InCluster {
            api: api_url(host.trim(), port.trim()),
            agent,
            token_file,
        })
    }

    /// `(status, body)` of `method path`, the body read up to `limit` bytes.
    fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        limit: u64,
        token: &str,
    ) -> Result<(u16, Vec<u8>), String> {
        let req = ureq::http::Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.api))
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .header("User-Agent", "lineworker")
            .header("Authorization", format!("Bearer {}", token.trim()))
            .body(body.map(Value::to_string).unwrap_or_default())
            .map_err(|e| format!("{method} {path}: {e}"))?;
        let mut res = self
            .agent
            .run(req)
            .map_err(|e| format!("{method} {path}: {e}"))?;
        let status = res.status().as_u16();
        let bytes = res
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(|e| format!("{method} {path}: the answer cannot be read: {e}"))?;
        Ok((status, bytes))
    }

    /// The body of a call that must answer `ok`.
    fn expect(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        ok: &[u16],
        limit: u64,
    ) -> Result<Vec<u8>, String> {
        let token = std::fs::read_to_string(&self.token_file)
            .map_err(|e| format!("cannot read the service account's token: {e}"))?;
        let (status, bytes) = self.call(method, path, body, limit, &token)?;
        if ok.contains(&status) {
            return Ok(bytes);
        }
        let carries =
            body.is_some_and(|b| b.get("stringData").is_some() || b.get("data").is_some());
        if carries {
            return Err(refused_carrying_secrets(method, path, status, &bytes));
        }
        // Its own token, which every request carries, is blanked out of the message.
        Err(refused(method, path, status, &bytes, &[token.as_str()]))
    }

    fn json(bytes: &[u8], what: &str) -> Result<Value, String> {
        serde_json::from_slice(bytes).map_err(|e| format!("the {what} cannot be read: {e}"))
    }
}

/// The namespace of a manifest.
fn namespace(manifest: &Value) -> Result<&str, String> {
    manifest["metadata"]["namespace"]
        .as_str()
        .ok_or_else(|| "the manifest names no namespace".to_string())
}

impl JobApi for InCluster {
    fn create_job(&self, manifest: &Value) -> Result<String, String> {
        let path = jobs_path(namespace(manifest)?);
        uid_of(&self.expect("POST", &path, Some(manifest), &[201], MAX_ANSWER)?)
    }

    fn create_secret(&self, manifest: &Value) -> Result<(), String> {
        let path = secrets_path(namespace(manifest)?);
        // The answer echoes the Secret: it is not kept.
        self.expect("POST", &path, Some(manifest), &[201], MAX_ANSWER)
            .map(drop)
    }

    fn job(&self, ns: &str, name: &str) -> Result<Value, String> {
        let bytes = self.expect("GET", &job_path(ns, name), None, &[200], MAX_ANSWER)?;
        InCluster::json(&bytes, "Job")
    }

    fn pods(&self, ns: &str, selector: &str) -> Result<Vec<Value>, String> {
        let bytes = self.expect("GET", &pods_path(ns, selector), None, &[200], MAX_ANSWER)?;
        let list = InCluster::json(&bytes, "list of pods")?;
        Ok(list["items"].as_array().cloned().unwrap_or_default())
    }

    fn log(&self, ns: &str, pod: &str, container: &str, limit: usize) -> Result<String, String> {
        let path = log_path(ns, pod, container, limit);
        let bytes = self.expect("GET", &path, None, &[200], limit as u64 + 1)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn delete_job(&self, ns: &str, name: &str) -> Result<(), String> {
        self.expect(
            "DELETE",
            &delete_job_path(ns, name),
            None,
            &[200, 202, 404],
            MAX_ANSWER,
        )
        .map(drop)
    }

    fn delete_secret(&self, ns: &str, name: &str) -> Result<(), String> {
        self.expect(
            "DELETE",
            &secret_path(ns, name),
            None,
            &[200, 202, 404],
            MAX_ANSWER,
        )
        .map(drop)
    }
}

#[cfg(test)]
#[path = "kube_http_test.rs"]
mod tests;
