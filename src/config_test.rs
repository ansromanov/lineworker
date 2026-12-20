use super::*;

#[test]
fn a_github_app_is_read_from_the_github_section() {
    let file = File::parse(
        r#"
        [github.app]
        app_id = 123456
        private_key_file = "/secrets/key.pem"

        [[repository]]
        name = "acme/deploy"
        "#,
    )
    .unwrap();
    let app = file.github.unwrap().app.unwrap();
    assert_eq!(app.app_id, 123456);
    assert_eq!(app.private_key_file, "/secrets/key.pem");
    assert_eq!(File::parse("").unwrap().github, None);
}

#[test]
fn the_account_of_each_forge_is_named_in_its_section() {
    let file =
        File::parse("[github]\naccount = \"bot\"\n[gitea]\naccount = \"lineworker\"\n").unwrap();
    assert_eq!(file.github.unwrap().account.as_deref(), Some("bot"));
    assert_eq!(file.gitea.unwrap().account.as_deref(), Some("lineworker"));
    assert!(File::parse("[gitea]\nacount = \"x\"\n").is_err());
}

#[test]
fn a_misspelt_github_app_key_is_an_error() {
    let e = File::parse("[github.app]\napp_id = 1\nprivate_key = \"x\"\n").unwrap_err();
    assert!(e.contains("private_key"), "{e}");
    assert!(File::parse("[github.app]\napp_id = 1\n").is_err());
}

#[test]
fn a_repository_gets_its_own_direct_push_rules() {
    let file = File::parse(
        r#"
        [[repository]]
        name = "Acme/Deploy"
        direct_push_authors = ["fluxcdbot"]
        direct_push_subjects = ["chore(*): update image to *"]

        [[repository]]
        name = "acme/shop"
        "#,
    )
    .unwrap();
    let deploy = file.for_repository("acme/deploy");
    assert_eq!(deploy.direct_pushes.authors, vec!["fluxcdbot".to_string()]);
    assert_eq!(
        deploy.direct_pushes.subjects,
        vec!["chore(*): update image to *".to_string()]
    );
    assert_eq!(
        file.for_repository("acme/shop").direct_pushes,
        DirectPushRules::default()
    );
    assert_eq!(file.for_repository("other/repo"), Config::default());
    assert!(file.names("acme/deploy") && !file.names("other/repo"));
    assert_eq!(File::parse("").unwrap(), File::default());
}

#[test]
fn act_mode_settings_apply_to_every_repository() {
    let file = File::parse(
        r#"
        label = "needs a human"
        merge_method = "rebase"
        [[repository]]
        name = "acme/shop"
        forge = "gitea"
        merge_method = "merge"
        [[repository]]
        name = "acme/web"
        skip_title_prefixes = ["deploy:"]
        review_bots = ["review-bot"]
        review_marker = "<!-- code-review: done -->"
        "#,
    )
    .unwrap();
    let config = file.for_repository("acme/web");
    assert_eq!(
        (config.label.as_str(), config.merge_method.as_str()),
        ("needs a human", "rebase")
    );
    assert!(
        config
            .rules
            .not_ready_prefixes
            .contains(&"deploy:".to_string())
    );
    assert!(
        config
            .rules
            .not_ready_prefixes
            .contains(&"wip:".to_string())
    );
    assert_eq!(file.for_repository("acme/shop").merge_method, "merge");
    assert_eq!(config.rules.review_bots, vec!["review-bot".to_string()]);
    assert_eq!(
        config.rules.review_marker.as_deref(),
        Some("<!-- code-review: done -->")
    );
    assert_eq!(
        file.for_repository("acme/shop").rules.review_bots,
        Vec::<String>::new()
    );
    assert!(File::parse("[[repository]]\nname = \"a/b\"\nreview_marker = \" \"\n").is_err());
    let forges: Vec<_> = file.repositories.iter().map(|r| file.kind_of(r)).collect();
    assert_eq!(forges, vec![ForgeKind::Gitea, ForgeKind::GitHub]);
    assert_eq!(Config::default().label, "needs-owner");
    assert!(File::parse("merge_method = \"fast\"\n").is_err());
    assert!(File::parse("[[repository]]\nname = \"a/b\"\nmerge_method = \"x\"\n").is_err());
    assert!(File::parse("label = \" \"\n").is_err());
    assert!(File::parse("[[repository]]\nname = \"a/b\"\nforge = \"gitlab\"\n").is_err());
}

#[test]
fn a_misspelt_key_is_an_error_not_a_silent_default() {
    let err =
        File::parse("[[repository]]\nname = \"a/b\"\ndirect_push_author = [\"x\"]\n").unwrap_err();
    assert!(err.contains("direct_push_author"), "{err}");
    assert!(File::parse("[[repository]]\n").is_err());
    let twice = "[[repository]]\nname = \"a/b\"\n[[repository]]\nname = \"A/B \"\n";
    assert!(File::parse(twice).unwrap_err().contains("twice"));
    let blank = "[[repository]]\nname = \"a/b\"\ndirect_push_authors = [\"\"]\n";
    assert!(File::parse(blank).unwrap_err().contains("empty"));
    let negative = "[[repository]]\nname = \"a/b\"\ninfrastructure_fast_failure_secs = -1\n";
    assert!(File::parse(negative).unwrap_err().contains("negative"));
}

#[test]
fn repositories_name_the_forge_server_they_live_on() {
    let file = File::parse(
        r#"
        [[forge]]
        name = "home"
        kind = "gitea"
        url = "https://git.example.com"
        token_file = "/etc/lineworker/home-token"
        account = "lineworker"
        [[forge]]
        name = "work"
        kind = "gitea"
        url = "https://git.work.example"
        [[forge]]
        name = "ghe"
        kind = "github"
        url = "https://ghe.example/api/v3"
        [forge.app]
        app_id = 7
        private_key_file = "/k.pem"

        [[repository]]
        name = "a/b"
        forge = "home"
        [[repository]]
        name = "a/c"
        forge = "work"
        [[repository]]
        name = "a/d"
        forge = "ghe"
        [[repository]]
        name = "a/e"
        [[repository]]
        name = "a/f"
        forge = "gitea"
        "#,
    )
    .unwrap();
    let kinds: Vec<_> = file.repositories.iter().map(|r| file.kind_of(r)).collect();
    use ForgeKind::*;
    assert_eq!(kinds, vec![Gitea, Gitea, GitHub, GitHub, Gitea]);
    let (_, home) = file.resolve("HOME").unwrap();
    assert_eq!(home.unwrap().account.as_deref(), Some("lineworker"));
    // `github` and `gitea` without a section are the environment's.
    assert!(file.resolve("gitea").unwrap().1.is_none());
    assert!(file.resolve("nowhere").is_none());
    // The queue default follows the kind of the named server.
    assert!(!file.for_repository("a/b").queue_enabled);
    assert!(file.for_repository("a/d").queue_enabled);
}

#[test]
fn a_forge_section_is_checked() {
    let repo = "[[repository]]\nname = \"a/b\"\nforge = \"nowhere\"\n";
    assert!(File::parse(repo).unwrap_err().contains("nowhere"));
    let twice =
        "[[forge]]\nname = \"h\"\nkind = \"gitea\"\n[[forge]]\nname = \"H\"\nkind = \"gitea\"\n";
    assert!(File::parse(twice).unwrap_err().contains("twice"));
    let steals = "[[forge]]\nname = \"gitea\"\nkind = \"github\"\n";
    assert!(File::parse(steals).unwrap_err().contains("other kind"));
    let app = "[[forge]]\nname = \"h\"\nkind = \"gitea\"\n[forge.app]\napp_id = 1\nprivate_key_file = \"k\"\n";
    assert!(File::parse(app).unwrap_err().contains("only GitHub"));
    let both = "[[forge]]\nname = \"h\"\nkind = \"github\"\ntoken_file = \"t\"\n[forge.app]\napp_id = 1\nprivate_key_file = \"k\"\n";
    assert!(File::parse(both).unwrap_err().contains("both"));
    let blank = "[[forge]]\nname = \"h\"\nkind = \"gitea\"\nurl = \" \"\n";
    assert!(File::parse(blank).unwrap_err().contains("empty"));
    assert!(File::parse("[[forge]]\nname = \"h\"\nkind = \"gitea\"\ntoken = \"x\"\n").is_err());
    // A named merge queue must fit the kind of the named server.
    let queue = "[[forge]]\nname = \"h\"\nkind = \"gitea\"\n[[repository]]\nname = \"a/b\"\nforge = \"h\"\nmerge_queue = \"forge\"\n";
    assert!(File::parse(queue).unwrap_err().contains("merge_queue"));
}

#[test]
fn the_merge_queue_is_forge_native_on_github_and_none_on_gitea_unless_named() {
    let file = File::parse(
        r#"
        [[repository]]
        name = "a/gh"
        [[repository]]
        name = "a/gh-off"
        merge_queue = "none"
        [[repository]]
        name = "a/gt"
        forge = "gitea"
        [[repository]]
        name = "a/gt-mq"
        forge = "gitea"
        merge_queue = "gitea-mq"
        "#,
    )
    .unwrap();
    let on = |r: &str| file.for_repository(r).queue_enabled;
    assert!(on("a/gh") && !on("a/gh-off") && !on("a/gt") && on("a/gt-mq"));
    // A repository the file does not name keeps the defaults (a scan without a file).
    assert!(Config::default().queue_enabled);
}

#[test]
fn a_queue_of_another_forge_is_an_error() {
    let gh = "[[repository]]\nname = \"a/b\"\nmerge_queue = \"gitea-mq\"\n";
    assert!(File::parse(gh).unwrap_err().contains("merge_queue"));
    let gt = "[[repository]]\nname = \"a/b\"\nforge = \"gitea\"\nmerge_queue = \"forge\"\n";
    assert!(File::parse(gt).unwrap_err().contains("merge_queue"));
    assert!(File::parse("[[repository]]\nname = \"a/b\"\nmerge_queue = \"mystery\"\n").is_err());
}

#[test]
fn no_review_bot_is_assumed_and_one_default_can_be_set_for_all() {
    let none = File::parse("[[repository]]\nname = \"a/b\"\n").unwrap();
    assert!(none.for_repository("a/b").rules.review_bots.is_empty());
    assert!(
        File::parse("review_bots = [\"\"]\n")
            .unwrap_err()
            .contains("review_bots")
    );
    assert!(Config::default().rules.review_bots.is_empty());
    let file = File::parse(
        "review_bots = [\"bot-a\"]\n[[repository]]\nname = \"a/b\"\n[[repository]]\nname = \"a/c\"\nreview_bots = []\n[[repository]]\nname = \"a/d\"\nreview_bots = [\"bot-d\"]\n",
    )
    .unwrap();
    assert_eq!(file.for_repository("a/b").rules.review_bots, vec!["bot-a"]);
    assert!(file.for_repository("a/c").rules.review_bots.is_empty());
    assert_eq!(file.for_repository("a/d").rules.review_bots, vec!["bot-d"]);
}

#[test]
fn a_failing_repository_fails_the_run_by_default() {
    assert_eq!(File::default().fail_on_repository_error, None);
    let file = File::parse("fail_on_repository_error = false\n").unwrap();
    assert_eq!(file.fail_on_repository_error, Some(false));
}

#[test]
fn the_quiet_time_is_a_per_repository_key_defaulting_to_ten_minutes() {
    let file = File::parse(
        "[[repository]]\nname = \"a/b\"\nquiet_secs = 1800\n[[repository]]\nname = \"a/c\"\n",
    )
    .unwrap();
    assert_eq!(file.for_repository("a/b").act_after_secs, 1800);
    assert_eq!(file.for_repository("a/c").act_after_secs, 600);
    assert_eq!(file.for_repository("x/y").act_after_secs, 600);
    let negative = "[[repository]]\nname = \"a/b\"\nquiet_secs = -1\n";
    assert!(File::parse(negative).unwrap_err().contains("quiet_secs"));
}

#[test]
fn a_repository_adds_to_what_tells_an_infrastructure_failure() {
    let file = File::parse(
        r#"
        [[repository]]
        name = "acme/shop"
        infrastructure_fast_failure_secs = 1
        infrastructure_jobs = ["*setup*"]
        infrastructure_log_patterns = ["registry unavailable"]
        "#,
    )
    .unwrap();
    let infra = file.for_repository("acme/shop").infrastructure;
    assert_eq!(infra.fast_failure_secs, 1);
    assert_eq!(infra.jobs, vec!["*setup*".to_string()]);
    assert!(infra.names("Registry Unavailable") && infra.names("remote not found"));
}

#[test]
fn a_chappe_section_turns_the_notifier_on() {
    let file = File::parse(
        r#"
        [chappe]
        url = "https://chappe.example.com"
        token_file = "/etc/lineworker/chappe-token"
        wait_secs = 900
        [[repository]]
        name = "Acme/Shop_Front"
        chappe_project = "shop"
        [[repository]]
        name = "acme/deploy"
        "#,
    )
    .unwrap();
    let chappe = file.chappe.as_ref().unwrap();
    assert_eq!(chappe.url, "https://chappe.example.com");
    assert_eq!(chappe.token_file, "/etc/lineworker/chappe-token");
    let shop = file.for_repository("acme/shop_front");
    assert_eq!(
        shop.notify,
        Some(NotifyTo {
            project: "shop".into(),
            repo: "Acme/Shop_Front".into()
        })
    );
    assert_eq!(shop.author_wait_secs, 900);
    // The project is the repository's name in lowercase unless it says otherwise.
    let deploy = file.for_repository("acme/deploy");
    assert_eq!(deploy.notify.unwrap().project, "deploy");
    // A repository the file does not name is told about too.
    assert_eq!(
        file.for_repository("acme/web").notify.unwrap().project,
        "web"
    );
    // Without the section the notifier is `none`.
    let none = File::parse("[[repository]]\nname = \"acme/shop\"\n").unwrap();
    assert_eq!(none.for_repository("acme/shop").notify, None);
    assert_eq!(Config::default().notify, None);
}

#[test]
fn the_hand_over_waits_four_quiet_hours_with_chappe_and_is_off_with_zero() {
    let section = "[chappe]\nurl = \"https://c.example\"\ntoken_file = \"/t\"\n";
    let file = File::parse(section).unwrap();
    assert_eq!(
        file.for_repository("acme/shop").handover_after_secs,
        Some(14_400)
    );
    let file = File::parse(&format!("{section}handover_after_secs = 600\n")).unwrap();
    assert_eq!(
        file.for_repository("acme/shop").handover_after_secs,
        Some(600)
    );
    // 0 hands over right after the offer, as before.
    let file = File::parse(&format!("{section}handover_after_secs = 0\n")).unwrap();
    assert_eq!(file.for_repository("acme/shop").handover_after_secs, None);
    // Without an offer there is nothing to wait after.
    let file = File::parse(&format!("{section}offer_secs = 0\n")).unwrap();
    assert_eq!(file.for_repository("acme/shop").handover_after_secs, None);
    for bad in [
        "handover_after_secs = -1\n",
        "handover_after_secs = 604801\n",
    ] {
        let err = File::parse(&format!("{section}{bad}")).unwrap_err();
        assert!(err.contains("handover_after_secs"), "{err}");
        assert!(err.contains("604800"), "{err}");
    }
    assert_eq!(Config::default().handover_after_secs, None);
    let hook = File::parse("[webhook]\nurl_file = \"/u\"\n").unwrap();
    assert_eq!(hook.for_repository("a/b").handover_after_secs, None);
}

#[test]
fn the_offer_to_the_developers_waits_an_hour_with_chappe_and_is_off_without() {
    let section = "[chappe]\nurl = \"https://c.example\"\ntoken_file = \"/t\"\n";
    let file = File::parse(section).unwrap();
    assert_eq!(file.for_repository("acme/shop").offer_secs, Some(3600));
    let file = File::parse(&format!("{section}offer_secs = 1800\n")).unwrap();
    assert_eq!(file.for_repository("acme/shop").offer_secs, Some(1800));
    // 0 hands over at once, as before.
    let file = File::parse(&format!("{section}offer_secs = 0\n")).unwrap();
    assert_eq!(file.for_repository("acme/shop").offer_secs, None);
    for bad in ["offer_secs = -1\n", "offer_secs = 86401\n"] {
        let err = File::parse(&format!("{section}{bad}")).unwrap_err();
        assert!(err.contains("offer_secs"), "{err}");
    }
    // Only chappe offers: no notifier and a webhook hand over at once.
    assert_eq!(Config::default().offer_secs, None);
    let hook = File::parse("[webhook]\nurl_file = \"/u\"\n").unwrap();
    assert_eq!(hook.for_repository("a/b").offer_secs, None);
}

#[test]
fn a_bad_chappe_section_is_an_error() {
    let section = "[chappe]\nurl = \"https://c.example\"\ntoken_file = \"/t\"\n";
    // The token is a file, never a value in the configuration.
    let token = format!("{section}token = \"abc\"\n");
    assert!(File::parse(&token).unwrap_err().contains("token"));
    assert!(File::parse("[chappe]\nurl = \"https://c.example\"\n").is_err());
    let blank = "[chappe]\nurl = \"https://c.example\"\ntoken_file = \" \"\n";
    assert!(File::parse(blank).unwrap_err().contains("token_file"));
    let ftp = "[chappe]\nurl = \"ftp://c.example\"\ntoken_file = \"/t\"\n";
    assert!(File::parse(ftp).unwrap_err().contains("url"));
    let long = format!("{section}wait_secs = 86401\n");
    assert!(File::parse(&long).unwrap_err().contains("wait_secs"));
    let negative = format!("{section}wait_secs = -5\n");
    assert!(File::parse(&negative).unwrap_err().contains("wait_secs"));
    assert!(File::parse(&format!("{section}wait_secs = 86400\n")).is_ok());
    // A project chappe would refuse is said at once.
    let bad = format!("{section}[[repository]]\nname = \"acme/Shop.Front\"\n");
    assert!(
        File::parse(&bad).unwrap_err().contains("chappe_project"),
        "{bad}"
    );
    let bad = format!("{section}[[repository]]\nname = \"a/b\"\nchappe_project = \"B C\"\n");
    assert!(File::parse(&bad).unwrap_err().contains("chappe_project"));
    // Without a chappe section a project means nothing and is refused.
    let lone = "[[repository]]\nname = \"a/b\"\nchappe_project = \"b\"\n";
    assert!(File::parse(lone).unwrap_err().contains("[chappe]"));
}

#[test]
fn an_entry_with_a_pattern_sets_up_every_repository_it_matches() {
    let file = File::parse(
        r#"
        [[forge]]
        name = "org"
        kind = "gitea"
        owners = ["acme"]

        [[repository]]
        name = "acme/special"
        quiet_secs = 60
        [[repository]]
        name = "ACME/*"
        quiet_secs = 1800
        review_bots = ["bot"]
        merge_queue = "gitea-mq"
        "#,
    )
    .unwrap();
    // The entry of the same name wins over a pattern; a pattern matches without case.
    assert_eq!(file.for_repository("acme/special").act_after_secs, 60);
    assert_eq!(file.for_repository("acme/other").act_after_secs, 1800);
    assert_eq!(file.for_repository("elsewhere/x").act_after_secs, 600);
    assert!(file.names("acme/anything") && !file.names("elsewhere/x"));
    // A discovered repository takes the queue default of its forge, and a pattern's queue of the
    // wrong kind is ignored.
    let on_gitea = file.for_repository_on("acme/other", "org");
    assert_eq!(on_gitea.rules.review_bots, vec!["bot"]);
    assert!(on_gitea.queue_enabled);
    assert!(!file.for_repository_on("nobody/x", "org").queue_enabled);
    assert!(file.for_repository_on("nobody/x", "github").queue_enabled);
    let wrong =
        File::parse("[[repository]]\nname = \"a/*\"\nmerge_queue = \"gitea-mq\"\n").unwrap();
    assert!(wrong.for_repository_on("a/b", "github").queue_enabled);
}

#[test]
fn owners_and_patterns_in_a_forge_section_are_checked() {
    let blank = "[[forge]]\nname = \"h\"\nkind = \"gitea\"\nowners = [\"\"]\n";
    assert!(File::parse(blank).unwrap_err().contains("owners"));
    let blank = "[[forge]]\nname = \"h\"\nkind = \"gitea\"\nexclude = [\" \"]\n";
    assert!(File::parse(blank).unwrap_err().contains("exclude"));
    // A configuration of owners only has no repository entry, and that is fine.
    assert!(File::parse("[[forge]]\nname = \"h\"\nkind = \"gitea\"\nowners = [\"a\"]\n").is_ok());
}

#[test]
fn discovery_from_installations_needs_an_app_and_no_owners() {
    let app = "[forge.app]\napp_id = 1\nprivate_key_file = \"k.pem\"\n";
    let ok =
        format!("[[forge]]\nname = \"a\"\nkind = \"github\"\ndiscover = \"installations\"\n{app}");
    assert!(File::parse(&ok).is_ok());
    let no_app = "[[forge]]\nname = \"a\"\nkind = \"github\"\ndiscover = \"installations\"\n";
    assert!(File::parse(no_app).unwrap_err().contains("installations"));
    let both = format!(
        "[[forge]]\nname = \"a\"\nkind = \"github\"\ndiscover = \"installations\"\nowners = [\"x\"]\n{app}"
    );
    assert!(File::parse(&both).unwrap_err().contains("owners"));
    let owners_with_app =
        format!("[[forge]]\nname = \"a\"\nkind = \"github\"\nowners = [\"x\"]\n{app}");
    assert!(
        File::parse(&owners_with_app)
            .unwrap_err()
            .contains("installations")
    );
}

#[test]
fn a_webhook_is_a_notifier_of_its_own() {
    let file = File::parse(
        "[webhook]\nurl_file = \"/u\"\nwait_secs = 60\n[[repository]]\nname = \"a/b\"\n",
    )
    .unwrap();
    let c = file.for_repository("a/b");
    assert_eq!(c.notify.as_ref().map(|n| n.repo.as_str()), Some("a/b"));
    assert_eq!(c.author_wait_secs, 60);
    let both = "[webhook]\nurl_file = \"/u\"\n[chappe]\nurl = \"http://c\"\ntoken_file = \"/t\"\n";
    assert!(File::parse(both).unwrap_err().contains("choose one"));
    assert!(File::parse("[webhook]\nurl_file = \" \"\n").is_err());
    assert!(File::parse("[webhook]\nurl_file = \"/u\"\nwait_secs = -1\n").is_err());
    assert!(
        File::parse("")
            .unwrap()
            .for_repository("a/b")
            .notify
            .is_none()
    );
}

#[test]
fn a_cache_file_is_a_top_level_key() {
    let f = File::parse("cache_file = \"/var/lib/lineworker/cache.json\"\n").unwrap();
    assert_eq!(
        f.cache_file.as_deref(),
        Some("/var/lib/lineworker/cache.json")
    );
    assert!(File::parse("").unwrap().cache_file.is_none());
}

#[test]
fn state_in_checks_needs_a_github_app() {
    assert!(File::parse("state = \"comments\"\n").is_ok());
    assert!(File::parse("state = \"nowhere\"\n").is_err());
    let err = File::parse("state = \"checks\"\n").unwrap_err();
    assert!(err.contains("GitHub App"), "{err}");
    let app = "state = \"checks\"\n[github.app]\napp_id = 1\nprivate_key_file = \"/k\"\n";
    assert!(File::parse(app).is_ok(), "{:?}", File::parse(app));
}

fn release_rules(toml: &str, repo: &str) -> crate::classify::Rules {
    File::parse(toml).unwrap().for_repository(repo).rules
}

#[test]
fn the_default_release_patterns_are_the_usual_release_tools() {
    let rules = release_rules("", "acme/web");
    for title in [
        "chore(release): v1.2.3",
        "chore: release 1.2.3",
        "chore(main): release 1.2.3",
        "chore(master): release 1.2.3",
    ] {
        assert!(
            rules
                .not_ready_prefixes
                .iter()
                .any(|p| title.starts_with(p.as_str())),
            "{title}"
        );
    }
    assert!(
        rules
            .skip_labels
            .contains(&"autorelease: pending".to_string())
    );
    assert_eq!(rules, crate::classify::Rules::default());
}

#[test]
fn an_explicit_release_list_replaces_the_defaults() {
    let rules = release_rules(
        "release_titles = [\"release:\"]\nrelease_labels = [\"release-pr\"]\n",
        "acme/web",
    );
    assert_eq!(rules.not_ready_prefixes, ["wip:", "draft:", "release:"]);
    assert_eq!(
        rules.skip_labels,
        ["lineworker: off", "lineworker: owner", "release-pr"]
    );
}

#[test]
fn an_empty_release_list_means_no_release_pattern() {
    let rules = release_rules("release_titles = []\nrelease_labels = []\n", "acme/web");
    assert_eq!(rules.not_ready_prefixes, ["wip:", "draft:"]);
    assert_eq!(rules.skip_labels, ["lineworker: off", "lineworker: owner"]);
}

#[test]
fn a_repository_release_list_beats_the_top_level_and_keeps_extra_prefixes() {
    let toml = r#"
        release_titles = ["release:"]

        [[repository]]
        name = "acme/web"
        release_titles = ["publish:"]
        skip_title_prefixes = ["deploy:"]
        "#;
    let rules = release_rules(toml, "acme/web");
    assert_eq!(
        rules.not_ready_prefixes,
        ["wip:", "draft:", "publish:", "deploy:"]
    );
    let other = release_rules(toml, "acme/shop");
    assert_eq!(other.not_ready_prefixes, ["wip:", "draft:", "release:"]);
    assert!(File::parse("release_titles = [\" \"]").is_err());
}

#[test]
fn repair_is_off_by_default_and_on_per_repository_with_argv_commands() {
    let toml = r#"
        [[repository]]
        name = "acme/shop"
        [repository.repair]
        regenerable = ["Cargo.lock"]
        regenerate = ["cargo", "generate-lockfile"]
        fast_check = ["cargo", "check", "--locked"]
        attempts_per_head = 3

        [[repository]]
        name = "acme/web"
        "#;
    let file = File::parse(toml).unwrap();
    let repair = file.repair_for("ACME/shop").unwrap();
    assert_eq!(repair.regenerate, ["cargo", "generate-lockfile"]);
    assert_eq!((repair.attempts_per_head, repair.per_day), (3, 10));
    assert_eq!(file.repair_for("acme/web"), None);
    assert_eq!(file.repair_for("acme/other"), None);
    // A string is not argv, and a section without its fast check is refused.
    assert!(
        File::parse(&toml.replace(
            r#"["cargo", "generate-lockfile"]"#,
            r#""cargo generate-lockfile""#
        ))
        .is_err()
    );
    let e = File::parse(&toml.replace(r#"fast_check = ["cargo", "check", "--locked"]"#, ""))
        .unwrap_err();
    assert!(e.contains("fast_check"), "{e}");
    assert!(File::parse(&toml.replace("attempts_per_head", "attempts")).is_err());
}

#[test]
fn a_label_queue_names_its_label_and_fits_every_forge() {
    let file = File::parse(
        r#"
        [[repository]]
        name = "a/gh"
        merge_queue = "label"
        queue_label = "queue"
        [[repository]]
        name = "a/gt"
        forge = "gitea"
        merge_queue = "label"
        queue_label = "ready to merge"
        [[repository]]
        name = "a/plain"
        "#,
    )
    .unwrap();
    let gh = file.for_repository("a/gh");
    assert!(gh.queue_enabled);
    assert_eq!(gh.queue_label.as_deref(), Some("queue"));
    let gt = file.for_repository("a/gt");
    assert!(gt.queue_enabled);
    assert_eq!(gt.queue_label.as_deref(), Some("ready to merge"));
    // Any other queue has no label.
    assert_eq!(file.for_repository("a/plain").queue_label, None);
    assert_eq!(Config::default().queue_label, None);
}

#[test]
fn a_label_queue_without_its_label_or_a_label_without_the_queue_is_an_error() {
    let no_label = "[[repository]]\nname = \"a/b\"\nmerge_queue = \"label\"\n";
    assert!(File::parse(no_label).unwrap_err().contains("queue_label"));
    let blank = "[[repository]]\nname = \"a/b\"\nmerge_queue = \"label\"\nqueue_label = \" \"\n";
    assert!(File::parse(blank).unwrap_err().contains("queue_label"));
    let stray = "[[repository]]\nname = \"a/b\"\nqueue_label = \"queue\"\n";
    assert!(File::parse(stray).unwrap_err().contains("queue_label"));
    let other = "[[repository]]\nname = \"a/b\"\nmerge_queue = \"forge\"\nqueue_label = \"q\"\n";
    assert!(File::parse(other).unwrap_err().contains("queue_label"));
}

#[test]
fn a_queue_label_cannot_be_the_label_of_a_hand_off() {
    let default =
        "[[repository]]\nname = \"a/b\"\nmerge_queue = \"label\"\nqueue_label = \"Needs-Owner\"\n";
    assert!(File::parse(default).unwrap_err().contains("queue_label"));
    let own = "label = \"help\"\n[[repository]]\nname = \"a/b\"\nmerge_queue = \"label\"\nqueue_label = \"help\"\n";
    assert!(File::parse(own).unwrap_err().contains("queue_label"));
}

#[test]
fn repair_knows_a_gitea_forge_and_its_explicit_allowance() {
    let toml = r#"
        [[forge]]
        name = "home"
        kind = "gitea"
        url = "https://git.example.com"

        [[repository]]
        name = "team/service"
        forge = "home"
        [repository.repair]
        regenerable = ["Cargo.lock"]
        regenerate = ["cargo", "generate-lockfile"]
        fast_check = ["cargo", "check"]
        "#;
    let file = File::parse(toml).unwrap();
    let r = file.repair_for_on("team/service", "home").unwrap();
    assert!(r.on_gitea && !r.allow_gitea);
    let file =
        File::parse(&toml.replace("fast_check", "allow_gitea = true\n        fast_check")).unwrap();
    assert!(
        file.repair_for_on("team/service", "home")
            .unwrap()
            .allow_gitea
    );
    assert!(
        !file
            .repair_for_on("acme/shop", "github")
            .is_some_and(|r| r.on_gitea)
    );
}

#[test]
fn not_queued_secs_is_a_per_repository_key() {
    let file = File::parse("[[repository]]\nname = \"a/b\"\nnot_queued_secs = 3600\n").unwrap();
    assert_eq!(file.for_repository("a/b").not_queued_after_secs, Some(3600));
    assert_eq!(file.for_repository("x/y").not_queued_after_secs, None);
    let negative = "[[repository]]\nname = \"a/b\"\nnot_queued_secs = -1\n";
    assert!(
        File::parse(negative)
            .unwrap_err()
            .contains("not_queued_secs")
    );
}

#[test]
fn the_webhook_digest_period_is_an_hour_to_a_week() {
    for (v, ok) in [
        (3599, false),
        (3600, true),
        (604_800, true),
        (604_801, false),
    ] {
        let text = format!(
            "[webhook]\nurl_file = \"/u\"\ndigest_secs = {v}\n[[repository]]\nname = \"a/b\"\n"
        );
        assert_eq!(File::parse(&text).is_ok(), ok, "{v}");
    }
}

#[test]
fn the_chappe_digest_period_is_an_hour_to_a_week() {
    for (v, ok) in [
        (3599, false),
        (3600, true),
        (604_800, true),
        (604_801, false),
    ] {
        let text = format!(
            "[chappe]\nurl = \"https://c.example\"\ntoken_file = \"/t\"\ndigest_secs = {v}\n\
             [[repository]]\nname = \"a/b\"\n"
        );
        assert_eq!(File::parse(&text).is_ok(), ok, "{v}");
    }
}

#[test]
fn the_digest_comes_from_the_project_of_the_first_repository_without_a_star() {
    let file = File::parse(
        "[chappe]\nurl = \"https://c.example\"\ntoken_file = \"/t\"\n\
         [[repository]]\nname = \"a/*\"\n[[repository]]\nname = \"a/Shop\"\n",
    )
    .unwrap();
    assert_eq!(digest_project(&file.repositories).as_deref(), Some("shop"));
    assert_eq!(digest_project(&[]), None);
}

#[test]
fn review_is_off_by_default_and_needs_the_model_repair_section_and_the_model() {
    let base = r#"
        [model]
        [[repository]]
        name = "acme/shop"
        review = true
        [repository.repair]
        fast_check = ["cargo", "check"]
        [repository.repair.model]

        [[repository]]
        name = "acme/web"
        "#;
    let file = File::parse(base).unwrap();
    assert!(file.review_for("ACME/shop"));
    assert!(!file.review_for("acme/web"));
    assert!(!file.review_for("acme/other"));
    // Inline comments are a separate, opt-in choice.
    assert!(!file.review_inline_for("acme/shop"));
    let inline =
        File::parse(&base.replace("review = true", "review = true\nreview_inline = true")).unwrap();
    assert!(inline.review_inline_for("acme/shop") && !inline.review_inline_for("acme/web"));
    // `review = false` is off, like leaving it out.
    let off = File::parse(&base.replace("review = true", "review = false")).unwrap();
    assert!(!off.review_for("acme/shop"));
    // The review takes its model and limits from the model repair: without it, or without
    // `[model]`, the file is refused at start rather than quietly reviewing nothing.
    let no_section = base.replace("        [repository.repair.model]\n", "");
    assert!(File::parse(&no_section).unwrap_err().contains("review"));
    let no_model = base.replace("        [model]\n", "");
    assert!(File::parse(&no_model).unwrap_err().contains("[model]"));
}

#[test]
fn the_owner_digest_is_off_unless_the_section_enables_it() {
    let off = File::parse("[[repository]]\nname = \"a/b\"\n").unwrap();
    assert!(!off.for_repository("a/b").owner_digest);
    let on =
        File::parse("[owner_digest]\nenabled = true\nissue = 5\n[[repository]]\nname = \"a/b\"\n")
            .unwrap();
    assert!(on.for_repository("a/b").owner_digest);
    assert_eq!(on.owner_digest.as_ref().unwrap().issue, Some(5));
    assert!(File::parse("[owner_digest]\nbogus = 1\n[[repository]]\nname = \"a/b\"\n").is_err());
}

#[test]
fn main_red_is_off_by_default_and_wait_is_repository_configurable() {
    let off = File::parse("[[repository]]\nname = \"a/b\"\n").unwrap();
    let config = off.for_repository("a/b");
    assert!(!config.main_red_enabled);
    assert_eq!(config.main_red_wait_secs, 600);

    let on = File::parse(
        "[[repository]]\nname = \"a/b\"\nmain_red_enabled = true\nmain_red_wait_secs = 900\n",
    )
    .unwrap();
    let config = on.for_repository("a/b");
    assert!(config.main_red_enabled);
    assert_eq!(config.main_red_wait_secs, 900);
    assert!(File::parse("[[repository]]\nname = \"a/b\"\nmain_red_wait_secs = -1\n").is_err());

    let quiet = File::parse("[[repository]]\nname = \"a/b\"\nquiet_secs = 1200\n").unwrap();
    assert_eq!(quiet.for_repository("a/b").main_red_wait_secs, 600);
}
