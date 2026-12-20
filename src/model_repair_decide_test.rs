use super::*;
use crate::model::tests::pull;
use crate::model::{CheckState, Handed, Mergeable, ModelRepairRecord};
use crate::model_access::{Auth, ModelSection};

const T: Time = 1_800_000_000;

fn config() -> ModelRepairConfig {
    ModelRepairSection::default().config("acme/shop").unwrap()
}

fn facts() -> ModelFacts<'static> {
    ModelFacts {
        name: "acme/shop",
        default_branch: "main",
        runs_today: 0,
        blocked_until: None,
        gitea_unverified: false,
        portfolio: Portfolio::Off,
    }
}

fn conflict() -> PullRequest {
    let mut pr = pull(T);
    pr.mergeable = Mergeable::Conflict;
    pr
}

fn record(from: &str, pushed: Option<&str>, why: Option<&str>, at: Time) -> ModelRepairRecord {
    ModelRepairRecord {
        at,
        from_head: from.into(),
        pushed_head: pushed.map(str::to_string),
        why: why.map(str::to_string),
        until: None,
    }
}

#[test]
fn the_defaults_are_small_and_a_zero_or_an_unbounded_limit_is_refused() {
    let c = config();
    assert_eq!(c.model, "haiku");
    assert_eq!(
        (c.max_turns, c.timeout_secs, c.max_diff_bytes),
        (20, 900, 60_000)
    );
    assert_eq!(
        (c.attempts_per_head, c.per_pull_per_day, c.per_day),
        (1, 2, 5)
    );
    assert_eq!(c.deny_paths, vec![".github/", "**/*.pem", "**/.env*"]);
    assert!(c.allowed_paths.is_empty());
    let bad = |s: ModelRepairSection| s.config("acme/shop").unwrap_err();
    assert!(
        bad(ModelRepairSection {
            max_turns: Some(0),
            ..Default::default()
        })
        .contains("zero")
    );
    assert!(
        bad(ModelRepairSection {
            per_day: Some(0),
            ..Default::default()
        })
        .contains("zero")
    );
    assert!(
        bad(ModelRepairSection {
            max_diff_bytes: Some(MAX_DIFF_CAP + 1),
            ..Default::default()
        })
        .contains("max_diff_bytes")
    );
    assert!(
        bad(ModelRepairSection {
            model: Some(" ".into()),
            ..Default::default()
        })
        .contains("model")
    );
    assert!(
        bad(ModelRepairSection {
            deny_paths: Some(vec!["".into()]),
            ..Default::default()
        })
        .contains("empty")
    );
}

#[test]
fn paths_are_denied_by_the_deny_list_and_kept_to_the_allowed_list() {
    let c = config();
    for (path, ok) in [
        ("src/lib.rs", true),
        (".github/workflows/ci.yml", false),
        ("certs/server.pem", false),
        ("server.pem", false),
        (".env", false),
        ("app/.env.local", false),
        ("docs/environment.md", true),
    ] {
        assert_eq!(c.path_allowed(path), ok, "{path}");
    }
    let only_src = ModelRepairSection {
        allowed_paths: Some(vec!["src/".into(), "*.md".into()]),
        deny_paths: Some(vec![]),
        ..Default::default()
    }
    .config("acme/shop")
    .unwrap();
    assert!(only_src.path_allowed("src/a/b.rs") && only_src.path_allowed("README.md"));
    assert!(!only_src.path_allowed("build.rs"));
    // `..` never passes.
    assert!(!only_src.path_allowed("src/../.github/x"));
    assert_eq!(
        c.refused(&["src/a.rs".into(), ".github/x".into()]),
        vec![".github/x".to_string()]
    );
}

#[test]
fn a_conflict_that_no_rule_stops_is_repaired() {
    assert_eq!(
        model_repair_decision(&conflict(), &config(), Case::Conflict, None, T, &facts()),
        ModelDecision::Repair
    );
}

#[test]
fn each_rule_stops_a_model_repair() {
    let skip = |pr: &PullRequest, c: &ModelRepairConfig, live: Option<&str>, f: &ModelFacts| {
        match model_repair_decision(pr, c, Case::Conflict, live, T, f) {
            ModelDecision::Skip(s) => Some(s),
            ModelDecision::Repair => None,
        }
    };
    let c = config();
    let f = facts();
    let with = |change: fn(&mut PullRequest)| {
        let mut pr = conflict();
        change(&mut pr);
        pr
    };
    let cases: Vec<(PullRequest, ModelSkip)> = vec![
        (
            with(|p| p.head_branch = "main".into()),
            ModelSkip::ProtectedBranch,
        ),
        (
            with(|p| p.head_branch = String::new()),
            ModelSkip::ProtectedBranch,
        ),
        (
            with(|p| p.head_repo = Some("fork/shop".into())),
            ModelSkip::Fork,
        ),
        (
            with(|p| p.head_branch = "-x".into()),
            ModelSkip::BadBranchName,
        ),
        (
            with(|p| {
                p.history
                    .model_repairs
                    .push(record("h1", Some("h2"), None, T - 10))
            }),
            ModelSkip::AlreadyPushed,
        ),
        (
            with(|p| {
                p.history.handed.push(Handed {
                    head: "h1".into(),
                    class: Some("conflict".into()),
                })
            }),
            ModelSkip::Handed,
        ),
        (
            with(|p| {
                p.history
                    .model_repairs
                    .push(record("h1", None, Some("unresolved"), T - 10))
            }),
            ModelSkip::Unresolved,
        ),
        (
            with(|p| {
                p.history
                    .model_repairs
                    .push(record("h1", None, None, T - 10))
            }),
            ModelSkip::AttemptsSpent,
        ),
        (
            with(|p| {
                for h in ["a", "b"] {
                    p.history
                        .model_repairs
                        .push(record(h, Some("x"), None, T - 100))
                }
            }),
            ModelSkip::PullBudgetSpent,
        ),
    ];
    for (pr, want) in cases {
        assert_eq!(skip(&pr, &c, None, &f), Some(want), "{want:?}");
    }
    assert_eq!(
        skip(&conflict(), &c, Some("session"), &f),
        Some(ModelSkip::LiveSession)
    );
    let busy = ModelFacts {
        runs_today: 5,
        ..facts()
    };
    assert_eq!(
        skip(&conflict(), &c, None, &busy),
        Some(ModelSkip::DayBudgetSpent)
    );
    let limited = ModelFacts {
        blocked_until: Some(T + 60),
        ..facts()
    };
    assert_eq!(
        skip(&conflict(), &c, None, &limited),
        Some(ModelSkip::UsageLimit(T + 60))
    );
    let lifted = ModelFacts {
        blocked_until: Some(T),
        ..facts()
    };
    assert_eq!(skip(&conflict(), &c, None, &lifted), None);
    let gitea = ModelFacts {
        gitea_unverified: true,
        ..facts()
    };
    assert_eq!(
        skip(&conflict(), &c, None, &gitea),
        Some(ModelSkip::GiteaUnverified)
    );
}

#[test]
fn a_subscription_serves_only_its_authors() {
    let mut c = config();
    c.access = ModelSection {
        auth: Auth::Subscription,
        personal_use: true,
        subscription_authors: vec!["me".into()],
        ..ModelSection::default()
    };
    let mut mine = conflict();
    mine.author = "Me".into();
    assert_eq!(
        model_repair_decision(&mine, &c, Case::Conflict, None, T, &facts()),
        ModelDecision::Repair
    );
    assert_eq!(
        model_repair_decision(&conflict(), &c, Case::Conflict, None, T, &facts()),
        ModelDecision::Skip(ModelSkip::NotPermitted)
    );
}

#[test]
fn a_usage_limit_is_no_failed_attempt_and_old_runs_leave_the_day() {
    let mut pr = conflict();
    let mut limited = record("h1", None, Some("usage-limit"), T - 10);
    limited.until = Some(T - 5);
    pr.history.model_repairs.push(limited);
    pr.history
        .model_repairs
        .push(record("old", Some("x"), None, T - 2 * 24 * 3600));
    assert_eq!(
        model_repair_decision(&pr, &config(), Case::Conflict, None, T, &facts()),
        ModelDecision::Repair
    );
    assert_eq!(runs_today(std::slice::from_ref(&pr), T), 0);
    assert_eq!(blocked_until(std::slice::from_ref(&pr)), Some(T - 5));
}

#[test]
fn the_process_wide_gate_keeps_the_latest_reset() {
    let gate = Gate::default();
    assert_eq!(gate.until(), None);
    gate.note(T + 10);
    gate.note(T + 5);
    assert_eq!(gate.until(), Some(T + 10));
}

#[test]
fn the_configuration_names_a_model_repair_only_beside_a_model_section() {
    use crate::config::File;
    let repo = "[[repository]]\nname = \"acme/shop\"\n[repository.repair]\nfast_check = [\"check\"]\n[repository.repair.model]\nmax_turns = 9\n";
    let e = File::parse(repo).unwrap_err();
    assert!(e.contains("[model]"), "{e}");
    let file = File::parse(&format!("[model]\napi_key_file = \"/k\"\n{repo}")).unwrap();
    let c = file.repair_for("acme/shop").unwrap();
    // No regenerable files: only the model repairs.
    assert!(c.regenerable.is_empty());
    let m = c.model.unwrap();
    assert_eq!(m.max_turns, 9);
    assert_eq!(m.access.api_key_file.as_deref(), Some("/k"));
    // Without a model, the repair without one still needs its files and command.
    let e = File::parse(
        "[[repository]]\nname = \"a/b\"\n[repository.repair]\nfast_check = [\"check\"]\n",
    )
    .unwrap_err();
    assert!(e.contains("regenerable"), "{e}");
    // Half a regeneration is a mistake either way.
    let half = format!("[model]\n{repo}").replace("fast_check", "regenerate = [\"x\"]\nfast_check");
    let e = File::parse(&half).unwrap_err();
    assert!(e.contains("regenerable"), "{e}");
}

#[test]
fn a_token_file_belongs_to_a_subscription() {
    use crate::config::File;
    assert!(File::parse("[model]\ntoken_file = \"/t\"\n").is_err());
    assert!(
        File::parse(
            "[model]\nauth = \"subscription\"\npersonal_use = true\nsubscription_authors = [\"me\"]\ntoken_file = \"/t\"\n"
        )
        .is_ok()
    );
}

#[test]
fn paths_are_compared_without_case_and_without_a_leading_dot_slash() {
    let c = config();
    for path in [
        ".GitHub/workflows/x.yml",
        "./.github/workflows/x.yml",
        "certs/KEY.PEM",
        "App/.ENV",
    ] {
        assert!(!c.path_allowed(path), "{path}");
    }
    let only_src = ModelRepairSection {
        allowed_paths: Some(vec!["src/".into()]),
        ..Default::default()
    }
    .config("acme/shop")
    .unwrap();
    assert!(only_src.path_allowed("./SRC/lib.rs"));
}

/// A pull request whose required check `test` failed on its head, with a log to read.
fn red() -> PullRequest {
    let mut pr = pull(T);
    let mut failed = crate::model::tests::check("test", CheckState::Failure, Some(T + 60));
    failed.log_ref = Some("41".into());
    pr.checks = vec![failed];
    pr
}

fn both_cases() -> ModelRepairConfig {
    ModelRepairSection {
        cases: Some(vec![Case::Conflict, Case::RedChecks]),
        ..Default::default()
    }
    .config("acme/shop")
    .unwrap()
}

#[test]
fn only_conflicts_go_to_the_model_unless_the_repository_names_red_checks() {
    assert_eq!(config().cases, vec![Case::Conflict]);
    assert_eq!(both_cases().cases, vec![Case::Conflict, Case::RedChecks]);
    let none = ModelRepairSection {
        cases: Some(vec![]),
        ..Default::default()
    }
    .config("acme/shop")
    .unwrap_err();
    assert!(none.contains("cases"), "{none}");
    use crate::config::File;
    let file = |cases: &str| {
        File::parse(&format!(
            "[model]\napi_key_file = \"/k\"\n[[repository]]\nname = \"acme/shop\"\n\
             [repository.repair]\nfast_check = [\"check\"]\n[repository.repair.model]\n{cases}"
        ))
    };
    let parsed = file("cases = [\"conflict\", \"red\"]\n").unwrap();
    let m = parsed.repair_for("acme/shop").unwrap().model.unwrap();
    assert_eq!(m.cases, vec![Case::Conflict, Case::RedChecks]);
    assert!(file("cases = [\"nope\"]\n").is_err());
    let parsed = file("cases = [\"threads\"]\n").unwrap();
    let m = parsed.repair_for("acme/shop").unwrap().model.unwrap();
    assert_eq!(m.cases, vec![Case::Threads]);
    assert_eq!(Case::Threads.class(), Class::UnresolvedThreads);
}

#[test]
fn a_real_failure_of_a_required_check_is_repaired_only_where_red_checks_are_opted_in() {
    let f = facts();
    let decide = |pr: &PullRequest, c: &ModelRepairConfig| {
        model_repair_decision(pr, c, Case::RedChecks, None, T, &f)
    };
    assert_eq!(decide(&red(), &both_cases()), ModelDecision::Repair);
    assert_eq!(
        decide(&red(), &config()),
        ModelDecision::Skip(ModelSkip::CaseOff)
    );
    // A conflict is still repaired by default.
    assert_eq!(
        model_repair_decision(&conflict(), &config(), Case::Conflict, None, T, &f),
        ModelDecision::Repair
    );
    let only_red = ModelRepairSection {
        cases: Some(vec![Case::RedChecks]),
        ..Default::default()
    }
    .config("acme/shop")
    .unwrap();
    assert_eq!(
        model_repair_decision(&conflict(), &only_red, Case::Conflict, None, T, &f),
        ModelDecision::Skip(ModelSkip::CaseOff)
    );
}

#[test]
fn each_rule_stops_a_red_checks_repair() {
    let c = both_cases();
    let f = facts();
    let with = |change: fn(&mut PullRequest)| {
        let mut pr = red();
        change(&mut pr);
        pr
    };
    let table: Vec<(PullRequest, ModelSkip)> = vec![
        // The infrastructure's failure is rerun, not repaired.
        (
            with(|p| p.checks[0].infrastructure = true),
            ModelSkip::NotAChangeFailure,
        ),
        // One infrastructure failure next to the change's: still not the model's.
        (
            with(|p| {
                let mut lost = p.checks[0].clone();
                lost.name = "build".into();
                lost.infrastructure = true;
                p.checks.push(lost);
            }),
            ModelSkip::NotAChangeFailure,
        ),
        // A check that is not required says nothing.
        (
            with(|p| p.checks[0].required = false),
            ModelSkip::NotAChangeFailure,
        ),
        (
            with(|p| p.checks[0].state = CheckState::Success),
            ModelSkip::NotAChangeFailure,
        ),
        (
            with(|p| p.head_repo = Some("fork/shop".into())),
            ModelSkip::Fork,
        ),
        (
            with(|p| p.head_branch = "main".into()),
            ModelSkip::ProtectedBranch,
        ),
        // The same head is never repaired twice, whatever the case of the first run.
        (
            with(|p| {
                p.history
                    .model_repairs
                    .push(record("h1", Some("h2"), None, T - 10))
            }),
            ModelSkip::AlreadyPushed,
        ),
        (
            with(|p| {
                p.history
                    .model_repairs
                    .push(record("h1", None, None, T - 10))
            }),
            ModelSkip::AttemptsSpent,
        ),
        (
            with(|p| {
                p.history.handed.push(Handed {
                    head: "h1".into(),
                    class: Some("red".into()),
                })
            }),
            ModelSkip::Handed,
        ),
    ];
    for (pr, want) in table {
        assert_eq!(
            model_repair_decision(&pr, &c, Case::RedChecks, None, T, &f),
            ModelDecision::Skip(want),
            "{want:?}"
        );
    }
    // A hand-off of the head in another class does not stop it.
    let mut pr = red();
    pr.history.handed.push(Handed {
        head: "h1".into(),
        class: Some("conflict".into()),
    });
    assert_eq!(
        model_repair_decision(&pr, &c, Case::RedChecks, None, T, &f),
        ModelDecision::Repair
    );
    assert_eq!(
        model_repair_decision(&red(), &c, Case::RedChecks, Some("s"), T, &f),
        ModelDecision::Skip(ModelSkip::LiveSession)
    );
}

#[test]
fn the_logs_of_the_failed_checks_are_read_or_nothing_runs() {
    let read = |pr: &PullRequest, log: Option<&str>| {
        failed_logs(pr, |c| {
            assert_eq!(c.log_ref.as_deref(), Some("41"));
            log.map(str::to_string)
        })
    };
    let logs = read(&red(), Some("error[E0599]: no method")).unwrap();
    assert_eq!(
        logs,
        vec![FailedLog {
            check: "test".into(),
            log: "error[E0599]: no method".into()
        }]
    );
    // Unavailable: the forge gives nothing, or only blanks.
    assert_eq!(read(&red(), None), Err(LogProblem::Unreadable));
    assert_eq!(read(&red(), Some(" \n")), Err(LogProblem::Unreadable));
    // Not attributable: a failed check with no log the forge can read (a status of another
    // system).
    let mut external = red();
    external.checks[0].log_ref = None;
    assert_eq!(read(&external, Some("x")), Err(LogProblem::Unreadable));
    // Too many failed checks to fit one prompt.
    let mut many = red();
    for n in 0..MAX_FAILED_CHECKS {
        let mut c = many.checks[0].clone();
        c.name = format!("job{n}");
        many.checks.push(c);
    }
    assert_eq!(read(&many, Some("x")), Err(LogProblem::TooMany));
    // Checks that passed or are not required are not read.
    let mut mixed = red();
    let mut other = mixed.checks[0].clone();
    other.name = "optional".into();
    other.required = false;
    other.log_ref = None;
    mixed.checks.push(other);
    assert_eq!(read(&mixed, Some("boom")).unwrap().len(), 1);
}

#[test]
fn a_log_problem_names_its_own_reason_for_the_hand_off() {
    use crate::decide::HandReason;
    for (problem, want) in [
        (LogProblem::Unreadable, HandReason::LogUnreadable),
        (LogProblem::TooMany, HandReason::TooManyFailures),
    ] {
        assert_eq!(problem.hand_reason(), want, "{problem:?}");
    }
}

#[test]
fn the_limit_across_repositories_hands_over_when_spent_and_holds_when_unreadable() {
    let c = config();
    let with = |portfolio| ModelFacts {
        portfolio,
        ..facts()
    };
    let decide =
        |f: &ModelFacts<'_>| model_repair_decision(&conflict(), &c, Case::Conflict, None, T, f);
    assert_eq!(decide(&with(Portfolio::Off)), ModelDecision::Repair);
    assert_eq!(decide(&with(Portfolio::Left(1))), ModelDecision::Repair);
    assert_eq!(
        decide(&with(Portfolio::Left(0))),
        ModelDecision::Skip(ModelSkip::DayBudgetSpent)
    );
    assert_eq!(
        decide(&with(Portfolio::Unreadable)),
        ModelDecision::Skip(ModelSkip::StoreUnreadable)
    );
    // What hands a pull request over without spending anything still does.
    let mut spent = conflict();
    spent
        .history
        .model_repairs
        .push(record(&spent.head, None, None, T - 10));
    assert_eq!(
        model_repair_decision(
            &spent,
            &c,
            Case::Conflict,
            None,
            T,
            &with(Portfolio::Unreadable)
        ),
        ModelDecision::Skip(ModelSkip::AttemptsSpent)
    );
}

#[test]
fn the_portfolio_is_what_is_left_of_the_limit() {
    assert_eq!(portfolio(None, Err("broken".into())), Portfolio::Off);
    assert_eq!(portfolio(Some(3), Ok(1)), Portfolio::Left(2));
    assert_eq!(portfolio(Some(3), Ok(7)), Portfolio::Left(0));
    assert_eq!(
        portfolio(Some(3), Err("broken".into())),
        Portfolio::Unreadable
    );
}

#[test]
fn unresolved_bot_threads_go_to_the_model_only_where_threads_are_opted_in() {
    let f = facts();
    let on = ModelRepairSection {
        cases: Some(vec![Case::Threads]),
        ..Default::default()
    }
    .config("acme/shop")
    .unwrap();
    let pr = pull(T);
    assert_eq!(
        model_repair_decision(&pr, &on, Case::Threads, None, T, &f),
        ModelDecision::Repair
    );
    assert_eq!(
        model_repair_decision(&pr, &config(), Case::Threads, None, T, &f),
        ModelDecision::Skip(ModelSkip::CaseOff)
    );
    // A hand-off from before the model took threads does not hold it back.
    let mut handed = pull(T);
    handed.history.handed = vec![Handed {
        head: handed.head.clone(),
        class: Some("threads".into()),
    }];
    assert_eq!(
        model_repair_decision(&handed, &on, Case::Threads, None, T, &f),
        ModelDecision::Repair
    );
    // The budgets are the other cases': one attempt per head.
    let mut tried = pull(T);
    tried.history.model_repairs = vec![record("h1", None, None, T - 10)];
    tried.head = "h1".into();
    assert_eq!(
        model_repair_decision(&tried, &on, Case::Threads, None, T, &f),
        ModelDecision::Skip(ModelSkip::AttemptsSpent)
    );
}

#[test]
fn the_threads_of_a_prompt_are_the_open_threads_of_the_review_bots_and_bounded() {
    use crate::classify::Rules;
    use crate::model::ReviewThread;
    let rules = Rules {
        review_bots: vec!["kilo-code-bot".into()],
        ..Rules::default()
    };
    let t = |id: &str, author: &str, resolved: bool| ReviewThread {
        id: id.into(),
        author: author.into(),
        resolved,
        path: "src/lib.rs".into(),
        line: Some(3),
        body: format!("fix {id}"),
        ..Default::default()
    };
    let mut pr = pull(T);
    pr.review_threads = vec![
        t("a", "kilo-code-bot", false),
        t("b", "kilo-code-bot", true),
        t("c", "ann", false),
    ];
    assert_eq!(
        thread_tasks(&pr, &rules),
        vec![ThreadTask {
            id: "a".into(),
            path: "src/lib.rs".into(),
            line: Some(3),
            text: "fix a".into()
        }]
    );
    pr.review_threads = (0..MAX_THREADS + 3)
        .map(|i| t(&i.to_string(), "kilo-code-bot", false))
        .collect();
    assert_eq!(thread_tasks(&pr, &rules).len(), MAX_THREADS);
}

#[test]
fn the_breaker_hands_a_pull_request_over_before_any_budget_is_looked_at() {
    let f = ModelFacts {
        portfolio: Portfolio::Disabled,
        ..facts()
    };
    assert_eq!(
        model_repair_decision(&conflict(), &config(), Case::Conflict, None, T, &f),
        ModelDecision::Skip(ModelSkip::Disabled)
    );
}

#[test]
fn the_breaker_defaults_to_three_and_zero_is_allowed() {
    assert_eq!(config().disable_after_failures, 3);
    let off = ModelRepairSection {
        disable_after_failures: Some(0),
        ..ModelRepairSection::default()
    };
    assert_eq!(off.config("acme/shop").unwrap().disable_after_failures, 0);
}
