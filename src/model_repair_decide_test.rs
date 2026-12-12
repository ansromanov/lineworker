use super::*;
use crate::model::tests::pull;
use crate::model::{Handed, Mergeable, ModelRepairRecord};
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
        model_repair_decision(&conflict(), &config(), None, T, &facts()),
        ModelDecision::Repair
    );
}

#[test]
fn each_rule_stops_a_model_repair() {
    let skip = |pr: &PullRequest, c: &ModelRepairConfig, live: Option<&str>, f: &ModelFacts| {
        match model_repair_decision(pr, c, live, T, f) {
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
        model_repair_decision(&mine, &c, None, T, &facts()),
        ModelDecision::Repair
    );
    assert_eq!(
        model_repair_decision(&conflict(), &c, None, T, &facts()),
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
        model_repair_decision(&pr, &config(), None, T, &facts()),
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
