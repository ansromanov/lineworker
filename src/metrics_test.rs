use super::*;
use std::collections::BTreeMap;

#[test]
fn counters_and_gauges_render_in_the_text_format_sorted() {
    let mut r = Registry::new();
    r.add("lineworker_b_total", "B.", &[("forge", "github")], 1.0);
    r.add("lineworker_b_total", "B.", &[("forge", "github")], 2.0);
    r.add("lineworker_b_total", "B.", &[("forge", "gitea")], 1.0);
    r.set("lineworker_a", "A.", &[], 7.0);
    assert_eq!(
        r.render(),
        "# HELP lineworker_a A.\n# TYPE lineworker_a gauge\nlineworker_a 7\n\
         # HELP lineworker_b_total B.\n# TYPE lineworker_b_total counter\n\
         lineworker_b_total{forge=\"gitea\"} 1\nlineworker_b_total{forge=\"github\"} 3\n"
    );
}

#[test]
fn a_gauge_is_replaced_and_label_order_does_not_matter() {
    let mut r = Registry::new();
    r.set("lineworker_g", "G.", &[("a", "1"), ("b", "2")], 1.0);
    r.set("lineworker_g", "G.", &[("b", "2"), ("a", "1")], 5.0);
    assert!(r.render().contains("lineworker_g{a=\"1\",b=\"2\"} 5\n"));
    assert_eq!(r.render().matches("lineworker_g{").count(), 1);
}

#[test]
fn label_values_are_escaped() {
    let mut r = Registry::new();
    r.add("lineworker_e_total", "E.", &[("repo", "a\"b\\c\nd")], 1.0);
    assert!(r.render().contains("{repo=\"a\\\"b\\\\c\\nd\"} 1\n"));
}

#[test]
fn a_request_is_conditional_when_an_etag_was_sent() {
    assert_eq!(Conditional::of(false, 200), Conditional::None);
    assert_eq!(Conditional::of(true, 304), Conditional::Hit);
    assert_eq!(Conditional::of(true, 200), Conditional::Miss);
    assert_eq!(Conditional::of(true, 404), Conditional::Miss);
}

#[test]
fn the_summary_counts_hits_of_conditional_reads_and_all_requests() {
    let mut r = Registry::new();
    let add = |r: &mut Registry, forge: &str, status: &str, c: &str, n: f64| {
        r.add(
            FORGE_REQUESTS,
            "R.",
            &[("forge", forge), ("status", status), ("conditional", c)],
            n,
        );
    };
    add(&mut r, "github", "304", "hit", 8.0);
    add(&mut r, "github", "200", "miss", 2.0);
    add(&mut r, "github", "200", "none", 5.0);
    add(&mut r, "gitea", "200", "none", 1.0);
    assert_eq!(
        summary(&r, true),
        "cache: 8 of 10 conditional reads were 304; requests used: 16"
    );
    assert_eq!(summary(&r, false), "cache: off; requests used: 16");
    assert_eq!(
        summary(&Registry::new(), true),
        "cache: 0 of 0 conditional reads were 304; requests used: 0"
    );
}

#[test]
#[should_panic(expected = "two kinds of metric")]
fn a_name_cannot_be_two_kinds_of_metric() {
    let mut r = Registry::new();
    r.add("lineworker_k", "K.", &[], 1.0);
    r.set("lineworker_k", "K.", &[], 1.0);
}

#[test]
fn every_answer_and_every_failure_is_counted_by_the_read_path() {
    // A rate-limited answer that is waited out and the one after it are two requests.
    let calls = std::cell::Cell::new(0);
    let res = crate::retry::get("testforge", true, "/x", || {
        calls.set(calls.get() + 1);
        let status = if calls.get() == 1 { 429 } else { 304 };
        Ok(ureq::http::Response::builder()
            .status(status)
            .header("retry-after", "0")
            .body(())
            .unwrap())
    })
    .unwrap();
    assert_eq!(res.status(), 304);
    let seen = |s: &str| global().sum(FORGE_REQUESTS, &[("forge", "testforge"), ("status", s)]);
    assert_eq!((seen("429"), seen("304")), (1.0, 1.0));
    failed_request("testforge");
    assert_eq!(seen("error"), 1.0);
}

#[test]
fn a_pass_publishes_every_class_of_the_repositories_it_read_and_nothing_else() {
    let mut staging = Staging::new();
    let mut r = Registry::new();
    let mut counts = BTreeMap::new();
    counts.insert("red", 2);
    staging.stage("a/one", &counts);
    staging.stage("a/two", &BTreeMap::new());
    staging.publish(&mut r);
    let text = r.render();
    assert!(text.contains("lineworker_pull_requests{class=\"red\",repo=\"a/one\"} 2\n"));
    assert!(text.contains("lineworker_pull_requests{class=\"healthy\",repo=\"a/one\"} 0\n"));
    assert_eq!(text.matches("repo=\"a/one\"").count(), CLASSES.len());
    assert_eq!(text.matches("repo=\"a/two\"").count(), CLASSES.len());
    // The next pass reads only a/two (a/one failed or was removed): a/one has no series left.
    staging.stage("a/two", &counts);
    staging.publish(&mut r);
    let text = r.render();
    assert!(!text.contains("a/one"), "{text}");
    assert!(text.contains("lineworker_pull_requests{class=\"red\",repo=\"a/two\"} 2\n"));
}

#[test]
fn a_counted_notifier_counts_its_outcomes() {
    use crate::notify::{Counted, Notice, Notifier, Reason, Sent, To};
    struct Fake(Result<Sent, String>);
    impl Notifier for Fake {
        fn working_session(&self, _: &str, _: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn notice(&self, _: &Notice) -> Result<Sent, String> {
            self.0.clone()
        }
    }
    let notice = Notice {
        project: "p".into(),
        to: To::Branch("b".into()),
        pull: "a/b#1".into(),
        head: "h".into(),
        reason: Reason::NotMerging,
        what: "w".into(),
        why: "y".into(),
        link: None,
    };
    let count = |outcome: &str| {
        global().sum(
            "lineworker_notifications_total",
            &[("notifier", "metricstest"), ("outcome", outcome)],
        )
    };
    let ok = Fake(Ok(Sent::Session));
    let bad = Fake(Err("down".into()));
    Counted {
        inner: &ok,
        name: "metricstest",
    }
    .notice(&notice)
    .unwrap();
    assert!(
        Counted {
            inner: &bad,
            name: "metricstest"
        }
        .notice(&notice)
        .is_err()
    );
    assert_eq!((count("session"), count("failed")), (1.0, 1.0));
}
#[test]
fn a_histogram_renders_cumulative_buckets_sum_and_count() {
    static BUCKETS: [f64; 3] = [1.0, 5.0, 10.0];
    let mut r = Registry::new();
    for v in [0.5, 3.0, 3.0, 20.0] {
        r.observe("lineworker_t_seconds", "T.", &BUCKETS, &[], v);
    }
    assert_eq!(
        r.render(),
        "# HELP lineworker_t_seconds T.\n# TYPE lineworker_t_seconds histogram\n\
         lineworker_t_seconds_bucket{le=\"1\"} 1\nlineworker_t_seconds_bucket{le=\"5\"} 3\n\
         lineworker_t_seconds_bucket{le=\"10\"} 3\nlineworker_t_seconds_bucket{le=\"+Inf\"} 4\n\
         lineworker_t_seconds_sum 26.5\nlineworker_t_seconds_count 4\n"
    );
}

#[test]
fn a_finished_pass_moves_the_success_timestamp_only_when_it_is_ok() {
    pass_finished(false, 3.0, 2, 1000);
    let text = render();
    assert!(text.contains("lineworker_passes_total{outcome=\"failed\"}"));
    assert!(text.contains("lineworker_pass_duration_seconds_count"));
    let before = global().sum("lineworker_last_pass_success_timestamp_seconds", &[]);
    pass_finished(false, 1.0, 1, before as i64 + 500);
    assert_eq!(
        global().sum("lineworker_last_pass_success_timestamp_seconds", &[]),
        before
    );
    pass_finished(true, 1.0, 0, 2_000_000_000);
    assert_eq!(
        global().sum("lineworker_last_pass_success_timestamp_seconds", &[]),
        2_000_000_000.0
    );
}

#[test]
fn an_endpoint_is_a_template_without_owners_repositories_numbers_or_commits() {
    for (method, path, want) in [
        (
            "GET",
            "/repos/acme/shop/branch_protections/main",
            "GET /repos/{r}/branch_protections/{branch}",
        ),
        (
            "GET",
            "/repos/acme/shop/branch_protections/feat/x",
            "GET /repos/{r}/branch_protections/{branch}",
        ),
        (
            "GET",
            "/repos/acme/shop/rules/branches/main",
            "GET /repos/{r}/rules/branches/{branch}",
        ),
        ("GET", "/repos/acme/shop", "GET /repos/{r}"),
        (
            "GET",
            "/repos/acme/shop/commits/0123456789abcdef0123456789abcdef01234567/status",
            "GET /repos/{r}/commits/{sha}/status",
        ),
        (
            "GET",
            "/repos/acme/shop/commits?sha=main&limit=30",
            "GET /repos/{r}/commits",
        ),
        (
            "GET",
            "/repos/acme/shop/git/commits/abc1234",
            "GET /repos/{r}/git/commits/{sha}",
        ),
        (
            "GET",
            "/repos/acme/shop/issues/12/comments?&limit=50&page=2",
            "GET /repos/{r}/issues/{n}/comments",
        ),
        (
            "POST",
            "/repos/acme/shop/pulls/12/merge",
            "POST /repos/{r}/pulls/{n}/merge",
        ),
        (
            "GET",
            "/repos/acme/shop/actions/jobs/99/logs",
            "GET /repos/{r}/actions/jobs/{n}/logs",
        ),
        (
            "POST",
            "https://api.github.com/repos/acme/shop/issues/7/labels",
            "POST /repos/{r}/issues/{n}/labels",
        ),
        (
            "POST",
            "https://ghe.example/api/v3/repos/acme/shop/issues/7/labels",
            "POST /repos/{r}/issues/{n}/labels",
        ),
        ("POST", "https://api.github.com/graphql", "POST /graphql"),
        ("GET", "/user", "GET /user"),
        (
            "GET",
            "/users/Acme.Org/repos?type=owner",
            "GET /users/{owner}/repos",
        ),
        (
            "GET",
            "/orgs/acme/repos?type=all",
            "GET /orgs/{owner}/repos",
        ),
        (
            "POST",
            "/app/installations/123/access_tokens",
            "POST /app/installations/{n}/access_tokens",
        ),
        // A segment that is not a plain word never becomes part of the label.
        ("GET", "/weird/Some.Thing/x", "GET /weird/{x}/x"),
    ] {
        assert_eq!(endpoint(method, path), want, "{path}");
    }
}

#[test]
fn only_forbidden_and_not_found_answers_are_counted_by_endpoint() {
    let seen = |s: &str| {
        global().sum(
            FORGE_REFUSED,
            &[
                ("forge", "endpoint-test"),
                ("status", s),
                ("endpoint", "GET /repos/{r}/branch_protections/{branch}"),
            ],
        )
    };
    let path = "/repos/acme/shop/branch_protections/main";
    for status in [200, 304, 403, 403, 404, 500] {
        refused("endpoint-test", "GET", path, status);
    }
    assert_eq!(
        (seen("403"), seen("404"), seen("200"), seen("500")),
        (2.0, 1.0, 0.0, 0.0)
    );
}
