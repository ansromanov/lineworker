//! `lineworker scan`: what lineworker would do about each open pull request, without doing
//! it.

use std::fmt::Write;

use crate::classify::{Class, SkipReason, State, bot_threads, classify};
use crate::decide::{Action, Config, Decision, HandReason, WaitReason, decide};
use crate::forge::{Forge, Snapshot};
use crate::infra;
use crate::mainline::{MainState, RedReason, assess, read_files};
use crate::model::{CheckState, PullRequest, Time};
use crate::time::{clock, human};

/// Reads `repo` through `forge` and reports; the only place the scan touches the network.
pub fn run(forge: &dyn Forge, repo: &str, now: Time, config: &Config) -> Result<String, String> {
    prepare(forge, repo, config).map(|s| report(&s, now, config))
}

/// Reads `repo` through `forge` with what the decisions need beyond the snapshot: the files of
/// possible bypass merges and which failed checks are the infrastructure's.
pub fn prepare(forge: &dyn Forge, repo: &str, config: &Config) -> Result<Snapshot, String> {
    if repo.split('/').count() != 2 || repo.split('/').any(str::is_empty) {
        return Err(format!("the repository is OWNER/REPO, not {repo:?}"));
    }
    let mut snapshot = forge.snapshot(repo)?;
    read_files(&mut snapshot.main.commits, &config.direct_pushes, |sha| {
        forge.commit_files(repo, sha)
    });
    infra::mark(
        &mut snapshot.pulls,
        &config.infrastructure,
        &config.rules,
        |check| forge.check_log(repo, check),
    );
    if let Some(label) = &config.queue_label {
        crate::label_queue::apply(&mut snapshot, label);
    }
    Ok(snapshot)
}

/// The report of a scan, for people.
pub fn report(snapshot: &Snapshot, now: Time, config: &Config) -> String {
    let main = assess(&snapshot.main, &config.direct_pushes);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} · default branch {}: {}",
        snapshot.repo,
        snapshot.default_branch,
        main_line(&main)
    );
    if !main.bypass_merges.is_empty() {
        let shas: Vec<&str> = main.bypass_merges.iter().map(|s| short(s)).collect();
        let _ = writeln!(
            out,
            "  commits that did not come from a pull request: {}",
            shas.join(", ")
        );
    }
    if let (Some(since), Some(head)) = (main.head_red_since, snapshot.main.commits.last()) {
        let _ = writeln!(
            out,
            "  newest commit {} is red for {}: {}",
            short(&head.sha),
            human(now - since),
            main.head_failed.join(", ")
        );
    }
    for warning in &snapshot.warnings {
        let _ = writeln!(out, "  warning: {warning}");
    }
    if snapshot.pulls.is_empty() {
        let _ = writeln!(out, "no open pull requests");
    }
    for pr in &snapshot.pulls {
        let decision = decide(pr, &main, now, config);
        let since = match classify(pr, &config.rules) {
            State::Stuck { since, .. } => Some(since),
            _ => None,
        };
        let _ = writeln!(out, "#{} {}", pr.number, pr.title);
        let line = match offered_until(pr, &decision, now, config) {
            Some((class, until, for_push)) => format!(
                "{} for {} → {} until {}",
                class_name(class),
                human(now - since.unwrap_or(now)),
                if for_push {
                    "waiting for a push"
                } else {
                    "offered to developers"
                },
                clock(until)
            ),
            None => describe(&decision, since, now),
        };
        let _ = writeln!(out, "  {line}");
        if let Some(detail) = detail(pr, config) {
            let _ = writeln!(out, "  {detail}");
        }
    }
    out
}

/// Until when a stuck pull request that lineworker would act on is offered to the project's
/// developers (its offer's record and `offer_secs`), if it is, with its class and whether the
/// wait is the quiet time for a push (`handover_after_secs`) rather than the offer's grace.
fn offered_until(
    pr: &PullRequest,
    decision: &Decision,
    now: Time,
    config: &Config,
) -> Option<(Class, Time, bool)> {
    if !matches!(decision, Decision::Act(_) | Decision::HandToOwner { .. }) {
        return None;
    }
    let State::Stuck { class, .. } = classify(pr, &config.rules) else {
        return None;
    };
    match crate::decide::before_handover(pr, class, now, config) {
        crate::decide::BeforeHandover::Wait { until, for_push } => Some((class, until, for_push)),
        _ => None,
    }
}

/// What makes a stuck pull request's class concrete: the failed checks, the open threads.
fn detail(pr: &PullRequest, config: &Config) -> Option<String> {
    match classify(pr, &config.rules) {
        State::Stuck {
            class: Class::Red, ..
        } => {
            let failed: Vec<&str> = pr
                .checks
                .iter()
                .filter(|c| c.required && c.state == CheckState::Failure)
                .map(|c| c.name.as_str())
                .collect();
            Some(format!("failed: {}", failed.join(", ")))
        }
        State::Stuck {
            class: Class::UnresolvedThreads,
            ..
        } => {
            let threads = bot_threads(pr, &config.rules);
            let mut authors: Vec<&str> = threads.iter().map(|t| t.author.as_str()).collect();
            authors.dedup();
            Some(format!(
                "{} unresolved review threads of {}",
                threads.len(),
                authors.join(", ")
            ))
        }
        _ => None,
    }
}

fn main_line(main: &MainState) -> String {
    match &main.red {
        None => "green".into(),
        Some(red) => {
            let why = match red.reason {
                RedReason::SameFailureAcrossBatches => "different batches failed the same way",
                RedReason::ScheduledRunFailed => "the scheduled run failed",
            };
            match &red.failure {
                Some(f) => format!(
                    "RED since {} ({why}: {}, {})",
                    clock(red.since),
                    f.job,
                    f.first_error
                ),
                None => format!("RED since {} ({why})", clock(red.since)),
            }
        }
    }
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

pub fn class_name(class: Class) -> &'static str {
    match class {
        Class::Conflict => "conflict",
        Class::RemovedFromQueue => "removed from the queue",
        Class::Red => "red",
        Class::NotQueued => "green, not queued",
        Class::UnresolvedThreads => "green, blocked by unresolved review threads",
        Class::NotReviewed => "green, not reviewed by its author",
        Class::AwaitingReview => "blocked by the missing code-review marker",
    }
}

/// One line about a decision: what is wrong, for how long, and what lineworker would do.
pub fn describe(decision: &Decision, since: Option<Time>, now: Time) -> String {
    let for_how_long = |class: Class| match since {
        Some(s) => format!("{} for {}", class_name(class), human(now - s)),
        None => class_name(class).to_string(),
    };
    match decision {
        Decision::Skip(reason) => format!(
            "skipped: {}",
            match reason {
                SkipReason::Draft => "draft".to_string(),
                SkipReason::WorkInProgress => "not ready (title)".to_string(),
                SkipReason::ChangesRequested => "changes requested".to_string(),
                SkipReason::Label(l) => format!("label {l:?}"),
            }
        ),
        Decision::Nothing => "moving: nothing to do".into(),
        Decision::AwaitingReview { target } => format!(
            "awaiting review: notify {:?}; fallback {:?}",
            target,
            crate::awaiting_review::FALLBACK
        ),
        Decision::Wait { class, until, why } => {
            let why = match why {
                WaitReason::TooRecent => "not stuck long enough yet".to_string(),
                WaitReason::AuthorNotified => "its author's session was told".to_string(),
                WaitReason::MainIsRed { explained: true } => {
                    "the default branch is red and fails the same way".to_string()
                }
                WaitReason::MainIsRed { explained: false } => {
                    "the default branch is red".to_string()
                }
            };
            match until {
                Some(t) => format!(
                    "{}; waiting: {why} (until {})",
                    for_how_long(*class),
                    clock(*t)
                ),
                None => format!("{}; waiting: {why}", for_how_long(*class)),
            }
        }
        Decision::Act(action) => {
            let (class, what) = match action {
                Action::NotifyAuthor { class, .. } => {
                    (Some(*class), "tell its author's session".to_string())
                }
                Action::Queue => (None, "put it into the merge queue".to_string()),
                Action::RerunInfrastructure { checks } => (
                    None,
                    format!(
                        "rerun {} once",
                        checks
                            .iter()
                            .map(|c| format!("{c:?}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                ),
                Action::RepairConflict => {
                    (Some(Class::Conflict), "repair the conflict".to_string())
                }
                Action::RepairFailure { class } => (Some(*class), "repair the failure".to_string()),
            };
            match class {
                Some(c) => format!("{} → would {what}", for_how_long(c)),
                None => format!("→ would {what}"),
            }
        }
        Decision::HandToOwner { class, why } => format!(
            "{} → would hand it to a person ({})",
            for_how_long(*class),
            match why {
                HandReason::RepairFailed => "a repair from this head did not fix it",
                HandReason::BudgetSpent => "the repairs of the day are spent",
                HandReason::NoAutomaticFix => "lineworker cannot fix this itself yet",
                HandReason::LogUnreadable => "lineworker could not read the failed check's log",
                HandReason::TooManyFailures => "too many failed checks to repair automatically",
                HandReason::ModelDeclined => "the model repair did not take it",
                HandReason::RepairsOff => "model repair is switched off for this repository",
            }
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mainline::MainInput;
    use crate::model::Queue;
    use crate::model::tests::pull;

    const T: Time = 1_800_000_000;

    #[test]
    fn a_report_says_what_would_happen() {
        let mut queued = pull(T);
        queued.number = 1;
        let mut waiting = pull(T);
        waiting.number = 2;
        waiting.title = "feat: ready".into();
        waiting.queue = Queue::NotQueued;
        let mut draft = pull(T);
        draft.number = 3;
        draft.draft = true;
        let snapshot = Snapshot {
            repo: "acme/shop".into(),
            default_branch: "main".into(),
            pulls: vec![queued, waiting, draft],
            main: MainInput::default(),
            can_queue: true,
            warnings: vec![],
        };
        let out = report(&snapshot, T + 7200, &Config::default());
        assert!(
            out.starts_with("acme/shop · default branch main: green\n"),
            "{out}"
        );
        assert!(
            out.contains("#1 fix: something\n  moving: nothing to do"),
            "{out}"
        );
        assert!(
            out.contains("#2 feat: ready\n  → would put it into the merge queue"),
            "{out}"
        );
        assert!(out.contains("#3 fix: something\n  skipped: draft"), "{out}");
    }

    struct Fake(Result<Snapshot, String>);

    impl Forge for Fake {
        fn snapshot(&self, _repo: &str) -> Result<Snapshot, String> {
            self.0.clone()
        }

        fn commit_files(&self, _repo: &str, sha: &str) -> Option<Vec<String>> {
            (sha == "docs1").then(|| vec!["README.md".to_string()])
        }

        fn check_log(&self, _repo: &str, check: &crate::model::Check) -> Option<String> {
            (check.log_ref.as_deref() == Some("41"))
                .then(|| "Error: The runner has received a shutdown signal.".to_string())
        }
    }

    #[test]
    fn an_infrastructure_failure_found_in_the_log_would_be_rerun() {
        use crate::model::CheckState;
        use crate::model::tests::check;
        let mut pr = pull(T);
        pr.queue = Queue::NotQueued;
        let mut lost = check("test", CheckState::Failure, Some(T + 100));
        lost.duration = Some(600);
        lost.log_ref = Some("41".into());
        let mut real = lost.clone();
        real.log_ref = Some("42".into());
        pr.checks = vec![lost];
        let mut other = pr.clone();
        other.number = 8;
        other.checks = vec![real];
        let snapshot = Snapshot {
            repo: "acme/shop".into(),
            default_branch: "main".into(),
            pulls: vec![pr, other],
            main: MainInput::default(),
            can_queue: true,
            warnings: vec![],
        };
        let out = run(
            &Fake(Ok(snapshot)),
            "acme/shop",
            T + 7200,
            &Config::default(),
        )
        .unwrap();
        assert!(
            out.contains("#7 fix: something\n  → would rerun \"test\" once"),
            "{out}"
        );
        assert!(out.contains("#8 fix: something\n  red for"), "{out}");
    }

    #[test]
    fn expected_direct_pushes_and_documentation_are_not_reported_as_bypass_merges() {
        use crate::mainline::MainCommit;
        let pushed = |sha: &str, author: &str| MainCommit {
            sha: sha.into(),
            at: T,
            subject: "chore: something".into(),
            authors: vec![author.into()],
            via_queue: false,
            touches_code: None,
        };
        let snapshot = Snapshot {
            repo: "acme/deploy".into(),
            default_branch: "main".into(),
            pulls: vec![],
            main: MainInput {
                commits: vec![
                    pushed("flux111", "fluxcdbot"),
                    pushed("docs1", "ann"),
                    pushed("code111", "ann"),
                ],
                ..Default::default()
            },
            can_queue: true,
            warnings: vec![],
        };
        let mut config = Config::default();
        config.direct_pushes.authors = vec!["fluxcdbot".into()];
        let out = run(&Fake(Ok(snapshot)), "acme/deploy", T, &config).unwrap();
        assert!(
            out.contains("commits that did not come from a pull request: code111\n"),
            "{out}"
        );
    }

    #[test]
    fn a_scan_reads_through_any_forge() {
        let snapshot = Snapshot {
            repo: "acme/shop".into(),
            default_branch: "main".into(),
            pulls: vec![],
            main: MainInput::default(),
            can_queue: true,
            warnings: vec![],
        };
        let out = run(&Fake(Ok(snapshot)), "acme/shop", T, &Config::default()).unwrap();
        assert!(out.contains("no open pull requests"), "{out}");
        let down = Fake(Err("HTTP 500".into()));
        assert_eq!(
            run(&down, "acme/shop", T, &Config::default()),
            Err("HTTP 500".into())
        );
        assert!(
            run(&down, "shop", T, &Config::default())
                .unwrap_err()
                .contains("OWNER/REPO")
        );
    }

    #[test]
    fn a_pull_request_offered_to_the_developers_says_until_when() {
        let mut pr = pull(T);
        pr.review_threads = vec![crate::model::ReviewThread {
            author: "review-bot".into(),
            resolved: false,
            created_at: None,
            ..Default::default()
        }];
        pr.history.offered.push(crate::model::Offered {
            head: "h1".into(),
            class: "threads".into(),
            at: T + 1200,
            went: crate::model::OfferWent::Developers,
        });
        let mut config = Config {
            notify: Some(crate::decide::NotifyTo {
                project: "shop".into(),
                repo: "acme/shop".into(),
            }),
            offer_secs: Some(3600),
            ..Config::default()
        };
        config.rules.review_bots = vec!["review-bot".into()];
        let snapshot = crate::forge::Snapshot {
            repo: "acme/shop".into(),
            default_branch: "main".into(),
            pulls: vec![pr],
            main: MainInput::default(),
            can_queue: true,
            warnings: vec![],
        };
        let out = report(&snapshot, T + 1800, &config);
        assert!(
            out.contains(&format!(
                "offered to developers until {}",
                clock(T + 1200 + 3600)
            )),
            "{out}"
        );
        assert!(!out.contains("would hand it to a person"), "{out}");
        // Once the grace is over it says the hand-over again.
        let out = report(&snapshot, T + 1200 + 3600, &config);
        assert!(out.contains("would hand it to a person"), "{out}");
        // With a quiet time it waits for a push after the grace, and says so.
        let quiet = Config {
            handover_after_secs: Some(4 * 3600),
            ..config.clone()
        };
        let out = report(&snapshot, T + 1200 + 3600, &quiet);
        assert!(
            out.contains(&format!(
                "waiting for a push until {}",
                clock(T + 1200 + 4 * 3600)
            )),
            "{out}"
        );
        assert!(!out.contains("offered to developers"), "{out}");
        // An action lineworker cannot take here (a conflict without a model) is handed over
        // too, so it is offered first and says so as well.
        let mut conflict = pull(T);
        conflict.mergeable = crate::model::Mergeable::Conflict;
        conflict.history.offered.push(crate::model::Offered {
            head: "h1".into(),
            class: "conflict".into(),
            at: T + 1200,
            went: crate::model::OfferWent::Developers,
        });
        let snapshot = crate::forge::Snapshot {
            pulls: vec![conflict],
            ..snapshot
        };
        let out = report(&snapshot, T + 1800, &config);
        assert!(
            out.contains(&format!(
                "conflict for 30 min → offered to developers until {}",
                clock(T + 4800)
            )),
            "{out}"
        );
    }

    #[test]
    fn waits_say_until_when() {
        let d = Decision::Wait {
            class: Class::Conflict,
            until: Some(T + 600),
            why: WaitReason::TooRecent,
        };
        assert_eq!(
            describe(&d, Some(T), T + 300),
            format!(
                "conflict for 5 min; waiting: not stuck long enough yet (until {})",
                clock(T + 600)
            )
        );
    }

    #[test]
    fn a_report_names_failed_checks_open_threads_and_a_red_newest_commit() {
        use crate::mainline::MainCommit;
        use crate::model::tests::check;
        use crate::model::{CheckState, ReviewThread};
        let mut red = pull(T);
        red.number = 1;
        red.checks = vec![
            check("test", CheckState::Failure, Some(T + 100)),
            check("lint", CheckState::Failure, Some(T + 100)),
        ];
        let mut threads = pull(T);
        threads.number = 2;
        threads.review_threads = vec![
            ReviewThread {
                author: "kilo-code-bot".into(),
                resolved: false,
                created_at: None,
                ..Default::default()
            };
            3
        ];
        let snapshot = Snapshot {
            repo: "acme/shop".into(),
            default_branch: "main".into(),
            pulls: vec![red, threads],
            main: MainInput {
                commits: vec![MainCommit {
                    sha: "abcdef123".into(),
                    at: T,
                    subject: "fix: x (#3)".into(),
                    authors: vec![],
                    via_queue: true,
                    touches_code: Some(true),
                }],
                head_checks: vec![check("test", CheckState::Failure, Some(T))],
                ..Default::default()
            },
            can_queue: true,
            warnings: vec!["#9: threads".into()],
        };
        let mut config = Config::default();
        config.rules.review_bots = vec!["kilo-code-bot".into(), "other-bot".into()];
        let out = report(&snapshot, T + 7200, &config);
        assert!(
            out.contains("  newest commit abcdef1 is red for 2 h: test\n"),
            "{out}"
        );
        assert!(out.contains("  warning: #9: threads\n"), "{out}");
        assert!(out.contains("#1 fix: something\n  red for"), "{out}");
        assert!(out.contains("\n  failed: test, lint\n"), "{out}");
        assert!(
            out.contains("#2 fix: something\n  green, blocked by unresolved review threads for"),
            "{out}"
        );
        assert!(
            out.contains("\n  3 unresolved review threads of kilo-code-bot\n"),
            "{out}"
        );
    }
}
