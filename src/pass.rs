//! One pass over a repository as planner, executor and state. See
//! docs/adr/0001-planner-executor-state.md.
//!
//! [`plan`] reads and decides: it returns the [`Item`]s of work, writes nothing and, apart from
//! asking the notifier who works on a branch (a read), touches nothing. [`run`] prints the plan
//! (a dry run) or hands each item to an [`Executor`], and records what was done in a [`Store`].

use crate::act::{Abilities, Outcome, Write, after_refusal, describe, plan as plan_writes};
use crate::classify::Class;
use crate::decide::{Action, Config, Decision, HandReason, decide};
use crate::executor::Executor;
use crate::forge::Forge;
use crate::handover::{Target as HandoverTarget, target_for as handover_target};
use crate::mainline::assess;
use crate::model::{PullRequest, Time};
use crate::model_budget::{limit_of, portfolio_of};
use crate::model_repair_decide::{
    Case, ModelDecision, ModelSkip, Portfolio, failed_logs, model_repair_decision,
};
use crate::notify::{Notice, Notifier};
use crate::pass_coord::{
    Step, ThreadsPlan, claiming, declined, is_thread_handoff, model_facts, plan_threads,
    repair_class, spend, step, task_of, wants_model,
};
pub use crate::pass_report::action_of;
use crate::pass_report::{count_batch, key, outcome_of, stopped};
use crate::repair::Task;
use crate::repair_decide::{RepairConfig, RepairDecision, RepoFacts, Skip, repair_decision};
use crate::scan;
use crate::store::Store;

/// One unit of work found by the planner.
#[derive(Clone, Debug)]
pub enum Item {
    /// The default branch is red: one notice about the merge it followed (or why there is none).
    MainRed {
        branch: String,
        notice: Result<Box<Notice>, String>,
        rerun: Vec<crate::act::Rerun>,
        infrastructure: bool,
        rerun_head: String,
        infra_rerun_done: bool,
    },
    /// Writes for one pull request.
    Pull {
        pr: Box<PullRequest>,
        writes: Vec<crate::act::Write>,
    },
    /// A pull request left alone because who works on its branch is not known.
    Skipped { number: u64, why: String },
    /// A conflict to repair without a model.
    Repair {
        pr: Box<PullRequest>,
        task: Box<Task>,
    },
    /// A conflict or failed checks to repair with a model.
    ModelRepair {
        pr: Box<PullRequest>,
        task: Box<Task>,
    },
}

/// What [`plan`] found.
pub struct Planned {
    pub repo: String,
    /// The scan report.
    pub report: String,
    pub items: Vec<Item>,
}

/// Reads `repo`, decides and plans; writes nothing.
pub fn plan(
    forge: &dyn Forge,
    notifier: Option<&dyn Notifier>,
    repo: &str,
    now: Time,
    config: &Config,
    writer_can_rerun: bool,
) -> Result<Planned, String> {
    plan_with(
        forge,
        notifier,
        repo,
        now,
        config,
        writer_can_rerun,
        None,
        Portfolio::Off,
    )
}

/// The store's key of a model run on any repository: the limit across repositories counts it.
pub const PORTFOLIO_KEY: &str = "model_repair";

use crate::pass_log::log_repair;

/// Whether a decision is about a conflict that a repair may take over: one to repair, or one
/// handed over for a repair budget that a repository's own limits may still allow.
fn conflict_repair_due(decision: &Decision) -> bool {
    matches!(
        decision,
        Decision::Act(Action::RepairConflict)
            | Decision::HandToOwner {
                class: Class::Conflict,
                why: HandReason::RepairFailed | HandReason::BudgetSpent,
            }
    )
}

/// [`plan`] for a repository whose conflicts in regenerable files may be repaired without a
/// model (`repair`, from its `[repository.repair]`); `portfolio` is what is left of the limit of
/// model repairs across repositories.
#[allow(clippy::too_many_arguments)]
pub fn plan_with(
    forge: &dyn Forge,
    notifier: Option<&dyn Notifier>,
    repo: &str,
    now: Time,
    config: &Config,
    writer_can_rerun: bool,
    repair: Option<&RepairConfig>,
    mut portfolio: Portfolio,
) -> Result<Planned, String> {
    let snapshot = scan::prepare(forge, repo, config)?;
    let can = Abilities {
        queue: snapshot.can_queue,
        rerun: writer_can_rerun,
    };
    let report = scan::report(&snapshot, now, config);
    let main = assess(&snapshot.main, &config.direct_pushes);
    let mut items = Vec::new();
    let mut classes: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    let mut stuck = Vec::new();
    let owners = crate::pass_owner::rows(&snapshot, config, notifier);
    let mut repairs_today = crate::repair_decide::repairs_today(&snapshot.pulls, now);
    let mut model_runs = crate::model_repair_decide::runs_today(&snapshot.pulls, now);
    let blocked = [
        crate::model_repair_decide::blocked_until(&snapshot.pulls),
        crate::model_repair_decide::gate().until(),
    ]
    .into_iter()
    .flatten()
    .max();
    crate::pass_main_red::append(
        forge, notifier, &snapshot, &main, config, repair, now, &mut items,
    );
    items.extend(crate::pass_report::owner_label_items(
        &snapshot.pulls,
        &main,
        can,
        config,
        now,
    ));
    for pr in &snapshot.pulls {
        let mut decision = decide(pr, &main, now, config);
        *classes.entry(decision.class_label()).or_insert(0) += 1;
        stuck.extend(crate::pass_report::stuck_row(pr, &decision, config));
        let mut told = None;
        let mut down = None;
        // Asked only about a pull request lineworker would write about by itself.
        if let (Some(n), Some(to)) = (notifier, &config.notify)
            && !plan_writes(pr, &decision, can, config, now).is_empty()
            // A fork's branch name says nothing about who works on it here.
            && !pr.from_fork(&snapshot.repo)
        {
            match n.working_session(&to.project, &pr.head_branch) {
                Ok(None) => {}
                Ok(session) => {
                    let pr = told.insert(PullRequest {
                        author_session: session,
                        ..pr.clone()
                    });
                    decision = decide(pr, &main, now, config);
                }
                // Never act on a branch somebody may be working on; only a model repair that
                // `repair_coordination` allows once the pull request has been idle goes on.
                Err(e) if wants_model(repair, &decision, config) => down = Some(e),
                Err(e) => {
                    items.push(Item::Skipped {
                        number: pr.number,
                        why: format!("who works on its branch is not known ({e})"),
                    });
                    continue;
                }
            }
        }
        let pr = told.as_ref().unwrap_or(pr);
        let unknown = |e: &str| Item::Skipped {
            number: pr.number,
            why: format!(
                "who works on its branch is not known ({e}); a repair waits until it is idle"
            ),
        };
        if let (Some(e), Some(class)) = (&down, repair_class(&decision))
            && step(pr, class, config, true, now) != Step::Go
        {
            items.push(unknown(e));
            continue;
        }
        if let Some(rc) = repair
            && conflict_repair_due(&decision)
        {
            let facts = RepoFacts {
                name: &snapshot.repo,
                default_branch: &snapshot.default_branch,
                repairs_today,
            };
            let live = pr.author_session.as_deref();
            let task = || task_of(&snapshot, pr, config, rc, Case::Conflict, vec![], vec![]);
            // A repository that regenerates nothing leaves every conflict to the model.
            let mut no_model = if rc.regenerable.is_empty() {
                RepairDecision::Skip(Skip::Unfit)
            } else {
                repair_decision(pr, Some(rc), &pr.history, live, now, &facts)
            };
            if let (RepairDecision::Skip(Skip::Unfit | Skip::LiveSession), Some(mc)) =
                (no_model, &rc.model)
            {
                match handover_target(
                    pr,
                    Class::Conflict,
                    now,
                    live.is_some(),
                    config.author_wait_secs,
                    mc.attempts_per_head,
                ) {
                    HandoverTarget::BranchSession | HandoverTarget::WaitForSession => continue,
                    HandoverTarget::OwnerDigest => {
                        no_model = RepairDecision::Skip(Skip::AttemptsSpent);
                    }
                    HandoverTarget::ModelRepair => {
                        let facts = model_facts(&snapshot, rc, model_runs, blocked, portfolio);
                        // The handover gate already waited out the session notice window.
                        match model_repair_decision(pr, mc, Case::Conflict, None, now, &facts) {
                            ModelDecision::Repair => {
                                match step(pr, Class::Conflict, config, down.is_some(), now) {
                                    Step::Hold => continue,
                                    Step::Offer(writes) => {
                                        items.push(Item::Pull {
                                            pr: Box::new(pr.clone()),
                                            writes,
                                        });
                                        continue;
                                    }
                                    Step::Go => {}
                                }
                                model_runs += 1;
                                spend(&mut portfolio);
                                items.push(Item::ModelRepair {
                                    pr: Box::new(pr.clone()),
                                    task: claiming(task(), config),
                                });
                                continue;
                            }
                            // Pushed and the forge has not caught up, or waiting for a usage limit's
                            // reset or a readable store: nothing to write now.
                            ModelDecision::Skip(
                                ModelSkip::AlreadyPushed
                                | ModelSkip::UsageLimit(_)
                                | ModelSkip::StoreUnreadable,
                            ) => {
                                continue;
                            }
                            ModelDecision::Skip(
                                ModelSkip::Unresolved | ModelSkip::AttemptsSpent,
                            ) => {}
                            ModelDecision::Skip(
                                ModelSkip::PullBudgetSpent | ModelSkip::DayBudgetSpent,
                            ) => {
                                no_model = RepairDecision::Skip(Skip::DayBudgetSpent);
                            }
                            // The model did not take it: a person, told that the model is set up.
                            ModelDecision::Skip(skip) => {
                                no_model = RepairDecision::Skip(Skip::Off);
                                decision = Decision::HandToOwner {
                                    class: Class::Conflict,
                                    why: declined(skip),
                                };
                            }
                        }
                    }
                    HandoverTarget::NotApplicable => {}
                }
            }
            match no_model {
                RepairDecision::Repair => {
                    repairs_today += 1;
                    items.push(Item::Repair {
                        pr: Box::new(pr.clone()),
                        task: task(),
                    });
                    continue;
                }
                // The forge has not caught up with the pushed repair yet.
                RepairDecision::Skip(Skip::AlreadyPushed) => continue,
                RepairDecision::Skip(Skip::Unfit | Skip::AttemptsSpent) => {
                    decision = Decision::HandToOwner {
                        class: Class::Conflict,
                        why: HandReason::RepairFailed,
                    };
                }
                RepairDecision::Skip(Skip::PullBudgetSpent | Skip::DayBudgetSpent) => {
                    decision = Decision::HandToOwner {
                        class: Class::Conflict,
                        why: HandReason::BudgetSpent,
                    };
                }
                // Not lineworker's to repair: as without the section.
                RepairDecision::Skip(_) => {}
            }
        }
        // Red checks: after a rerun of an infrastructure failure (decided before), and only for
        // a failure of the change on the head.
        if let Some(rc) = repair
            && let Some(mc) = &rc.model
            && decision == Decision::Act(Action::RepairFailure { class: Class::Red })
        {
            let live = pr.author_session.as_deref();
            match handover_target(
                pr,
                Class::Red,
                now,
                live.is_some(),
                config.author_wait_secs,
                mc.attempts_per_head,
            ) {
                HandoverTarget::BranchSession | HandoverTarget::WaitForSession => continue,
                HandoverTarget::OwnerDigest => {
                    decision = Decision::HandToOwner {
                        class: Class::Red,
                        why: HandReason::RepairFailed,
                    };
                }
                HandoverTarget::ModelRepair => {
                    let facts = model_facts(&snapshot, rc, model_runs, blocked, portfolio);
                    // The handover gate already waited out the session notice window.
                    match model_repair_decision(pr, mc, Case::RedChecks, None, now, &facts) {
                        // The logs are read only for a head the model may repair; without them it
                        // goes to a person, told why.
                        ModelDecision::Repair => {
                            match step(pr, Class::Red, config, down.is_some(), now) {
                                Step::Hold => continue,
                                Step::Offer(writes) => {
                                    items.push(Item::Pull {
                                        pr: Box::new(pr.clone()),
                                        writes,
                                    });
                                    continue;
                                }
                                Step::Go => {}
                            }
                            match failed_logs(pr, |c| forge.check_log(&snapshot.repo, c)) {
                                Ok(logs) => {
                                    model_runs += 1;
                                    spend(&mut portfolio);
                                    items.push(Item::ModelRepair {
                                        pr: Box::new(pr.clone()),
                                        task: claiming(
                                            task_of(
                                                &snapshot,
                                                pr,
                                                config,
                                                rc,
                                                Case::RedChecks,
                                                logs,
                                                vec![],
                                            ),
                                            config,
                                        ),
                                    });
                                    continue;
                                }
                                Err(problem) => {
                                    decision = Decision::HandToOwner {
                                        class: Class::Red,
                                        why: problem.hand_reason(),
                                    };
                                }
                            }
                        }
                        ModelDecision::Skip(
                            ModelSkip::AlreadyPushed
                            | ModelSkip::UsageLimit(_)
                            | ModelSkip::StoreUnreadable,
                        ) => {
                            continue;
                        }
                        ModelDecision::Skip(ModelSkip::Unresolved | ModelSkip::AttemptsSpent) => {
                            decision = Decision::HandToOwner {
                                class: Class::Red,
                                why: HandReason::RepairFailed,
                            };
                        }
                        ModelDecision::Skip(
                            ModelSkip::PullBudgetSpent | ModelSkip::DayBudgetSpent,
                        ) => {
                            decision = Decision::HandToOwner {
                                class: Class::Red,
                                why: HandReason::BudgetSpent,
                            };
                        }
                        ModelDecision::Skip(skip) => {
                            decision = Decision::HandToOwner {
                                class: Class::Red,
                                why: declined(skip),
                            };
                        }
                    }
                }
                HandoverTarget::NotApplicable => {}
            }
        }
        if let Some(rc) = repair
            && is_thread_handoff(&decision)
        {
            let facts = model_facts(&snapshot, rc, model_runs, blocked, portfolio);
            match plan_threads(&snapshot, pr, config, rc, &facts, down.is_some(), now) {
                ThreadsPlan::Leave => {}
                ThreadsPlan::Skip => continue,
                ThreadsPlan::Hand(d) => decision = d,
                ThreadsPlan::Offer(writes) => {
                    items.push(Item::Pull {
                        pr: Box::new(pr.clone()),
                        writes,
                    });
                    continue;
                }
                ThreadsPlan::Run(task) => {
                    model_runs += 1;
                    spend(&mut portfolio);
                    items.push(Item::ModelRepair {
                        pr: Box::new(pr.clone()),
                        task,
                    });
                    continue;
                }
            }
        }
        // Something other than the repair is left to write: not without knowing the branch.
        if let Some(e) = &down {
            items.push(unknown(e));
            continue;
        }
        let writes = plan_writes(pr, &decision, can, config, now);
        if !writes.is_empty() {
            items.push(Item::Pull {
                pr: Box::new(pr.clone()),
                writes,
            });
        }
    }
    crate::metrics::pull_requests(&snapshot.repo, &classes);
    crate::stats::global().repo_read(&snapshot.repo, &classes, stuck, owners, now);
    Ok(Planned {
        repo: snapshot.repo.clone(),
        report,
        items,
    })
}

/// Plans, then (with `apply`) executes each item and records the writes done in `store`.
#[allow(clippy::too_many_arguments)]
pub fn run(
    forge: &dyn Forge,
    executor: &dyn Executor,
    notifier: Option<&dyn Notifier>,
    store: &dyn Store,
    apply: bool,
    repo: &str,
    now: Time,
    config: &Config,
) -> Result<Outcome, String> {
    run_with(
        forge, executor, notifier, store, apply, repo, now, config, None,
    )
}

/// [`run`] with the repository's repair without a model (see [`plan_with`]).
#[allow(clippy::too_many_arguments)]
pub fn run_with(
    forge: &dyn Forge,
    executor: &dyn Executor,
    notifier: Option<&dyn Notifier>,
    store: &dyn Store,
    apply: bool,
    repo: &str,
    now: Time,
    config: &Config,
    repair: Option<&RepairConfig>,
) -> Result<Outcome, String> {
    run_with_pending(
        forge, executor, notifier, store, apply, repo, now, config, repair, None,
    )
}

/// [`run_with`] with an explicit owner-digest queue, used by callers that own the pass lifetime.
#[allow(clippy::too_many_arguments)]
pub fn run_with_pending(
    forge: &dyn Forge,
    executor: &dyn Executor,
    notifier: Option<&dyn Notifier>,
    store: &dyn Store,
    apply: bool,
    repo: &str,
    now: Time,
    config: &Config,
    repair: Option<&RepairConfig>,
    mut pending: Option<&mut crate::owner_digest::Pending>,
) -> Result<Outcome, String> {
    let portfolio = portfolio_of(repair, store, now, repo);
    crate::stats::global().set_breaker(repo, portfolio == Portfolio::Disabled);
    let planned = plan_with(
        forge,
        notifier,
        repo,
        now,
        config,
        executor.can_rerun(),
        repair,
        portfolio,
    )?;
    let limited = limit_of(repair).is_some();
    // A run the store could not record: no further limited model repair starts in this pass.
    let mut unkept = false;
    let mut report = planned.report;
    let mut failures = 0;
    let mut lines = String::new();
    for item in &planned.items {
        let failures_before = failures;
        match item {
            Item::MainRed {
                branch,
                notice,
                rerun,
                infrastructure,
                rerun_head,
                infra_rerun_done,
            } => {
                let what = format!("tell the branch session for {branch} that main is red");
                let (line, failed, reason) = crate::pass_main_red::execute(
                    branch,
                    notice,
                    rerun,
                    *infrastructure,
                    rerun_head,
                    *infra_rerun_done,
                    &planned.repo,
                    now,
                    apply,
                    executor,
                    store,
                );
                if failed {
                    failures += 1;
                }
                crate::stats::global().action(crate::stats::ActionRecord {
                    at: now,
                    repo: planned.repo.clone(),
                    number: 0,
                    url: String::new(),
                    what: what.clone(),
                    outcome: outcome_of(apply, &line, failures > failures_before).into(),
                    to: None,
                    reason,
                });
                lines.push_str(&format!("{branch}: {line}\n"));
            }
            Item::Repair { pr, task } | Item::ModelRepair { pr, task } => {
                let model = matches!(item, Item::ModelRepair { .. });
                let (action, short) = if model {
                    ("model_repair", task.case.repair_label())
                } else {
                    ("repair", "repair the conflict without a model")
                };
                crate::metrics::action(action, "planned", 1);
                let what = if model {
                    crate::model_repair::describe(task)
                } else {
                    crate::repair::describe(task)
                };
                let mut reason = None;
                let proposal_key = crate::pass_proposal::key(task, &planned.repo);
                let proposal_usage =
                    crate::pass_proposal::already_attempted(proposal_key.as_deref(), now, store);
                let line = if !apply {
                    format!("would {what}")
                } else if let Err(e) = &proposal_usage {
                    failures += 1;
                    reason = Some(format!("cannot read proposal deduplication state: {e}"));
                    format!("left out the proposal: cannot read deduplication state: {e}")
                } else if proposal_usage.as_ref().is_ok_and(|attempted| *attempted) {
                    "left out the proposal: this red head already had a proposal attempt".into()
                } else if model && limited && unkept {
                    crate::metrics::action(action, "skipped", 1);
                    "left out the repair with a model: the state store could not record an \
                     earlier run"
                        .into()
                } else {
                    let began = executor.clock();
                    let proposal_record =
                        crate::pass_proposal::record(proposal_key.as_deref(), began, store);
                    if let Err(e) = proposal_record {
                        failures += 1;
                        lines.push_str(&format!(
                            "#{}: did not start proposal: cannot record it: {e}\n",
                            pr.number
                        ));
                        continue;
                    }
                    let result = if model {
                        executor.model_repair(&planned.repo, task, now)
                    } else {
                        executor.repair(&planned.repo, task, now)
                    };
                    // A model run that started is spent, failed or not; one left out for a
                    // configuration problem, or that failed before the model ran, spent nothing.
                    let started = model
                        && match &result {
                            Ok(r) => r.spent,
                            Err(e) => !e.starts_with(crate::act::CONFIG),
                        };
                    let unrecorded = started
                        .then(|| store.record(PORTFOLIO_KEY, executor.clock()).err())
                        .flatten()
                        .filter(|_| limited);
                    if let Some(e) = &unrecorded {
                        unkept = true;
                        failures += 1;
                        reason = Some(format!("the state store could not record it: {e}"));
                    }
                    let unrecorded = unrecorded
                        .map(|e| format!("; the state store could not record it: {e}"))
                        .unwrap_or_default();
                    let unlogged = match &result {
                        Ok(r) => log_repair(store, r, &pr.url, began, executor.clock()),
                        Err(_) => String::new(),
                    };
                    match result {
                        Ok(report) => {
                            let outcome = if report.pushed.is_some() {
                                "done"
                            } else if report.line.starts_with("left out ") {
                                "skipped"
                            } else {
                                "failed"
                            };
                            crate::metrics::action(action, outcome, 1);
                            let _ = store.record(&key(&planned.repo, pr.number, action), now);
                            format!("{}{unrecorded}{unlogged}", report.line)
                        }
                        Err(e) => {
                            crate::metrics::action(action, "failed", 1);
                            failures += 1;
                            reason = Some(e.clone());
                            format!("failed to {short}: {e}{unrecorded}")
                        }
                    }
                };
                crate::stats::global().action(crate::stats::ActionRecord {
                    at: now,
                    repo: planned.repo.clone(),
                    number: pr.number,
                    url: pr.url.clone(),
                    what: short.into(),
                    outcome: outcome_of(apply, &line, failures > failures_before).into(),
                    to: None,
                    reason,
                });
                lines.push_str(&format!("#{}: {line}\n", pr.number));
            }
            Item::Skipped { number, why } => {
                crate::metrics::action("leave_alone", "skipped", 1);
                crate::stats::global().action(crate::stats::ActionRecord {
                    at: now,
                    repo: planned.repo.clone(),
                    number: *number,
                    url: String::new(),
                    what: format!("left alone: {why}"),
                    outcome: "skipped".into(),
                    to: None,
                    reason: None,
                });
                failures += 1;
                lines.push_str(&format!("#{number}: left alone: {why}\n"));
            }
            Item::Pull { pr, writes } => {
                let what = |writes: &[crate::act::Write]| {
                    writes.iter().map(describe).collect::<Vec<_>>().join("; ")
                };
                for w in writes {
                    crate::metrics::action(&action_of(w), "planned", 1);
                }
                let mut reason = None;
                let mut sent = None;
                let line = if !apply {
                    format!("would {}", what(writes))
                } else {
                    let mut executable = Vec::with_capacity(writes.len());
                    for write in writes {
                        if !matches!(write, Write::OwnerDigest(_)) {
                            executable.push(write.clone());
                        }
                    }
                    let result = executor.run(&planned.repo, &executable);
                    count_batch(&executable, &result);
                    reason = crate::stats_view::reason_of(&result);
                    sent = crate::stats_view::sent_of(&executable, &result);
                    match result {
                        Ok((done, failed)) => {
                            queue_owner_entries(writes, &mut pending);
                            failures += failed;
                            let _ = store.record(&key(&planned.repo, pr.number, "writes"), now);
                            done.join("; ")
                        }
                        Err(refused) => {
                            failures += 1 + refused.done.1;
                            let mut line = stopped(&refused);
                            if let Some(fallback) =
                                after_refusal(pr, refused.write, &refused.error, config, now)
                                && !fallback.is_empty()
                            {
                                let again = executor.run(&planned.repo, &fallback);
                                count_batch(&fallback, &again);
                                line.push_str("; then ");
                                if let Some(r) = crate::stats_view::reason_of(&again) {
                                    reason = Some(format!(
                                        "{}; then handing it over failed: {r}",
                                        reason.unwrap_or_default()
                                    ));
                                }
                                match again {
                                    Ok((done, failed)) => {
                                        queue_owner_entries(&fallback, &mut pending);
                                        failures += failed;
                                        line.push_str(&done.join("; "));
                                    }
                                    Err(again) => {
                                        failures += 1 + again.done.1;
                                        line.push_str(&stopped(&again));
                                    }
                                }
                            }
                            line
                        }
                    }
                };
                crate::stats::global().action(crate::stats::ActionRecord {
                    at: now,
                    repo: planned.repo.clone(),
                    number: pr.number,
                    url: pr.url.clone(),
                    what: what(writes),
                    outcome: outcome_of(apply, &line, failures > failures_before).into(),
                    to: crate::stats_view::addressee(writes, pr.author_session.as_deref(), sent),
                    reason,
                });
                lines.push_str(&format!("#{}: {line}\n", pr.number));
            }
        }
    }
    report.push_str(if lines.is_empty() {
        "nothing to write\n"
    } else {
        &lines
    });
    Ok(Outcome { report, failures })
}

fn queue_owner_entries(writes: &[Write], pending: &mut Option<&mut crate::owner_digest::Pending>) {
    for write in writes {
        let Write::OwnerDigest(entry) = write else {
            continue;
        };
        if let Some(pending) = pending.as_deref_mut() {
            pending.record(entry.clone());
        } else {
            crate::owner_digest::record(entry.clone());
        }
    }
}

#[cfg(test)]
#[path = "pass_test.rs"]
mod tests;

#[cfg(test)]
#[path = "pass_repair_test.rs"]
mod repair_tests;

#[cfg(test)]
#[path = "pass_model_test.rs"]
mod model_tests;

#[cfg(test)]
#[path = "pass_portfolio_test.rs"]
mod portfolio_tests;
