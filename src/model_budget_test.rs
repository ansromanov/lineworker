use super::*;
use crate::model_repair_decide::ModelRepairSection;
use crate::repair_decide::RepairSection;
use crate::store::{MemoryStore, Store};

const T: Time = 1_800_000_000;

fn rec(repo: &str, outcome: &str, ago: Time, tokens: u64, cost: f64) -> RepairRecord {
    RepairRecord {
        at: T - ago,
        repo: repo.into(),
        outcome: outcome.into(),
        usage: crate::model_usage::Usage {
            input: tokens,
            ..Default::default()
        },
        cost_usd: Some(cost),
        ..RepairRecord::default()
    }
}

#[test]
fn a_spend_limit_stops_at_or_above_it_and_unset_means_none() {
    let day = Window {
        tokens: 1000,
        cost_usd: 2.5,
        ..Window::default()
    };
    // (tokens limit, cost limit in micro-dollars, spent)
    let table = [
        (None, None, false),
        (Some(1001), None, false),
        (Some(1000), None, true),
        (Some(1), None, true),
        (None, Some(2_500_001), false),
        (None, Some(2_500_000), true),
        (Some(5000), Some(2_000_000), true),
        (Some(1000), Some(9_000_000), true),
        (Some(5000), Some(9_000_000), false),
    ];
    for (t, c, want) in table {
        assert_eq!(spent(t, c.map(Usd), &day), want, "{t:?} {c:?}");
    }
}

#[test]
fn the_streak_counts_the_latest_attempts_of_one_repository_that_pushed_nothing() {
    let r = |repo, outcome| rec(repo, outcome, 0, 0, 0.0);
    let table: Vec<(Vec<RepairRecord>, usize)> = vec![
        (vec![], 0),
        (vec![r("a/b", "failed"), r("a/b", "no_change")], 2),
        // A push ends the streak; older failures do not count.
        (
            vec![r("a/b", "failed"), r("a/b", "pushed"), r("a/b", "failed")],
            1,
        ),
        (vec![r("a/b", "failed"), r("a/b", "pushed")], 0),
        // Another repository's records are not this one's.
        (
            vec![
                r("a/b", "failed"),
                r("c/d", "pushed"),
                r("a/b", "timed_out"),
            ],
            2,
        ),
        // Attempts that did not judge the model neither count nor end the streak.
        (
            vec![
                r("a/b", "failed"),
                r("a/b", "not_started"),
                r("a/b", "usage_limit"),
                r("a/b", "superseded"),
                r("a/b", "unauthenticated"),
                r("a/b", "unresolved"),
            ],
            2,
        ),
        (vec![r("a/b", "failed"), r("a/b", "answered")], 0),
    ];
    for (records, want) in table {
        assert_eq!(failure_streak(&records, "A/b", T), want, "{records:?}");
    }
}

#[test]
fn the_breaker_opens_at_n_and_zero_turns_it_off() {
    assert!(!breaker_open(3, 2));
    assert!(breaker_open(3, 3));
    assert!(breaker_open(3, 9));
    assert!(!breaker_open(0, 99));
}

fn repair(f: impl FnOnce(&mut crate::model_access::ModelSection, &mut usize)) -> RepairConfig {
    let mut c = RepairSection {
        fast_check: vec!["check".into()],
        model: Some(ModelRepairSection::default()),
        ..RepairSection::default()
    }
    .config("a/b")
    .unwrap();
    let m = c.model.as_mut().unwrap();
    f(&mut m.access, &mut m.disable_after_failures);
    c
}

fn store(records: &[RepairRecord]) -> MemoryStore {
    let s = MemoryStore::default();
    for r in records {
        s.log_repair(&crate::repair_log::line_of(r)).unwrap();
    }
    s
}

struct Unreadable;
impl Store for Unreadable {
    fn record(&self, _: &str, _: Time) -> Result<(), String> {
        Ok(())
    }
    fn used(&self, _: &str, _: Time) -> Result<usize, String> {
        Ok(0)
    }
    fn repairs(&self) -> Result<Vec<String>, String> {
        Err("broken".into())
    }
}

#[test]
fn the_portfolio_of_a_repository_follows_the_log() {
    let fails = [
        rec("a/b", "failed", 30, 10, 0.1),
        rec("a/b", "failed", 20, 10, 0.1),
        rec("a/b", "failed", 10, 10, 0.1),
    ];
    // Three in a row: switched off (the default is 3), whatever the limits.
    let none = repair(|_, _| {});
    assert_eq!(
        portfolio_of(Some(&none), &store(&fails), T, "a/b"),
        Portfolio::Disabled
    );
    // Another repository is not affected; a pushed repair resets it.
    assert_eq!(
        portfolio_of(Some(&none), &store(&fails), T, "c/d"),
        Portfolio::Off
    );
    let mut fixed = fails.to_vec();
    fixed.push(rec("a/b", "pushed", 5, 10, 0.1));
    assert_eq!(
        portfolio_of(Some(&none), &store(&fixed), T, "a/b"),
        Portfolio::Off
    );
    // 0 turns the breaker off.
    let off = repair(|_, n| *n = 0);
    assert_eq!(
        portfolio_of(Some(&off), &store(&fails), T, "a/b"),
        Portfolio::Off
    );
    // A token limit: the last 24 hours only; spent holds as "the repairs of the day are spent".
    let tokens = repair(|a, n| {
        a.tokens_per_day = Some(30);
        *n = 0;
    });
    assert_eq!(
        portfolio_of(Some(&tokens), &store(&fails), T, "a/b"),
        Portfolio::Left(0)
    );
    let old = [rec("a/b", "failed", 90_000, 1000, 9.0)];
    assert_eq!(
        portfolio_of(Some(&tokens), &store(&old), T, "a/b"),
        Portfolio::Off
    );
    let cost = repair(|a, n| {
        a.cost_usd_per_day = Some(Usd(250_000));
        *n = 0;
    });
    assert_eq!(
        portfolio_of(Some(&cost), &store(&fails), T, "a/b"),
        Portfolio::Left(0)
    );
    // Fails closed: a log that cannot be read holds every run that depends on it.
    assert_eq!(
        portfolio_of(Some(&tokens), &Unreadable, T, "a/b"),
        Portfolio::Unreadable
    );
    assert_eq!(
        portfolio_of(Some(&none), &Unreadable, T, "a/b"),
        Portfolio::Unreadable
    );
    let nothing = repair(|_, n| *n = 0);
    assert_eq!(
        portfolio_of(Some(&nothing), &Unreadable, T, "a/b"),
        Portfolio::Off
    );
    assert_eq!(portfolio_of(None, &Unreadable, T, "a/b"), Portfolio::Off);
}

#[test]
fn attempts_older_than_a_day_do_not_keep_the_breaker_open() {
    let old = rec("a/b", "failed", 25 * 3600, 0, 0.0);
    let recent = rec("a/b", "failed", 3600, 0, 0.0);
    assert_eq!(
        failure_streak(&[old.clone(), old.clone(), old.clone()], "a/b", T),
        0
    );
    assert_eq!(failure_streak(&[old, recent], "a/b", T), 1);
}

#[test]
fn a_review_neither_extends_nor_ends_the_streak_of_failed_repairs() {
    let review = |outcome: &str| RepairRecord {
        case: "review".into(),
        ..rec("a/b", outcome, 10, 0, 0.0)
    };
    let failed = rec("a/b", "failed", 20, 0, 0.0);
    assert_eq!(
        failure_streak(
            &[failed.clone(), failed.clone(), review("answered")],
            "a/b",
            T
        ),
        2
    );
    assert_eq!(failure_streak(&[failed, review("failed")], "a/b", T), 1);
}
