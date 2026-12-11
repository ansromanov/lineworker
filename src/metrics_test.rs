use super::*;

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
