use super::*;

fn api() -> Api {
    Api {
        requests: vec![("github".into(), "304".into(), "hit".into(), 19.0)],
        limits: vec![("github".into(), "acme".into(), 4775.0)],
    }
}

fn classes(pairs: &[(&'static str, usize)]) -> BTreeMap<&'static str, usize> {
    pairs.iter().copied().collect()
}

#[test]
fn an_empty_page_says_so_in_every_section() {
    let html = render(
        &Stats::new(),
        &Api {
            requests: vec![],
            limits: vec![],
        },
        "serve",
        100,
    );
    for title in [
        "Recent passes",
        "Repositories",
        "Recent actions",
        "API requests",
        "Rate limits",
        "Configuration",
    ] {
        assert!(html.contains(title), "{title}");
    }
    assert!(html.matches("nothing yet").count() >= 5);
    assert!(!html.contains("<script"));
}

#[test]
fn everything_that_came_from_a_forge_is_escaped() {
    let mut s = Stats::new();
    s.repo_read("acme/<b>x</b>", &classes(&[("red", 1)]), 10);
    s.repo_failed("acme/\"y\"", "<img src=x onerror=alert(1)>", 10);
    s.action(ActionRecord {
        at: 10,
        repo: "acme/<b>x</b>".into(),
        number: 7,
        url: "javascript:alert(1)".into(),
        what: "comment <script>".into(),
        outcome: "would".into(),
    });
    s.action(ActionRecord {
        at: 11,
        repo: "acme/ok".into(),
        number: 8,
        url: "https://github.com/acme/ok/pull/8?a=1&b=\"2\"".into(),
        what: "queue".into(),
        outcome: "did".into(),
    });
    let html = render(&s, &api(), "serve", 20);
    assert!(!html.contains("<b>x</b>") && !html.contains("<img") && !html.contains("<script>"));
    assert!(
        !html.contains("javascript:"),
        "a non-http link is not a link"
    );
    assert!(html.contains("&lt;img src=x onerror=alert(1)&gt;"));
    assert!(
        html.contains("href=\"https://github.com/acme/ok/pull/8?a=1&amp;b=&quot;2&quot;\">#8</a>")
    );
}

#[test]
fn a_repository_row_says_what_is_open_and_what_went_wrong() {
    let mut s = Stats::new();
    s.repo_read(
        "acme/a",
        &classes(&[("red", 2), ("healthy", 1), ("conflict", 0)]),
        10,
    );
    s.repo_read("acme/idle", &classes(&[]), 10);
    s.repo_failed("acme/b", "404", 10);
    let html = render(&s, &api(), "run", 20);
    assert!(html.contains("red 2, healthy 1"));
    assert!(!html.contains("conflict 0"));
    assert!(html.contains("no open pull requests"));
    assert!(html.contains("404"));
}

#[test]
fn the_buffers_keep_only_the_most_recent_records() {
    let mut s = Stats::new();
    for i in 0..(MAX_PASSES as i64 + 10) {
        s.pass(PassRecord {
            at: i,
            seconds: 1.0,
            repositories: 1,
            failed: 0,
            errors: vec![],
        });
    }
    for i in 0..(MAX_ACTIONS as u64 + 10) {
        s.action(ActionRecord {
            at: 0,
            repo: "a/b".into(),
            number: i,
            url: String::new(),
            what: "x".into(),
            outcome: "would".into(),
        });
    }
    assert_eq!(s.passes().len(), MAX_PASSES);
    assert_eq!(s.passes().front().unwrap().at, 10);
    assert_eq!(s.actions().len(), MAX_ACTIONS);
    assert_eq!(s.actions().front().unwrap().number, 10);
}

#[test]
fn a_repository_that_left_the_configuration_leaves_the_page_after_a_pass() {
    let mut s = Stats::new();
    s.repo_read("acme/old", &classes(&[]), 10);
    s.repo_read("acme/kept", &classes(&[]), 100);
    s.repo_failed("acme/broken", "boom", 100);
    s.finish_pass(100);
    assert!(s.repo("acme/old").is_none());
    assert!(s.repo("acme/kept").is_some() && s.repo("acme/broken").is_some());
}

#[test]
fn the_configuration_rows_name_secret_files_and_never_read_them() {
    let file: File = toml::from_str(
        r#"
        cache_file = "/var/cache/lineworker/etag.json"
        [github.app]
        app_id = 42
        private_key_file = "/etc/lineworker/key.pem"
        [chappe]
        url = "https://chappe.example.com"
        token_file = "/etc/lineworker/chappe-token"
        [webhook]
        url_file = "/etc/lineworker/hook-url"
        [[repository]]
        name = "acme/a"
        "#,
    )
    .unwrap();
    let text: String = config_rows(&file)
        .iter()
        .map(|(k, v)| format!("{k}={v}\n"))
        .collect();
    for shown in [
        "cache_file=/var/cache/lineworker/etag.json",
        "id 42, key file /etc/lineworker/key.pem",
        "token file /etc/lineworker/chappe-token",
        "URL in file /etc/lineworker/hook-url",
        "repositories=1",
    ] {
        assert!(text.contains(shown), "{shown}\n{text}");
    }
}

#[test]
fn a_pass_with_failures_shows_them() {
    let mut s = Stats::new();
    s.pass(PassRecord {
        at: 0,
        seconds: 2.5,
        repositories: 3,
        failed: 1,
        errors: vec!["acme/x: 404 <nope>".into()],
    });
    let html = render(&s, &api(), "serve", 5);
    assert!(
        html.contains("2.5 s")
            && html.contains("class=\"bad\">1<")
            && html.contains("404 &lt;nope&gt;")
    );
}

#[test]
fn a_long_action_is_cut_on_the_page() {
    let mut s = Stats::new();
    s.action(ActionRecord {
        at: 0,
        repo: "a/b".into(),
        number: 1,
        url: String::new(),
        what: "x".repeat(500),
        outcome: "would".into(),
    });
    let html = render(&s, &api(), "serve", 5);
    assert!(html.contains(&format!("{}…", "x".repeat(200))) && !html.contains(&"x".repeat(201)));
}

#[test]
fn a_failed_repository_loses_its_old_counts_and_long_errors_are_cut() {
    let mut s = Stats::new();
    s.repo_read("acme/a", &classes(&[("red", 2)]), 10);
    s.repo_failed("acme/a", &"e".repeat(1000), 20);
    let r = s.repo("acme/a").unwrap();
    assert!(r.classes.is_empty());
    assert_eq!(r.last_error.as_ref().unwrap().1.chars().count(), 301);
    s.pass(PassRecord {
        at: 0,
        seconds: 1.0,
        repositories: 1,
        failed: 1,
        errors: vec!["x".repeat(1000)],
    });
    assert_eq!(s.passes()[0].errors[0].chars().count(), 301);
}
