//! lineworker keeps pull requests moving: it finds the ones that are stuck (red, in
//! conflict, removed from the merge queue, or green and not queued) and repairs what it
//! safely can. It never merges, approves or changes branch protection.
//!
//! The core decides without a model or a network: [`model`] is what a forge adapter knows
//! about a repository, [`classify`] says why a pull request is stuck, [`mainline`] whether
//! the default branch is red, and [`decide`] what to do. [`github`] reads a repository into
//! the model, and [`scan`] reports the decisions without acting. See `docs/design.md`.

pub mod act;
mod act_writer;
pub mod app;
pub mod app_http;
pub mod awaiting_review;
pub mod cache;
pub mod chappe;
pub mod claim;
pub mod classify;
pub mod config;
mod config_repository;
pub mod config_sections;
pub mod decide;
pub mod discover;
pub mod discover_http;
pub mod executor;
pub mod exit;
pub mod forge;
pub mod gitea;
pub mod gitea_write;
pub mod github;
pub mod github_checks;
mod github_main;
pub mod github_write;
pub mod handover;
pub mod http;
pub mod infra;
pub mod kube;
pub mod kube_http;
pub mod label_queue;
pub mod main_red_decide;
pub mod mainline;
pub mod markers;
pub mod metrics;
pub mod model;
pub mod model_access;
pub mod model_budget;
pub mod model_prompt;
pub mod model_repair;
pub mod model_repair_decide;
mod model_repair_proposal;
pub mod model_run;
pub mod model_share;
pub mod model_threads;
pub mod model_usage;
pub mod notify;
pub mod owner_digest;
pub mod owner_stage;
pub mod pass;
pub mod pass_coord;
mod pass_log;
mod pass_main_red;
mod pass_owner;
mod pass_proposal;
mod pass_report;
pub mod process;
pub mod repair;
pub mod repair_coord;
pub mod repair_decide;
pub mod repair_job;
pub mod repair_job_name;
pub mod repair_job_run;
pub mod repair_log;
pub mod repair_stage;
pub mod retry;
pub mod review;
pub mod review_diff;
pub mod review_job;
pub mod review_prompt;
pub mod scan;
pub mod secret_scan;
pub mod serve;
pub mod stale_claims;
pub mod stale_claims_gitea;
pub mod stats;
pub mod stats_view;
pub mod store;
pub mod time;
pub mod webhook;
pub mod workspace;

/// The version of this build.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
#[path = "adapters_test.rs"]
mod adapters_test;

#[cfg(test)]
mod tests {
    #[test]
    fn the_version_is_the_one_of_the_package() {
        assert_eq!(super::version(), env!("CARGO_PKG_VERSION"));
    }
}
