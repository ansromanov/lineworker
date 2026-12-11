use super::*;
use crate::act::Write;
use crate::markers::{history, marker};

const T: Time = 1_800_000_000;

fn run(app: &str, summary: &str) -> Value {
    json!({"name": "lineworker", "app": {"slug": app}, "completed_at": "2026-12-11T10:00:00Z",
           "output": {"summary": summary}})
}

#[test]
fn records_are_appended_stamped_and_read_back_as_history() {
    let rerun = format!(
        "{}\n**lineworker** asks for a rerun.",
        marker("rerun", &[("head", "h1")])
    );
    let told = format!(
        "{}\nTold the author.",
        marker("notified", &[("head", "h1")])
    );
    let summary = append(Some(&append(None, &rerun, T)), &told, T + 60);
    let runs = json!({"check_runs": [run("lineworker", &summary)]});
    let found = records(&runs, "lineworker");
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].1, T);
    assert_eq!(found[1].1, T + 60);
    // The history the planner reads is the same as from comments.
    let h = history(found.iter().map(|(b, at)| (b.as_str(), *at)));
    assert_eq!(h.reruns, vec!["h1".to_string()]);
    assert_eq!(h.notified_author_at, Some(T + 60));
}

#[test]
fn only_the_check_runs_of_our_own_app_count() {
    let rerun = marker("rerun", &[("head", "h1")]);
    let mut other = run("someone-else", &rerun);
    let mut wrong_name = run("lineworker", &rerun);
    wrong_name["name"] = json!("ci");
    let ours = run("Lineworker", &rerun);
    assert!(
        records(
            &json!({"check_runs": [other.clone(), wrong_name]}),
            "lineworker"
        )
        .is_empty()
    );
    assert_eq!(
        records(&json!({"check_runs": [other.take(), ours]}), "lineworker").len(),
        1
    );
    assert!(records(&json!({}), "lineworker").is_empty());
}

#[test]
fn a_record_without_a_stamp_takes_the_time_of_the_check_run() {
    let runs = json!({"check_runs": [run("lineworker", &marker("rerun", &[("head", "h")]))]});
    assert_eq!(records(&runs, "lineworker")[0].1, 1_796_983_200);
}

#[test]
fn only_state_records_go_to_the_check_run_and_a_hand_over_stays_a_comment() {
    let comment = |body: String| Write::Comment { number: 7, body };
    let rerun = comment(format!("{}\ntext", marker("rerun", &[("head", "h1")])));
    let told = comment(format!("{}\ntext", marker("notified", &[("head", "h2")])));
    let handed = comment(format!(
        "{}\ntext",
        marker("handed", &[("head", "h1"), ("class", "red")])
    ));
    let plain = comment("hello".into());
    assert_eq!(record_head(&rerun).as_deref(), Some("h1"));
    assert_eq!(record_head(&told).as_deref(), Some("h2"));
    assert_eq!(record_head(&handed), None);
    assert_eq!(record_head(&plain), None);
    assert_eq!(
        record_head(&Write::Label {
            number: 7,
            label: "x".into()
        }),
        None
    );
}

#[test]
fn the_requests_name_the_check_and_the_head() {
    let b = create_body("abc", "s");
    assert_eq!(
        (b["name"].as_str(), b["head_sha"].as_str()),
        (Some("lineworker"), Some("abc"))
    );
    assert_eq!(b["conclusion"], "neutral");
    assert_eq!(update_body("s")["output"]["summary"], "s");
}

#[test]
fn a_pull_request_reads_its_history_from_records_and_comments_together() {
    use crate::github::{PullData, pull_request};
    let detail = json!({"number": 3, "user": {"login": "agent"}, "head": {"sha": "h1", "ref": "x"},
                        "mergeable": true, "mergeable_state": "blocked"});
    let comments = json!([{"user": {"login": "lineworker[bot]"}, "created_at": "2026-12-11T09:00:00Z",
        "body": marker("handed", &[("head", "h0"), ("class", "red")])}]);
    let records = vec![
        (marker("rerun", &[("head", "h1")]), T),
        (marker("notified", &[("head", "h1")]), T + 5),
    ];
    let pr = pull_request(PullData {
        me: Some("lineworker[bot]"),
        review_threads: vec![],
        merge_queue: false,
        detail: &detail,
        head_commit: &json!({"commit": {"committer": {"date": "2026-12-11T08:00:00Z"}}}),
        checks: vec![],
        reviews: &json!([]),
        comments: &comments,
        records: &records,
        base_moved_at: 1,
    });
    assert_eq!(pr.history.reruns, vec!["h1".to_string()]);
    assert_eq!(pr.history.notified_author_at, Some(T + 5));
    assert_eq!(pr.history.handed.len(), 1);
}

#[test]
fn our_own_check_run_is_not_a_check_of_the_change() {
    use crate::github::checks;
    let runs = json!({"check_runs": [
        {"name": "lineworker", "status": "completed", "conclusion": "neutral", "app": {"slug": "lineworker"}},
        {"name": "lineworker", "status": "completed", "conclusion": "failure", "app": {"slug": "github-actions"}},
        {"name": "build", "status": "completed", "conclusion": "success", "app": {"slug": "github-actions"}}]});
    let names: Vec<_> = checks(&runs, &json!({}), &[])
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(names, vec!["lineworker", "build"]);
}

#[test]
fn the_summary_stays_under_the_limit_by_dropping_the_oldest_records() {
    let big = "x".repeat(10_000);
    let mut summary = String::new();
    for i in 0..10 {
        let rec = format!("{}\n{big}", marker("rerun", &[("head", &format!("h{i}"))]));
        summary = append(Some(&summary), &rec, T + i);
    }
    assert!(summary.len() <= 60_000, "{}", summary.len());
    assert!(summary.contains("head=h9") && !summary.contains("head=h0"));
}
