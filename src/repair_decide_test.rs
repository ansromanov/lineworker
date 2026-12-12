use super::*;
use crate::model::Repair;
use crate::model::tests::pull;

const T: Time = 1_800_000_000;

fn config() -> RepairConfig {
    RepairSection {
        regenerable: vec!["Cargo.lock".into(), "docs/*/index.md".into()],
        regenerate: vec!["cargo".into(), "generate-lockfile".into()],
        fast_check: vec!["cargo".into(), "check".into()],
        ..RepairSection::default()
    }
    .config("acme/shop")
    .unwrap()
}

fn repair(at: Time, from: &str, pushed: Option<&str>, why: Option<&str>) -> Repair {
    Repair {
        at,
        from_head: from.into(),
        pushed_head: pushed.map(str::to_string),
        why: why.map(str::to_string),
    }
}

const FACTS: RepoFacts<'static> = RepoFacts {
    name: "acme/shop",
    default_branch: "main",
    repairs_today: 0,
};

#[test]
fn the_section_needs_all_three_commands_and_fills_the_defaults() {
    let c = config();
    assert_eq!(
        (
            c.attempts_per_head,
            c.per_pull_per_day,
            c.per_day,
            c.timeout_secs
        ),
        (2, 3, 10, 600)
    );
    for broken in [
        RepairSection {
            regenerate: vec!["x".into()],
            fast_check: vec!["y".into()],
            ..RepairSection::default()
        },
        RepairSection {
            regenerable: vec!["Cargo.lock".into()],
            regenerate: vec!["".into()],
            fast_check: vec!["y".into()],
            ..RepairSection::default()
        },
        RepairSection {
            regenerable: vec!["Cargo.lock".into()],
            regenerate: vec!["x".into()],
            ..RepairSection::default()
        },
        RepairSection {
            regenerable: vec!["Cargo.lock".into()],
            regenerate: vec!["x".into()],
            fast_check: vec!["y".into()],
            attempts_per_head: Some(0),
            ..RepairSection::default()
        },
    ] {
        let e = broken.config("acme/shop").unwrap_err();
        assert!(e.contains("acme/shop"), "{e}");
    }
}

#[test]
fn regenerable_files_are_globs_over_the_whole_path() {
    let c = config();
    assert!(c.regenerable("Cargo.lock"));
    assert!(c.regenerable("docs/book/index.md"));
    assert!(!c.regenerable("sub/Cargo.lock"));
    assert!(!c.regenerable("src/main.rs"));
}

#[test]
fn branch_names_git_could_misread_are_refused() {
    for good in ["fix/login", "feat/a-b_c.1", "main"] {
        assert!(safe_branch(good), "{good}");
    }
    for bad in [
        "", "-f", "+main", "a:b", "a..b", "a b", "x.lock", "a@{1}", "/a", "a/", "a~1", "a^", "a*",
        "a\\b",
    ] {
        assert!(!safe_branch(bad), "{bad:?}");
    }
}

/// One row: what is changed from a plain conflicting pull request of the repository, and the
/// decision.
struct Row {
    name: &'static str,
    change: fn(&mut PullRequest, &mut RepoFacts<'static>, &mut Option<&'static str>),
    config: bool,
    want: RepairDecision,
}

#[test]
fn the_decision_enforces_every_safety_rule() {
    use RepairDecision::{Repair as R, Skip as S};
    let rows = [
        Row {
            name: "a plain pull request of the repository",
            change: |_, _, _| {},
            config: true,
            want: R,
        },
        Row {
            name: "no configuration",
            change: |_, _, _| {},
            config: false,
            want: S(Skip::Off),
        },
        Row {
            name: "the head branch is the default branch",
            change: |pr, _, _| {
                pr.head_branch = "main".into();
                pr.base_branch = "release".into();
            },
            config: true,
            want: S(Skip::ProtectedBranch),
        },
        Row {
            name: "the head branch is the base",
            change: |pr, _, _| {
                pr.head_branch = "release".into();
                pr.base_branch = "release".into();
            },
            config: true,
            want: S(Skip::ProtectedBranch),
        },
        Row {
            name: "the base is unknown",
            change: |pr, _, _| pr.base_branch = String::new(),
            config: true,
            want: S(Skip::ProtectedBranch),
        },
        Row {
            name: "a fork",
            change: |pr, _, _| pr.head_repo = Some("someone/shop".into()),
            config: true,
            want: S(Skip::Fork),
        },
        Row {
            name: "a deleted fork",
            change: |pr, _, _| pr.head_repo = None,
            config: true,
            want: S(Skip::Fork),
        },
        Row {
            name: "a branch name that is an option",
            change: |pr, _, _| pr.head_branch = "--upload-pack=x".into(),
            config: true,
            want: S(Skip::BadBranchName),
        },
        Row {
            name: "a live working session",
            change: |_, _, s| *s = Some("handle-1"),
            config: true,
            want: S(Skip::LiveSession),
        },
        Row {
            name: "pushed from this head already",
            change: |pr, _, _| {
                pr.history
                    .repairs
                    .push(repair(T - 60, "h1", Some("h2"), None))
            },
            config: true,
            want: S(Skip::AlreadyPushed),
        },
        Row {
            name: "a conflict outside the regenerable files on this head",
            change: |pr, _, _| {
                pr.history
                    .repairs
                    .push(repair(T - 60, "h1", None, Some("unfit")))
            },
            config: true,
            want: S(Skip::Unfit),
        },
        Row {
            name: "handed to a person at this head",
            change: |pr, _, _| {
                pr.history.handed.push(crate::model::Handed {
                    head: "h1".into(),
                    class: Some("conflict".into()),
                })
            },
            config: true,
            want: S(Skip::Handed),
        },
        Row {
            name: "handed to a person at this head in another class",
            change: |pr, _, _| {
                pr.history.handed.push(crate::model::Handed {
                    head: "h1".into(),
                    class: Some("red".into()),
                })
            },
            config: true,
            want: R,
        },
        Row {
            name: "one failed attempt on this head: one more",
            change: |pr, _, _| pr.history.repairs.push(repair(T - 60, "h1", None, None)),
            config: true,
            want: R,
        },
        Row {
            name: "two failed attempts on this head",
            change: |pr, _, _| {
                pr.history.repairs.push(repair(T - 60, "h1", None, None));
                pr.history.repairs.push(repair(T - 30, "h1", None, None));
            },
            config: true,
            want: S(Skip::AttemptsSpent),
        },
        Row {
            name: "three repairs of the pull request today",
            change: |pr, _, _| {
                for h in ["a", "b", "c"] {
                    pr.history.repairs.push(repair(T - 600, h, Some("x"), None));
                }
            },
            config: true,
            want: S(Skip::PullBudgetSpent),
        },
        Row {
            name: "three repairs of the pull request yesterday",
            change: |pr, _, _| {
                for h in ["a", "b", "c"] {
                    pr.history.repairs.push(repair(T - DAY, h, Some("x"), None));
                }
            },
            config: true,
            want: R,
        },
        Row {
            name: "the repository's repairs of the day are spent",
            change: |_, facts, _| facts.repairs_today = 10,
            config: true,
            want: S(Skip::DayBudgetSpent),
        },
    ];
    let c = config();
    for row in rows {
        let mut pr = pull(T);
        let mut facts = FACTS;
        let mut session = None;
        (row.change)(&mut pr, &mut facts, &mut session);
        let got = repair_decision(
            &pr,
            row.config.then_some(&c),
            &pr.history,
            session,
            T,
            &facts,
        );
        assert_eq!(got, row.want, "{}", row.name);
    }
}

#[test]
fn repairs_of_the_day_are_counted_over_every_pull_request() {
    let mut a = pull(T);
    a.history.repairs = vec![repair(T - 60, "x", None, None)];
    let mut b = pull(T);
    b.history.repairs = vec![
        repair(T - 120, "y", Some("z"), None),
        repair(T - DAY, "w", None, None),
    ];
    assert_eq!(repairs_today(&[a, b], T), 2);
}

#[test]
fn repair_on_gitea_stays_off_until_the_repository_allows_it() {
    let mut c = config();
    c.on_gitea = true;
    let pr = pull(T);
    let decide = |c: &RepairConfig| repair_decision(&pr, Some(c), &pr.history, None, T, &FACTS);
    assert_eq!(decide(&c), RepairDecision::Skip(Skip::GiteaUnverified));
    c.allow_gitea = true;
    assert_eq!(decide(&c), RepairDecision::Repair);
    // GitHub needs nothing.
    assert_eq!(decide(&config()), RepairDecision::Repair);
}
