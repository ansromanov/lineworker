use super::*;

fn api() -> Api {
    Api {
        requests: vec![("github".into(), "304".into(), "hit".into(), 19.0)],
        limits: vec![("github".into(), "acme".into(), 4775.0)],
        refused: vec![],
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
            refused: vec![],
        },
        "serve",
        100,
    );
    for title in [
        "Needs attention now",
        "Problems",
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
    s.repo_read("acme/<b>x</b>", &classes(&[("red", 1)]), vec![], vec![], 10);
    s.repo_failed("acme/\"y\"", "<img src=x onerror=alert(1)>", 10);
    s.action(ActionRecord {
        at: 10,
        repo: "acme/<b>x</b>".into(),
        number: 7,
        url: "javascript:alert(1)".into(),
        what: "comment <script>".into(),
        outcome: "would".into(),
        ..ActionRecord::default()
    });
    s.action(ActionRecord {
        at: 11,
        repo: "acme/ok".into(),
        number: 8,
        url: "https://github.com/acme/ok/pull/8?a=1&b=\"2\"".into(),
        what: "queue".into(),
        outcome: "did".into(),
        ..ActionRecord::default()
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
        vec![],
        vec![],
        10,
    );
    s.repo_read("acme/idle", &classes(&[]), vec![], vec![], 10);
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
            ..ActionRecord::default()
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
    s.repo_read("acme/old", &classes(&[]), vec![], vec![], 10);
    s.repo_read("acme/kept", &classes(&[]), vec![], vec![], 100);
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
        ..ActionRecord::default()
    });
    let html = render(&s, &api(), "serve", 5);
    assert!(html.contains(&format!("{}…", "x".repeat(200))) && !html.contains(&"x".repeat(201)));
}

#[test]
fn a_failed_repository_loses_its_old_counts_and_long_errors_are_cut() {
    let mut s = Stats::new();
    s.repo_read("acme/a", &classes(&[("red", 2)]), vec![], vec![], 10);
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

fn pull_row(number: u64, title: &str, class: &str, since: Time) -> PullRow {
    PullRow {
        number,
        title: title.into(),
        url: format!("https://forge.example/acme/shop/pulls/{number}"),
        class: class.into(),
        since: Some(since),
    }
}

/// The whole page with sample data, as the owner opens it.
#[test]
fn the_page_puts_what_is_stuck_and_each_problem_once_above_the_passes() {
    const H: Time = 3600;
    let mut s = Stats::new();
    s.repo_read(
        "acme/shop",
        &classes(&[("red", 1), ("conflict", 1), ("healthy", 3)]),
        vec![
            pull_row(12, "fix: <script>alert(1)</script> the cart", "red", 10 * H),
            pull_row(9, "feat: old conflict", "conflict", 2 * H),
        ],
        vec![],
        12 * H,
    );
    s.action(ActionRecord {
        at: 11 * H,
        repo: "acme/shop".into(),
        number: 12,
        url: "https://forge.example/acme/shop/pulls/12".into(),
        what: "tell its author's session s-1".into(),
        outcome: "failed".into(),
        to: Some("session s-1".into()),
        reason: Some("chappe: POST /v1/messages: HTTP 422 <too long>".into()),
    });
    s.action(ActionRecord {
        at: 11 * H,
        repo: "acme/shop".into(),
        number: 9,
        url: "https://forge.example/acme/shop/pulls/9".into(),
        what: "comment".into(),
        outcome: "did".into(),
        to: Some("owner: nobody on the branch".into()),
        reason: None,
    });
    for i in 0..58 {
        let mut errors = vec!["acme/gone: GET /repos/acme/gone: HTTP 404 Not Found".to_string()];
        if i == 57 {
            errors.push("acme/shop: 1 write(s) or notice(s) failed".into());
        }
        s.pass(PassRecord {
            at: 5 * H + i * 300,
            seconds: 3.0,
            repositories: 4,
            failed: errors.len(),
            errors,
        });
    }
    let api = Api {
        requests: vec![("gitea".into(), "403".into(), "none".into(), 1672.0)],
        limits: vec![],
        refused: vec![(
            "gitea".into(),
            "403".into(),
            "GET /repos/{r}/branch_protections/{branch}".into(),
            1672.0,
        )],
    };
    let html = render(&s, &api, "serve", 12 * H);

    // The order: what is stuck, the problems, then the passes.
    let at = |t: &str| html.find(t).unwrap_or_else(|| panic!("{t} missing"));
    assert!(at("Needs attention now") < at("Problems"));
    assert!(at("Problems") < at("Recent passes"));
    assert!(at("API requests") < at("Forbidden and not found"));

    // The oldest stuck pull request first, with its age, last action, reason and addressee.
    assert!(at("#9</a>") < at("#12</a>"));
    assert!(html.contains("10 h"), "the conflict is 10 h old");
    assert!(html.contains("owner: nobody on the branch"));
    assert!(html.contains("session s-1"));
    assert!(html.contains("HTTP 422 &lt;too long&gt;"));
    assert!(html.contains("fix: &lt;script&gt;alert(1)&lt;/script&gt; the cart"));
    assert!(!html.contains("<script>"));

    // The 404 once, with its count of passes, not 58 times.
    assert_eq!(
        html.matches("acme/gone: GET /repos/acme/gone: HTTP 404 Not Found")
            .count(),
        2
    );
    assert!(html.contains(">58<"), "seen in 58 passes");
    // The passes table shows the 404 only where it was new (the oldest pass kept) and the
    // failed writes of the last pass.
    assert!(html.contains("acme/shop: 1 write(s) or notice(s) failed"));

    // The forbidden requests by endpoint.
    assert!(html.contains("GET /repos/{r}/branch_protections/{branch}"));
}

#[test]
fn the_repairs_section_lists_the_attempts_and_the_totals_against_the_daily_limit() {
    let mut s = Stats::new();
    let r = |at: Time, outcome: &str| crate::repair_log::RepairRecord {
        at,
        repo: "acme/shop".into(),
        number: 7,
        url: "https://forge.example.com/acme/shop/pull/7".into(),
        case: "red".into(),
        model: "claude-haiku-5-5".into(),
        outcome: outcome.into(),
        seconds: 240,
        usage: crate::model_usage::Usage {
            input: 1500,
            ..Default::default()
        },
        cost_usd: Some(0.125),
        ..Default::default()
    };
    // Logged before this process, then one of this process; the store is read once.
    s.repair(r(1000, "check_failed"));
    assert!(!s.repairs_loaded());
    s.load_repairs(vec![r(900, "pushed")]);
    s.load_repairs(vec![r(900, "pushed")]);
    s.set_repair_limit(Some(20));
    assert_eq!(
        s.repairs().iter().map(|x| x.at).collect::<Vec<_>>(),
        [900, 1000]
    );
    let html = render(&s, &api(), "serve", 1100);
    assert!(html.contains("Repairs with a model"));
    assert!(html.contains("href=\"https://forge.example.com/acme/shop/pull/7\""));
    assert!(html.contains("check_failed") && html.contains("$0.1250"));
    assert!(
        html.contains(
            "Last 24 hours: 2 attempts (2 started the model, of 20), 1 pushed, 3000 tokens, $0.2500"
        ),
        "{html}"
    );
}
