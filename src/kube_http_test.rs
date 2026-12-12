use serde_json::json;

use super::*;

#[test]
fn the_api_is_the_cluster_s_service_address() {
    assert_eq!(api_url("10.0.0.1", "443"), "https://10.0.0.1:443");
    assert_eq!(api_url("fd00::1", "6443"), "https://[fd00::1]:6443");
}

#[test]
fn every_path_is_in_the_one_namespace() {
    assert_eq!(jobs_path("r"), "/apis/batch/v1/namespaces/r/jobs");
    assert_eq!(job_path("r", "j"), "/apis/batch/v1/namespaces/r/jobs/j");
    assert_eq!(secrets_path("r"), "/api/v1/namespaces/r/secrets");
    assert_eq!(secret_path("r", "s"), "/api/v1/namespaces/r/secrets/s");
    assert_eq!(
        pods_path("r", "batch.kubernetes.io/job-name=lw-repair-a"),
        "/api/v1/namespaces/r/pods?labelSelector=batch.kubernetes.io%2Fjob-name%3Dlw-repair-a"
    );
    assert_eq!(
        log_path("r", "p", "finish", 100),
        "/api/v1/namespaces/r/pods/p/log?container=finish&limitBytes=100"
    );
    // A deleted Job takes its pods with it.
    assert!(delete_job_path("r", "j").ends_with("/jobs/j?propagationPolicy=Background"));
}

#[test]
fn a_refusal_says_the_status_and_the_api_s_message_bounded() {
    let body = json!({"kind": "Status", "message": "jobs is forbidden: User cannot create"});
    let e = refused(
        "POST",
        "/apis/batch/v1/namespaces/r/jobs",
        403,
        body.to_string().as_bytes(),
        &[],
    );
    assert_eq!(
        e,
        "POST /apis/batch/v1/namespaces/r/jobs: HTTP 403 jobs is forbidden: User cannot create"
    );
    let long = json!({"message": "x".repeat(10_000)});
    assert!(refused("GET", "/p", 500, long.to_string().as_bytes(), &[]).len() < 400);
    // Not JSON: only the status.
    assert_eq!(
        refused("GET", "/p", 502, b"<html>", &[]),
        "GET /p: HTTP 502"
    );
}

#[test]
fn the_job_s_uid_comes_from_the_api_s_answer() {
    assert_eq!(
        uid_of(json!({"metadata": {"uid": "abc"}}).to_string().as_bytes()).unwrap(),
        "abc"
    );
    assert!(uid_of(b"{}").is_err());
}

#[test]
fn outside_a_cluster_there_is_no_client() {
    let e = InCluster::from_parts(None, None, Path::new("/nonexistent/lineworker-sa"))
        .err()
        .unwrap();
    assert!(e.contains("KUBERNETES_SERVICE_HOST"), "{e}");
    let e = InCluster::from_parts(
        Some("10.0.0.1".into()),
        Some("443".into()),
        Path::new("/nonexistent/lineworker-sa"),
    )
    .err()
    .unwrap();
    assert!(e.contains("ca.crt"), "{e}");
}

#[test]
fn a_refusal_that_echoes_a_secret_never_quotes_it() {
    // An admission webhook that reflects the submitted Secret, and the service account's token.
    let token = "ghs_canaryreadtoken0123456789abcdefXYZ";
    let sa = "eyJhbGciOiJSUzI1NiIsImtpZCI6ImNhbmFyeSJ9.sa.token";
    let body = json!({
        "message": format!("admission webhook denied: stringData.token={token} by {sa}; quota"),
    });
    let e = refused("POST", "/p", 400, body.to_string().as_bytes(), &[token, sa]);
    assert!(!e.contains(token) && !e.contains(sa), "{e}");
    assert!(
        e.contains("admission webhook denied") && e.contains("quota"),
        "{e}"
    );
    // A value that looks like a token is dropped even when the client does not know it.
    let other = "ghp_0123456789abcdef0123456789abcdef0123";
    let body = json!({"message": format!("leaked {other} here")});
    let e = refused("POST", "/p", 400, body.to_string().as_bytes(), &[]);
    assert!(!e.contains(other), "{e}");
    // An RBAC refusal on Secrets stays readable.
    let body = json!({"message": "secrets is forbidden: User \"system:serviceaccount:lw:lw\" cannot create resource \"secrets\""});
    let e = refused("POST", "/p", 403, body.to_string().as_bytes(), &[]);
    assert!(
        e.contains("is forbidden") && e.contains("cannot create resource"),
        "{e}"
    );
}
