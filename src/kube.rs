//! The Kubernetes API a repair Job needs, behind [`JobApi`]: create a Job and the Secret of its
//! read token, read the Job's state, its pod and the log of its `finish` container, and delete
//! them. Everything here but the trait is pure: the Secret's manifest and reading the answers.
//! `kube_http.rs` is the client lineworker uses in a cluster; tests use a fake.
//!
//! The API calls are confined to one namespace, the repair namespace (see the RBAC example in
//! docs/design.md). Nothing here logs a token: the Secret's body goes only to the API.

use serde_json::{Value, json};

use crate::model::Time;
use crate::time::parse_rfc3339;

/// The label every repair Job and its pod carry (see [`crate::repair_job::manifest`]).
pub const LABEL: &str = "app.kubernetes.io/name=lineworker-repair";
/// The label Kubernetes puts on a Job's pods.
pub const JOB_NAME_LABEL: &str = "batch.kubernetes.io/job-name";
/// How much of a container's termination message or a condition a failure keeps.
const WHY_BYTES: usize = 4096;

/// The calls of a repair Job, all in one namespace.
pub trait JobApi {
    /// Creates the Job of `manifest` (in its namespace); the Job's `uid`.
    fn create_job(&self, manifest: &Value) -> Result<String, String>;
    /// Creates the Secret of `manifest` (in its namespace).
    fn create_secret(&self, manifest: &Value) -> Result<(), String>;
    /// The Job `name` as the API returns it.
    fn job(&self, namespace: &str, name: &str) -> Result<Value, String>;
    /// The pods of `namespace` that match the label selector `selector` (their `items`).
    fn pods(&self, namespace: &str, selector: &str) -> Result<Vec<Value>, String>;
    /// At most `limit` bytes of the log of `container` in `pod`.
    fn log(
        &self,
        namespace: &str,
        pod: &str,
        container: &str,
        limit: usize,
    ) -> Result<String, String>;
    /// Deletes the Job `name` and its pods; one that is gone already is not an error.
    fn delete_job(&self, namespace: &str, name: &str) -> Result<(), String>;
    /// Deletes the Secret `name`; one that is gone already is not an error.
    fn delete_secret(&self, namespace: &str, name: &str) -> Result<(), String>;
}

/// The Secret of an attempt's read token: key `token`, owned by the live Job (`job`, `uid`), so
/// Kubernetes deletes it with the Job if lineworker does not.
pub fn secret_manifest(namespace: &str, job: &str, uid: &str, token: &str) -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "type": "Opaque",
        "metadata": {
            "name": crate::repair_job::fetch_secret_name(job),
            "namespace": namespace,
            "labels": {
                "app.kubernetes.io/name": "lineworker-repair",
                "app.kubernetes.io/managed-by": "lineworker",
            },
            "ownerReferences": [{
                "apiVersion": "batch/v1",
                "kind": "Job",
                "name": job,
                "uid": uid,
                "controller": false,
            }],
        },
        "stringData": {"token": token},
    })
}

/// Where a Job is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobState {
    Running,
    Complete,
    /// Failed, with the reason Kubernetes gives (a deadline, a failed pod).
    Failed(String),
}

/// The state of a Job from the API's answer: a `Complete` or `Failed` condition that is true.
pub fn job_state(job: &Value) -> JobState {
    let empty = vec![];
    let conditions = job["status"]["conditions"].as_array().unwrap_or(&empty);
    for c in conditions {
        if c["status"] != "True" {
            continue;
        }
        match c["type"].as_str() {
            Some("Complete") => return JobState::Complete,
            Some("Failed") => {
                let why = format!(
                    "{}\n{}",
                    c["reason"].as_str().unwrap_or_default(),
                    c["message"].as_str().unwrap_or_default()
                );
                return JobState::Failed(bounded(why.trim()));
            }
            _ => {}
        }
    }
    JobState::Running
}

/// What lineworker reads of a pod.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pod {
    pub name: String,
    /// The Job it belongs to (its label).
    pub job: String,
    pub created: Option<Time>,
    /// The first container that ended in failure, and why: its name and its reason, exit code
    /// and termination message (bounded).
    pub failure: Option<(String, String)>,
}

/// A pod from the API's answer.
pub fn pod(item: &Value) -> Pod {
    let meta = &item["metadata"];
    let empty = vec![];
    let statuses = item["status"]["initContainerStatuses"]
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .chain(
            item["status"]["containerStatuses"]
                .as_array()
                .unwrap_or(&empty),
        );
    let failure = statuses
        .filter_map(|s| {
            let t = &s["state"]["terminated"];
            let code = t["exitCode"].as_i64()?;
            (code != 0).then(|| {
                let why = format!(
                    "{} (exit code {code})\n{}",
                    t["reason"].as_str().unwrap_or("Error"),
                    t["message"].as_str().unwrap_or_default()
                );
                (
                    s["name"].as_str().unwrap_or_default().to_string(),
                    bounded(why.trim()),
                )
            })
        })
        .next();
    Pod {
        name: meta["name"].as_str().unwrap_or_default().to_string(),
        job: meta["labels"][JOB_NAME_LABEL]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        created: meta["creationTimestamp"].as_str().and_then(parse_rfc3339),
        failure,
    }
}

/// The Jobs of `pods` created before `before`: those an earlier run of lineworker left (it
/// stopped between creating a Job and deleting it). Each once.
pub fn stale(pods: &[Pod], before: Time) -> Vec<String> {
    let mut jobs: Vec<String> = pods
        .iter()
        .filter(|p| !p.job.is_empty() && p.created.is_some_and(|t| t < before))
        .map(|p| p.job.clone())
        .collect();
    jobs.sort();
    jobs.dedup();
    jobs
}

/// `text` scrubbed of what may be a secret and cut to its last [`WHY_BYTES`].
fn bounded(text: &str) -> String {
    let text = crate::repair::scrub(text);
    let mut start = text.len().saturating_sub(WHY_BYTES);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_string()
}

#[cfg(test)]
#[path = "kube_test.rs"]
mod tests;
