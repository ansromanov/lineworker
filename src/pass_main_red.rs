//! Planning the opt-in red-default-branch notice and repair proposal.

use crate::decide::Config;
use crate::executor::Executor;
use crate::forge::{Forge, Snapshot};
use crate::mainline::MainState;
use crate::model::{PullRequest, Time};
use crate::model_repair_decide::Case;
use crate::notify::Notifier;
use crate::pass::Item;
use crate::repair::Task;
use crate::repair_decide::RepairConfig;
use crate::store::Store;

#[allow(clippy::too_many_arguments)]
pub fn append(
    forge: &dyn Forge,
    notifier: Option<&dyn Notifier>,
    snapshot: &Snapshot,
    main: &MainState,
    config: &Config,
    repair: Option<&RepairConfig>,
    now: Time,
    items: &mut Vec<Item>,
) {
    let head_sha = snapshot
        .main
        .commits
        .last()
        .map(|commit| commit.sha.as_str());
    let latest_ci_red =
        snapshot.main.latest_ci.as_ref().is_some_and(|run| {
            Some(run.head_sha.as_str()) == head_sha && run.conclusion == "failure"
        });
    let main_checks: Vec<_> = snapshot
        .main
        .head_checks
        .iter()
        .cloned()
        .map(|mut check| {
            if check.required && check.state == crate::model::CheckState::Failure {
                check.infrastructure = config.infrastructure.from_check(&check)
                    || check
                        .log_ref
                        .as_ref()
                        .and_then(|_| forge.check_log(&snapshot.repo, &check))
                        .is_some_and(|log| config.infrastructure.names(&log));
            }
            check
        })
        .collect();
    if config.main_red_enabled
        && let (Some(_), Some(to), true) = (notifier, &config.notify, latest_ci_red)
    {
        let notice = crate::notify::main_red(&snapshot.main, main, &snapshot.default_branch, to);
        let branch = notice
            .as_ref()
            .ok()
            .and_then(|notice| match &notice.to {
                crate::notify::To::Branch(branch) => Some(branch.clone()),
                crate::notify::To::Session(_) => None,
            })
            .unwrap_or_else(|| snapshot.default_branch.clone());
        let rerun_head = snapshot
            .main
            .commits
            .last()
            .map_or_else(String::new, |commit| commit.sha.clone());
        items.push(Item::MainRed {
            branch,
            notice: notice.clone().map(Box::new),
            rerun: main_checks
                .iter()
                .filter(|check| {
                    check.required
                        && check.state == crate::model::CheckState::Failure
                        && check.infrastructure
                })
                .filter_map(|check| {
                    check.log_ref.clone().map(|log_ref| crate::act::Rerun {
                        name: check.name.clone(),
                        log_ref,
                    })
                })
                .collect(),
            infrastructure: main_checks.iter().any(|check| {
                check.required
                    && check.state == crate::model::CheckState::Failure
                    && check.infrastructure
            }),
            rerun_head: rerun_head.clone(),
            infra_rerun_done: infra_rerun_observed(&snapshot.main, &rerun_head),
        });

        if let (Some(rc), Some(model)) = (repair, repair.and_then(|r| r.model.as_ref()))
            && model.cases.contains(&Case::RedChecks)
            && !rc.on_gitea
            && latest_ci_red
            && main_checks
                .iter()
                .filter(|check| check.required && check.state == crate::model::CheckState::Failure)
                .all(|check| !check.infrastructure)
            && let Some(head) = snapshot.main.commits.last()
            && let Some(since) = main.head_red_since
            && now.saturating_sub(since) >= config.main_red_wait_secs
        {
            let branch = format!(
                "lineworker/main-red-{}",
                &head.sha[..head.sha.len().min(12)]
            );
            let fix_open = snapshot.pulls.iter().any(|pull| {
                pull.head_branch == branch && pull.base_branch == snapshot.default_branch
            });
            let proposal_branch_missing =
                proposal_branch_missing(forge.branch_exists(&snapshot.repo, &branch));
            let logs: Option<Vec<_>> = main_checks
                .iter()
                .filter(|check| {
                    check.required
                        && check.state == crate::model::CheckState::Failure
                        && !check.cancelled
                })
                .map(|check| {
                    forge.check_log(&snapshot.repo, check).map(|log| {
                        crate::model_repair_decide::FailedLog {
                            check: check.name.clone(),
                            log,
                        }
                    })
                })
                .collect();
            let conclusion = snapshot
                .main
                .latest_ci
                .as_ref()
                .map(|run| run.conclusion.as_str());
            let decision = crate::main_red_decide::decide(&crate::main_red_decide::Facts {
                enabled: config.main_red_enabled,
                conclusion,
                head_sha: &head.sha,
                red_since: since,
                commits: &snapshot.main.commits,
                merged_pulls: &snapshot.main.merged_pulls,
                infrastructure_failure: main_checks.iter().any(|check| {
                    check.required
                        && check.state == crate::model::CheckState::Failure
                        && check.infrastructure
                }),
                infra_rerun_done: infra_rerun_observed(&snapshot.main, &head.sha),
                fix_pull_open: fix_open,
                proposal_branch_missing,
                notified_head: notice.as_ref().ok().map(|_| head.sha.as_str()),
                notice_at: Some(since),
                now,
                wait_secs: config.main_red_wait_secs,
            });
            if matches!(
                decision,
                crate::main_red_decide::Action::ProposeRepair { .. }
            ) && let Some(logs) = logs
                .filter(|logs| !logs.is_empty() && logs.iter().all(|l| !l.log.trim().is_empty()))
                && let crate::main_red_decide::Action::ProposeRepair { pull: number } = decision
            {
                let task = Box::new(Task {
                    repo: snapshot.repo.clone(),
                    number,
                    head: head.sha.clone(),
                    branch: branch.clone(),
                    base: snapshot.default_branch.clone(),
                    default_branch: snapshot.default_branch.clone(),
                    project: Some(to.project.clone()),
                    config: rc.clone(),
                    case: Case::RedChecks,
                    logs,
                    threads: vec![],
                    claim_first: true,
                    proposal: true,
                });
                items.push(Item::ModelRepair {
                    pr: Box::new(red_proposal_pull(snapshot, number, &head.sha, &branch)),
                    task,
                });
            }
        }
    }
}

fn red_proposal_pull(
    snapshot: &crate::forge::Snapshot,
    number: u64,
    head: &str,
    branch: &str,
) -> PullRequest {
    PullRequest {
        number,
        url: String::new(),
        title: format!(
            "fix: repair red default branch at {}",
            &head[..head.len().min(12)]
        ),
        draft: false,
        author: "lineworker".into(),
        labels: vec![],
        changes_requested: false,
        head: head.into(),
        head_branch: branch.into(),
        base_branch: snapshot.default_branch.clone(),
        head_repo: Some(snapshot.repo.clone()),
        head_pushed_at: 0,
        base_moved_at: 0,
        mergeable: crate::model::Mergeable::Clean,
        merge_ready: false,
        checks: vec![],
        queue: crate::model::Queue::NotQueued,
        last_author_comment_at: None,
        author_comments: vec![],
        review_threads: vec![],
        author_session: None,
        history: crate::model::History::default(),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn execute(
    branch: &str,
    notice: &Result<Box<crate::notify::Notice>, String>,
    rerun: &[crate::act::Rerun],
    infrastructure: bool,
    rerun_head: &str,
    infra_rerun_done: bool,
    repo: &str,
    now: Time,
    apply: bool,
    executor: &dyn Executor,
    store: &dyn Store,
) -> (String, bool, Option<String>) {
    if notice.is_ok() {
        crate::metrics::action("notify_main_red", "planned", 1);
    }
    let what = format!("tell the branch session for {branch} that main is red");
    let cause = notice.as_ref().ok().and_then(|notice| {
        notice
            .pull
            .rsplit_once('#')
            .and_then(|(_, n)| n.parse::<u64>().ok())
    });
    let rerun_key = format!("main_red_infra:{repo}:{rerun_head}");
    let ran_rerun = infra_rerun_done
        || (!rerun.is_empty()
            && store
                .used(&rerun_key, now.saturating_sub(24 * 3600))
                .unwrap_or(0)
                > 0);
    let is_infra = infrastructure;
    let mut failed = false;
    let mut reason = None;
    let line = if is_infra && !ran_rerun {
        if !apply {
            format!("would rerun the failed infrastructure checks before telling {branch}")
        } else if let Some(number) = cause {
            match store.record(&rerun_key, now) {
                Err(e) => {
                    failed = true;
                    reason = Some(format!("cannot record the one rerun: {e}"));
                    format!("did not rerun infrastructure before notice: cannot record it: {e}")
                }
                Ok(()) => match executor.run(
                    repo,
                    &[crate::act::Write::Rerun {
                        number,
                        head: rerun_head.to_string(),
                        checks: rerun.to_vec(),
                    }],
                ) {
                    Ok((lines, 0)) => {
                        format!(
                            "{}; branch notice waits for the next pass",
                            lines.join("; ")
                        )
                    }
                    Ok((lines, _)) => {
                        failed = true;
                        format!("infrastructure rerun failed: {}", lines.join("; "))
                    }
                    Err(refused) => {
                        failed = true;
                        format!("infrastructure rerun failed: {}", refused.error)
                    }
                },
            }
        } else {
            "did not rerun infrastructure: no merged pull request was identified".into()
        }
    } else if is_infra && rerun.is_empty() {
        "did not send the branch notice: infrastructure rerun is unavailable".into()
    } else {
        match notice {
            Err(e) => format!("not told: {e}"),
            Ok(_) if !apply => format!("would {what}"),
            Ok(notice) => match executor.notice(notice) {
                Ok(sent) => {
                    crate::metrics::action("notify_main_red", "done", 1);
                    format!("did {what} ({})", sent.describe())
                }
                Err(e) => {
                    crate::metrics::action("notify_main_red", "failed", 1);
                    reason = Some(e.clone());
                    failed = true;
                    format!("tried to {what} and failed: {e}")
                }
            },
        }
    };
    (line, failed, reason)
}

/// A proposal branch is the durable idempotency marker, including when Store is disabled.
/// Unknown forge state is treated as present so model work cannot create duplicate proposals.
fn proposal_branch_missing(exists: Option<bool>) -> bool {
    exists == Some(false)
}

fn infra_rerun_observed(main: &crate::mainline::MainInput, head: &str) -> bool {
    main.latest_ci
        .as_ref()
        .is_some_and(|run| run.head_sha == head && run.attempt > 1)
        || main
            .in_progress_ci
            .as_ref()
            .is_some_and(|(run_head, attempt)| run_head == head && *attempt > 1)
}

#[cfg(test)]
mod tests {
    use super::{infra_rerun_observed, proposal_branch_missing};

    #[test]
    fn proposal_branch_is_the_durable_dedupe_marker_without_store() {
        assert!(proposal_branch_missing(Some(false)));
        assert!(!proposal_branch_missing(Some(true)));
        assert!(!proposal_branch_missing(None));
    }

    #[test]
    fn completed_or_running_retry_attempt_is_the_rerun_marker_without_store() {
        let main = crate::mainline::MainInput {
            latest_ci: Some(crate::mainline::CompletedRun {
                head_sha: "head".into(),
                conclusion: "failure".into(),
                completed_at: 42,
                attempt: 1,
            }),
            in_progress_ci: Some(("head".into(), 2)),
            ..crate::mainline::MainInput::default()
        };
        assert!(infra_rerun_observed(&main, "head"));
        assert!(!infra_rerun_observed(&main, "other"));
    }
}
