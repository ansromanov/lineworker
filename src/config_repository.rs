//! Per-repository options parsed from `[[repository]]`.

use serde::Deserialize;

use crate::config::{MergeQueue, default_forge};

/// What one repository changes from the defaults.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Repository {
    /// `owner/name`, compared without case.
    pub name: String,
    /// The name of a `[[forge]]`, or `github` / `gitea` for the default of that kind.
    #[serde(default = "default_forge")]
    pub forge: String,
    /// The queue to queue into: `none`, `forge` (GitHub's auto-merge or merge queue; the
    /// default for GitHub), `gitea-mq` (Gitea only; Gitea's default is `none`) or `label`.
    pub merge_queue: Option<MergeQueue>,
    /// The label that puts a pull request into the queue; required by `merge_queue = "label"`
    /// and only allowed with it.
    pub queue_label: Option<String>,
    #[serde(default)]
    pub direct_push_authors: Vec<String>,
    #[serde(default)]
    pub direct_push_subjects: Vec<String>,
    pub infrastructure_fast_failure_secs: Option<i64>,
    /// How long a pull request stays in one class, with no push or comment of its author, before
    /// lineworker acts (default 600). Longer where nobody tells lineworker who works on a branch.
    pub quiet_secs: Option<i64>,
    /// How long a green pull request nobody queued stays alone before lineworker queues it
    /// (never less than `quiet_secs`); a merge queue or a slow CI may need longer than a failure does.
    pub not_queued_secs: Option<i64>,
    /// Opt in to red-default-branch hand-over and proposal work.
    pub main_red_enabled: Option<bool>,
    pub main_red_wait_secs: Option<i64>,
    #[serde(default)]
    pub infrastructure_jobs: Vec<String>,
    #[serde(default)]
    pub infrastructure_log_patterns: Vec<String>,
    #[serde(default)]
    pub skip_title_prefixes: Vec<String>,
    /// Overrides the file's `merge_method` for this repository.
    pub merge_method: Option<String>,
    /// Replaces the default review bots.
    pub review_bots: Option<Vec<String>>,
    /// Replace the top level's (or the default) release titles and labels.
    pub release_titles: Option<Vec<String>>,
    pub release_labels: Option<Vec<String>>,
    pub review_marker: Option<String>,
    /// A model reviews each head once, in one advisory comment (`src/review.rs`); off by default.
    /// Takes its model and limits from `[repository.repair.model]` and needs `[model]`.
    pub review: Option<bool>,
    /// With `review`: on GitHub post the findings that sit on a line of the diff as inline
    /// comments of a pull request review (event COMMENT); off by default.
    pub review_inline: Option<bool>,
    /// The chappe project of the repository; default its name in lowercase.
    pub chappe_project: Option<String>,
    /// Repairing a conflict in regenerable files without a model; off without it.
    pub repair: Option<crate::repair_decide::RepairSection>,
    /// Override the top level's `repair_coordination` and durations for this repository.
    pub repair_coordination: Option<crate::repair_coord::Mode>,
    pub repair_ask_secs: Option<i64>,
    pub repair_offer_secs: Option<i64>,
    pub repair_idle_secs: Option<i64>,
}
