use super::*;
use crate::model_repair::{ModelAttempt, ModelOutcome};
use crate::model_repair_decide::ModelRepairSection;
use crate::model_usage::ModelReport;
use crate::repair_decide::RepairSection;

const T: Time = 1_800_000_000;
const DAY: Time = 24 * 3600;

fn task(case: Case) -> Task {
    let config = RepairSection {
        fast_check: vec!["check".into()],
        model: Some(ModelRepairSection::default()),
        ..RepairSection::default()
    }
    .config("acme/shop")
    .unwrap();
    Task {
        repo: "acme/shop".into(),
        number: 7,
        head: "h1".into(),
        branch: "fix/login".into(),
        base: "main".into(),
        default_branch: "main".into(),
        project: None,
        config,
        case,
        logs: vec![],
        threads: vec![],
        claim_first: false,
        proposal: false,
    }
}

fn failed(stage: &'static str, why: &str) -> ModelOutcome {
    ModelOutcome::Failed {
        stage,
        why: why.into(),
    }
}

#[test]
fn an_outcome_is_one_of_a_few_labels() {
    let cases = [
        (ModelOutcome::Pushed { commit: "c".into() }, "pushed"),
        (failed("fast check", "exit 1"), "check_failed"),
        (failed("paths", "the model changed nothing"), "no_change"),
        (
            failed("paths", "the change touches paths it may not: a"),
            "refused",
        ),
        (failed("model", "timed out after 900 s"), "timed_out"),
        (
            failed("job", "the Job did not finish within 1020 s"),
            "timed_out",
        ),
        (
            failed("model", "the model did not say it was done"),
            "failed",
        ),
        (failed("checkout", "dubious ownership"), "not_started"),
        (failed("merge", "x"), "not_started"),
        (failed("commit", "x"), "failed"),
        (ModelOutcome::Unresolved { why: "no".into() }, "unresolved"),
        (
            ModelOutcome::UsageLimit {
                until: T,
                read: true,
            },
            "usage_limit",
        ),
        (
            ModelOutcome::Unauthenticated { why: "x".into() },
            "unauthenticated",
        ),
    ];
    for (o, want) in cases {
        assert_eq!(outcome(&o), want, "{o:?}");
    }
}

#[test]
fn a_record_carries_the_model_s_usage_and_cost_when_it_reported() {
    let report = ModelReport {
        model: "claude-haiku-5-5".into(),
        cost_usd: 0.04,
        usage: Usage {
            input: 2000,
            output: 1000,
            cache_read: 120_000,
            cache_write: 7000,
        },
        ..ModelReport::default()
    };
    let a = ModelAttempt {
        outcome: ModelOutcome::Pushed { commit: "c".into() },
        files: vec![],
        check: None,
        report: Some(report.clone()),
        answers: vec![],
    };
    let r = record_of(&task(Case::RedChecks), &a);
    assert_eq!(
        (r.repo.as_str(), r.number, r.head.as_str(), r.case.as_str()),
        ("acme/shop", 7, "h1", "red")
    );
    assert_eq!(
        (r.model.as_str(), r.outcome.as_str()),
        ("claude-haiku-5-5", "pushed")
    );
    assert_eq!(r.usage, report.usage);
    assert_eq!(r.cost_usd, Some(0.04));
    // Without a report: no tokens, no cost, and the configured model.
    let a = ModelAttempt {
        outcome: failed("checkout", "x"),
        report: None,
        ..a
    };
    let r = record_of(&task(Case::Conflict), &a);
    assert_eq!(r.case, "conflict");
    assert_eq!(r.usage, Usage::default());
    assert_eq!(r.cost_usd, None);
    assert_eq!(r.model, task(Case::Conflict).config.model.unwrap().model);
}

fn rec(at: Time, outcome: &str, tokens: u64, cost: Option<f64>) -> RepairRecord {
    RepairRecord {
        at,
        repo: "acme/shop".into(),
        number: 7,
        url: "https://forge.example.com/acme/shop/pull/7".into(),
        head: "h1".into(),
        case: "conflict".into(),
        model: "claude-haiku-5-5".into(),
        outcome: outcome.into(),
        seconds: 60,
        usage: Usage {
            input: tokens,
            ..Usage::default()
        },
        cost_usd: cost,
    }
}

#[test]
fn a_record_is_one_line_of_json_and_a_line_that_cannot_be_read_is_left_out() {
    let r = rec(T, "pushed", 10, Some(0.5));
    let line = line_of(&r);
    assert!(!line.contains('\n'));
    let lines = vec![line, "{torn".into(), String::new()];
    assert_eq!(parse_lines(&lines), vec![r]);
}

#[test]
fn totals_count_the_last_day_and_the_last_week() {
    let records = [
        rec(T - 8 * DAY, "pushed", 1000, Some(9.0)),
        rec(T - 3 * DAY, "check_failed", 100, Some(1.0)),
        rec(T - 3600, "pushed", 10, Some(0.25)),
        rec(T - 60, "not_started", 0, None),
    ];
    let t = totals(&records, T);
    assert_eq!((t.day.runs, t.day.tokens, t.day.pushed), (2, 10, 1));
    assert!((t.day.cost_usd - 0.25).abs() < 1e-9);
    assert_eq!((t.week.runs, t.week.tokens, t.week.pushed), (3, 110, 1));
    assert!((t.week.cost_usd - 1.25).abs() < 1e-9);
    // A run that never started spends nothing of the daily limit.
    assert_eq!(t.day.spent, 1);
}

#[test]
fn the_rows_show_the_latest_first_with_a_link_tokens_and_cost() {
    let mut records = vec![rec(T - 60, "pushed", 2000, Some(0.04))];
    records.push(RepairRecord {
        url: "javascript:alert(1)".into(),
        model: "<b>".into(),
        ..rec(T, "check_failed", 5, None)
    });
    let rows = rows(&records, 10);
    assert_eq!(rows.len(), 2);
    // Latest first; an address that is not http(s) is not a link; everything is escaped.
    assert!(
        rows[0].iter().all(|c| !c.contains("javascript:")),
        "{:?}",
        rows[0]
    );
    assert!(rows[0].iter().any(|c| c.contains("&lt;b&gt;")));
    assert!(rows[0].iter().any(|c| c == "unknown"), "{:?}", rows[0]);
    assert!(
        rows[1]
            .iter()
            .any(|c| c.contains("href=\"https://forge.example.com/acme/shop/pull/7\"")),
        "{:?}",
        rows[1]
    );
    assert!(
        rows[1].iter().any(|c| c.contains("$0.0400")),
        "{:?}",
        rows[1]
    );
    assert!(rows[1].iter().any(|c| c.contains("2000")), "{:?}", rows[1]);
    assert_eq!(super::rows(&records, 1).len(), 1);
}

#[test]
fn the_release_comment_says_what_the_attempt_came_to() {
    let pushed = ModelOutcome::Pushed {
        commit: "0123456789abcdef".into(),
    };
    assert_eq!(said(&pushed), "pushed 0123456");
    assert_eq!(
        said(&failed("fast check", "exit 1")),
        "nothing was pushed: check_failed"
    );
    assert_eq!(
        said(&failed("model", "timed out after 900 s")),
        "nothing was pushed: timed_out"
    );
}

#[test]
fn the_page_shows_the_spend_against_the_limits_and_each_switched_off_repository() {
    use crate::model_access::Usd;
    let day = Window {
        tokens: 40,
        cost_usd: 0.5,
        ..Window::default()
    };
    let off = std::collections::BTreeSet::new();
    assert!(limit_lines(&day, (None, None), &off, &[], 0).is_empty());
    let l = limit_lines(&day, (Some(100), Some(Usd(2_000_000))), &off, &[], 0);
    assert_eq!(l.len(), 1);
    assert!(
        l[0].contains("40 of 100 tokens") && l[0].contains("$0.5000 of $2.0000"),
        "{l:?}"
    );
    assert!(!l[0].contains("reached"), "{l:?}");
    let l = limit_lines(&day, (Some(40), None), &off, &[], 0);
    assert!(
        l[0].contains("reached") && l[0].contains("no limit"),
        "{l:?}"
    );
    let off = ["acme/shop".to_string()].into();
    let rec = RepairRecord {
        repo: "acme/shop".into(),
        outcome: "failed".into(),
        ..RepairRecord::default()
    };
    let l = limit_lines(&day, (None, None), &off, &[rec.clone(), rec], 0);
    assert!(
        l[0].contains("acme/shop") && l[0].contains("last 2 attempts"),
        "{l:?}"
    );
}
