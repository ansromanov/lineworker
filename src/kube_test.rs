use serde_json::json;

use super::*;

#[test]
fn the_read_token_s_secret_is_owned_by_the_live_job() {
    let s = secret_manifest("repairs", "lw-repair-a-1-b", "uid-123", "ghs_token");
    assert_eq!(s["metadata"]["name"], "lw-repair-a-1-b-fetch");
    assert_eq!(s["metadata"]["namespace"], "repairs");
    let owner = &s["metadata"]["ownerReferences"][0];
    assert_eq!(owner["kind"], "Job");
    assert_eq!(owner["apiVersion"], "batch/v1");
    assert_eq!(owner["name"], "lw-repair-a-1-b");
    assert_eq!(owner["uid"], "uid-123");
    assert_eq!(s["stringData"]["token"], "ghs_token");
    assert_eq!(
        s["stringData"].as_object().unwrap().len(),
        1,
        "only the token key"
    );
}

#[test]
fn a_job_is_running_until_a_condition_says_it_completed_or_failed() {
    assert_eq!(job_state(&json!({})), JobState::Running);
    assert_eq!(
        job_state(&json!({"status": {"conditions": [
            {"type": "Complete", "status": "False"},
        ]}})),
        JobState::Running
    );
    assert_eq!(
        job_state(&json!({"status": {"conditions": [
            {"type": "SuccessCriteriaMet", "status": "True"},
            {"type": "Complete", "status": "True"},
        ]}})),
        JobState::Complete
    );
    assert_eq!(
        job_state(&json!({"status": {"conditions": [{
            "type": "Failed", "status": "True", "reason": "DeadlineExceeded",
            "message": "Job was active longer than specified deadline",
        }]}})),
        JobState::Failed("DeadlineExceeded\nJob was active longer than specified deadline".into())
    );
}

#[test]
fn a_pod_says_which_stage_failed_and_why_without_secrets() {
    let item = json!({
        "metadata": {
            "name": "lw-repair-a-1-b-xyz",
            "creationTimestamp": "2027-01-01T00:00:00Z",
            "labels": {"batch.kubernetes.io/job-name": "lw-repair-a-1-b"},
        },
        "status": {
            "initContainerStatuses": [
                {"name": "fetch", "state": {"terminated": {"exitCode": 0}}},
                {"name": "commands", "state": {"terminated": {
                    "exitCode": 137, "reason": "OOMKilled",
                    "message": "token ghs_secretsecretsecretsecretsecret",
                }}},
            ],
            "containerStatuses": [
                {"name": "finish", "state": {"waiting": {"reason": "PodInitializing"}}},
            ],
        },
    });
    let p = pod(&item);
    assert_eq!(p.name, "lw-repair-a-1-b-xyz");
    assert_eq!(p.job, "lw-repair-a-1-b");
    assert_eq!(
        p.created,
        crate::time::parse_rfc3339("2027-01-01T00:00:00Z")
    );
    let (stage, why) = p.failure.unwrap();
    assert_eq!(stage, "commands");
    assert!(why.contains("OOMKilled") && why.contains("137"), "{why}");
    assert!(!why.contains("ghs_"), "{why}");
    // A long message is bounded.
    let mut long = item.clone();
    long["status"]["initContainerStatuses"][1]["state"]["terminated"]["message"] =
        json!("x ".repeat(100_000));
    assert!(pod(&long).failure.unwrap().1.len() <= 4096);
    // No failure while it runs.
    assert_eq!(pod(&json!({"metadata": {"name": "p"}})).failure, None);
}

#[test]
fn stale_jobs_are_those_of_old_pods_each_once() {
    let p = |job: &str, created: Option<Time>| Pod {
        name: format!("{job}-pod"),
        job: job.into(),
        created,
        failure: None,
    };
    let pods = [
        p("old", Some(100)),
        p("old", Some(101)),
        p("new", Some(1_000)),
        p("unknown", None),
        p("", Some(1)),
    ];
    assert_eq!(stale(&pods, 500), ["old"]);
}
