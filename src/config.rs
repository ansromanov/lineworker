//! The configuration file (TOML), given with `--config FILE`. Without one every repository
//! gets the defaults.
//!
//! ```toml
//! # Act mode (`lineworker run`): the label of a pull request handed to a person and how a
//! # queued pull request is merged (squash, merge or rebase).
//! label = "lineworker: needs a person"
//! merge_method = "squash"
//! # A repository that fails (a 404, a refused connection) fails the run (default true); with
//! # false the failures are printed with a summary line and the run succeeds.
//! fail_on_repository_error = false
//! # Optional: before a model repair starts, ask who may be fixing the pull request
//! # ("off" is today's behaviour; "ask" or "idle-only"); a repository overrides each key.
//! # repair_coordination = "ask"
//! # repair_ask_secs = 900      # a told session has this long to answer
//! # repair_offer_secs = 900    # an offer to the developers stays open this long
//! # repair_idle_secs = 14400   # no chappe: repair only after this long with no activity
//!
//! [[repository]]
//! name = "acme/deploy"
//! forge = "github"   # or "gitea" (GITEA_URL); `lineworker run` goes through every repository
//! # Direct pushes to the default branch that are not bypass merges: accounts, commit author
//! # names or e-mail addresses, and patterns of the whole subject (`*` is any text).
//! direct_push_authors = ["fluxcdbot"]
//! direct_push_subjects = ["chore(*): update image to *"]
//! # What tells an infrastructure failure, rerun once per head: a failure in less than this
//! # many seconds (default 2, 0 turns it off), check names that only prepare a runner, and texts of the summary
//! # or log added to the built-in ones.
//! infrastructure_fast_failure_secs = 1
//! infrastructure_jobs = ["*setup*"]
//! infrastructure_log_patterns = ["registry unavailable"]
//! # How long a pull request stays in one class, with no push or comment of its author, before
//! # lineworker acts (default 600).
//! quiet_secs = 1800
//! # A green pull request nobody queued waits this long (default: quiet_secs).
//! not_queued_secs = 3600
//! # Title prefixes of pull requests lineworker leaves alone, added to "WIP:", "Draft:" and
//! # those of release pull requests.
//! skip_title_prefixes = ["deploy:"]
//! # Titles (prefixes, without case) and labels of release pull requests, which are the owner's
//! # to merge; also allowed at the top level. Unset: the usual release tools ("chore(release)",
//! # "chore: release", "chore(main): release", "chore(master): release", "autorelease: pending");
//! # a list replaces them, an empty list means none.
//! release_titles = ["release:"]
//! release_labels = ["release-pr"]
//! merge_method = "merge"   # this repository only
//! # The queue lineworker queues into: `none`, `forge` (GitHub's own; the default on GitHub),
//! # `gitea-mq` (Gitea only; the default on Gitea is `none`) or `label` (any forge: a queue
//! # that reacts to `queue_label`, which lineworker adds).
//! merge_queue = "forge"
//! # Review bots whose unresolved threads block a pull request (default none: set it here for
//! # every repository, or per repository), and the
//! # text an author's comment holds once it reviewed its pull request (not checked by default).
//! review_bots = ["kilo-code-bot"]
//! review_marker = "<!-- code-review: done -->"
//! # The chappe project of the repository, when chappe is configured (default: the repository's
//! # name in lowercase).
//! chappe_project = "deploy"
//! # Optional: a model reviews each head once, in one advisory comment; needs [model] and
//! # [repository.repair.model] below, whose model and limits it uses (default false).
//! # review = true
//!
//! # Optional: repair a conflict that is only in files the repository regenerates, without a
//! # model (off without this section). Commands are argv, never a shell.
//! [repository.repair]
//! regenerable = ["Cargo.lock"]                 # whole paths; `*` is any text
//! regenerate = ["cargo", "generate-lockfile"]
//! fast_check = ["cargo", "check", "--locked"]  # a repair is pushed only when it passes
//! # attempts_per_head = 2, per_pull_per_day = 3, per_day = 10, timeout_secs = 600
//! # Optional, beside a top-level [model]: other conflicts go to Claude Code headless.
//! [repository.repair.model]
//! model = "haiku"   # max_turns = 20, timeout_secs = 900, per_day = 5, deny_paths = [...]
//! # cases = ["conflict", "red", "threads"]   # also red checks / review-bot threads (GitHub); default ["conflict"]
//! # Optional: where the repair runs; "local" (lineworker's process) without it. A Kubernetes
//! # Job needs lineworker in that cluster; elsewhere the repair fails closed.
//! # [repository.repair.runner]
//! # kind = "kubernetes-job"
//! # image = "registry.example/acme/deploy-repair@sha256:..."
//! # namespace = "lineworker-repair"
//! # model_secret = "deploy-repair-model"
//!
//! # Optional: tell the author's working session through chappe first and wait `wait_secs`
//! # (default 600, at most a day) before acting. Where nobody works on the branch, offer it to
//! # the project's developers for `offer_secs` (default 3600, 0 is off) and hand it over only
//! # after `handover_after_secs` with no new push (default 14400, 0 adds no wait beyond the grace).
//! # The token is read from `token_file`; without this section the notifier is `none`.
//! [chappe]
//! url = "https://chappe.example.com"
//! token_file = "/etc/lineworker/chappe-token"
//! wait_secs = 600
//! offer_secs = 3600
//! handover_after_secs = 14400
//! ```

use serde::Deserialize;

use crate::classify::{OWN, Rules};
use crate::decide::{Config, NotifyTo};
use crate::mainline::DirectPushRules;

pub use crate::config_sections::{
    AppSection, ChappeSection, GiteaSection, GithubSection, WebhookSection,
};

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct File {
    pub label: Option<String>,
    pub merge_method: Option<String>,
    /// Whether a repository that fails (a 404, a refused connection) fails the whole run
    /// (default true). With false the failures are printed with a summary line and the run
    /// succeeds.
    pub fail_on_repository_error: Option<bool>,
    /// Review bots whose unresolved threads block a pull request, for every repository that does
    /// not name its own (default none: the class "unresolved threads" does not exist).
    pub review_bots: Option<Vec<String>>,
    /// Title prefixes and labels of release pull requests, for every repository that does not
    /// name its own (default: the usual release tools; `[]` means none).
    pub release_titles: Option<Vec<String>>,
    pub release_labels: Option<Vec<String>>,
    /// Where state records go on GitHub: `"comments"` (default; Gitea always uses comments) or
    /// `"checks"`, one check run named `lineworker` per head commit. `"checks"` needs the
    /// GitHub App (Checks: write).
    pub state: Option<String>,
    /// A file that remembers the `ETag` and body of reads between runs, so that an unchanged
    /// repository costs 304s. Needs a place that survives runs; without it nothing is cached.
    pub cache_file: Option<String>,
    #[serde(default, rename = "repository")]
    pub repositories: Vec<Repository>,
    /// Forge servers repositories can name; without any, `github` and `gitea` are the
    /// environment's.
    #[serde(default, rename = "forge")]
    pub forges: Vec<ForgeSection>,
    /// The chappe notifier; `None` is the notifier `none`.
    pub chappe: Option<ChappeSection>,
    /// A notifier that POSTs JSON to a URL, instead of chappe.
    pub webhook: Option<WebhookSection>,
    /// How lineworker authenticates to GitHub when the environment's token is not enough.
    pub github: Option<GithubSection>,
    /// The Gitea server's settings (its URL and token come from the environment).
    pub gitea: Option<GiteaSection>,
    /// How a model step is paid for and whose pull requests may use it.
    pub model: Option<crate::model_access::ModelSection>,
    /// The default coordination of a model repair (`repair_coordination` and the three
    /// durations); a repository overrides each key. See [`crate::repair_coord`].
    pub repair_coordination: Option<crate::repair_coord::Mode>,
    pub repair_ask_secs: Option<i64>,
    pub repair_offer_secs: Option<i64>,
    pub repair_idle_secs: Option<i64>,
}

fn default_forge() -> String {
    "github".into()
}

/// Where a repository lives.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ForgeKind {
    #[default]
    GitHub,
    Gitea,
}

/// A forge server: where its API is, how lineworker signs in, which account it acts as. A
/// repository names it with `forge = "<name>"`; `github` and `gitea` still mean the default
/// GitHub and Gitea of the environment (`GITHUB_TOKEN`, `GITEA_URL`, `GITEA_TOKEN`).
/// Where a forge's repositories are discovered from, besides `owners`.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Discover {
    Installations,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ForgeSection {
    pub name: String,
    pub kind: ForgeKind,
    /// The server's address: the Gitea URL, or the API URL of GitHub Enterprise.
    pub url: Option<String>,
    /// A file with the token, so it never appears in an argument.
    pub token_file: Option<String>,
    /// The account the token acts as; see `[github] account`.
    pub account: Option<String>,
    /// A GitHub App instead of a token (GitHub only).
    pub app: Option<AppSection>,
    /// Serve every repository of these users or organizations (besides the `[[repository]]`
    /// entries), except archived repositories, forks and mirrors.
    #[serde(default)]
    pub owners: Vec<String>,
    /// `"installations"`: serve every repository the forge's GitHub App is installed on.
    pub discover: Option<Discover>,
    /// Patterns of `owner/name` (`*` is any text) a discovered repository must match; none
    /// means all.
    #[serde(default)]
    pub include: Vec<String>,
    /// Patterns of discovered repositories to leave out.
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub include_archived: bool,
    #[serde(default)]
    pub include_forks: bool,
    #[serde(default)]
    pub include_mirrors: bool,
}

/// The merge queue lineworker queues a green pull request into.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum MergeQueue {
    /// Never queue: a pull request nobody queued goes to a person.
    None,
    /// The forge's own: GitHub auto-merge or merge queue. GitHub only.
    Forge,
    /// `gitea-mq`, a queue that picks up a scheduled merge. Gitea only.
    GiteaMq,
    /// A queue that reacts to a label (`queue_label`), on any forge.
    Label,
}

impl MergeQueue {
    /// The queue of a forge when the configuration names none: GitHub has its own, Gitea has
    /// no queue lineworker can assume.
    pub fn default_for(forge: ForgeKind) -> MergeQueue {
        match forge {
            ForgeKind::GitHub => MergeQueue::Forge,
            ForgeKind::Gitea => MergeQueue::None,
        }
    }

    fn fits(self, forge: ForgeKind) -> bool {
        matches!(
            (self, forge),
            (MergeQueue::None | MergeQueue::Label, _)
                | (MergeQueue::Forge, ForgeKind::GitHub)
                | (MergeQueue::GiteaMq, ForgeKind::Gitea)
        )
    }
}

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

/// Whether chappe would take `name` as a project: lowercase letters, digits and `-`, at most
/// 32 characters.
fn valid_project(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The chappe project of `repo`: the one configured, or the repository's name in lowercase.
fn project_of(repo: &str, configured: Option<&str>) -> String {
    configured.map(str::to_string).unwrap_or_else(|| {
        repo.trim()
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_lowercase()
    })
}

impl File {
    pub fn parse(text: &str) -> Result<File, String> {
        let file: File = toml::from_str(text).map_err(|e| format!("the configuration: {e}"))?;
        if file.label.as_deref().is_some_and(|l| l.trim().is_empty()) {
            return Err("the configuration has an empty label".into());
        }
        if file
            .review_bots
            .as_deref()
            .is_some_and(|b| b.iter().any(|n| n.trim().is_empty()))
        {
            return Err("the configuration has an empty entry in review_bots".into());
        }
        if [&file.release_titles, &file.release_labels]
            .into_iter()
            .flatten()
            .any(|v| v.iter().any(|n| n.trim().is_empty()))
        {
            return Err(
                "the configuration has an empty entry in release_titles or release_labels".into(),
            );
        }
        file.check_forges()?;
        file.check_coordination()?;
        file.check_review()?;
        match file.state.as_deref() {
            None | Some("comments") => {}
            Some("checks") => {
                let app = file.github.as_ref().is_some_and(|g| g.app.is_some())
                    || file.forges.iter().any(|f| f.app.is_some());
                if !app {
                    return Err(
                        "state = \"checks\" needs a GitHub App ([github.app] or a [[forge]] app): \
                         a check run cannot be written with a token"
                            .into(),
                    );
                }
            }
            Some(other) => {
                return Err(format!(
                    "state is \"comments\" or \"checks\", not {other:?}"
                ));
            }
        }
        if let Some(model) = &file.model {
            model.check()?;
        }
        let methods = std::iter::once(&file.merge_method)
            .chain(file.repositories.iter().map(|r| &r.merge_method))
            .flatten();
        for m in methods {
            if !["squash", "merge", "rebase"].contains(&m.as_str()) {
                return Err(format!(
                    "a merge_method is squash, merge or rebase, not {m:?}"
                ));
            }
        }
        if let Some(w) = &file.webhook {
            if file.chappe.is_some() {
                return Err(
                    "there is a [chappe] and a [webhook] section: choose one notifier".into(),
                );
            }
            if w.url_file.trim().is_empty() {
                return Err("the webhook section has an empty url_file".into());
            }
            if w.wait_secs.is_some_and(|s| !(0..=86_400).contains(&s)) {
                return Err("the webhook section's wait_secs is from 0 to 86400 (a day)".into());
            }
            if w.digest_secs
                .is_some_and(|s| !(3_600..=604_800).contains(&s))
            {
                return Err(
                    "the webhook section's digest_secs is from 3600 (an hour) to 604800 (a week)"
                        .into(),
                );
            }
        }
        if let Some(c) = &file.chappe {
            if !(c.url.starts_with("https://") || c.url.starts_with("http://")) {
                return Err(format!(
                    "the chappe url is an http(s) address, not {:?}",
                    c.url
                ));
            }
            if c.token_file.trim().is_empty() {
                return Err("the chappe section has an empty token_file".into());
            }
            for (key, secs, max) in [
                ("wait_secs", c.wait_secs, 86_400),
                ("offer_secs", c.offer_secs, 86_400),
                ("handover_after_secs", c.handover_after_secs, 604_800),
            ] {
                if secs.is_some_and(|s| !(0..=max).contains(&s)) {
                    return Err(format!(
                        "the chappe section's {key} is from 0 to {max} seconds, so that the \
                         time a notice gives is clear"
                    ));
                }
            }
        }
        for (i, r) in file.repositories.iter().enumerate() {
            if file.chappe.is_none() && r.chappe_project.is_some() {
                return Err(format!(
                    "{:?} names a chappe_project, but there is no [chappe] section",
                    r.name
                ));
            }
            let project = project_of(&r.name, r.chappe_project.as_deref());
            if file.chappe.is_some() && !r.name.contains('*') && !valid_project(&project) {
                return Err(format!(
                    "the chappe project of {:?} would be {project:?}; chappe takes lowercase \
                     letters, digits and '-' up to 32 characters: set chappe_project",
                    r.name
                ));
            }
            if file.repositories[..i]
                .iter()
                .any(|o| o.name.trim().eq_ignore_ascii_case(r.name.trim()))
            {
                return Err(format!("the configuration names {:?} twice", r.name));
            }
            let blank = |v: &[String]| v.iter().any(|p| p.trim().is_empty());
            if [
                r.direct_push_authors.as_slice(),
                &r.direct_push_subjects,
                &r.infrastructure_jobs,
                &r.infrastructure_log_patterns,
                &r.skip_title_prefixes,
                r.review_bots.as_deref().unwrap_or(&[]),
                r.release_titles.as_deref().unwrap_or(&[]),
                r.release_labels.as_deref().unwrap_or(&[]),
            ]
            .into_iter()
            .any(blank)
            {
                return Err(format!(
                    "the configuration of {:?} has an empty entry in a list",
                    r.name
                ));
            }
            if r.review_marker
                .as_deref()
                .is_some_and(|m| m.trim().is_empty())
            {
                return Err(format!(
                    "the configuration of {:?} has an empty review_marker",
                    r.name
                ));
            }
            let Some((kind, forge)) = file.resolve(&r.forge) else {
                return Err(format!(
                    "{:?} names the forge {:?}, which is neither `github`, `gitea` nor a [[forge]]",
                    r.name, r.forge
                ));
            };
            if let Some(q) = r.merge_queue
                && !r.name.contains('*')
                && !q.fits(kind)
            {
                return Err(format!(
                    "the merge_queue of {:?} does not fit its forge ({kind:?}): use `forge` on GitHub and `gitea-mq` on Gitea, or `label` or `none`",
                    r.name
                ));
            }
            if let Some(repair) = &r.repair {
                let app = forge.map_or_else(
                    || file.github.as_ref().is_some_and(|g| g.app.is_some()),
                    |f| f.app.is_some(),
                );
                let runner = repair.config(&r.name)?.runner;
                crate::repair_job::check_forge(&runner, &r.name, kind == ForgeKind::Gitea, app)?;
                if repair.model.is_some()
                    && matches!(runner, crate::repair_job::RepairRunner::KubernetesJob(_))
                    && file
                        .model
                        .as_ref()
                        .is_some_and(|m| m.shares() != (None, None))
                {
                    return Err(format!(
                        "the repair of {:?} runs its model in a kubernetes-job, which cannot read \
                         the subscription's usage: remove subscription_max_share_*",
                        r.name
                    ));
                }
                if repair.model.is_some() && file.model.is_none() {
                    return Err(format!(
                        "the repair of {:?} has a model section but the file has no [model]",
                        r.name
                    ));
                }
            }
            let label_queue = r.merge_queue == Some(MergeQueue::Label);
            match r.queue_label.as_deref().map(str::trim) {
                Some("") => {
                    return Err(format!(
                        "the configuration of {:?} has an empty queue_label",
                        r.name
                    ));
                }
                None if label_queue => {
                    return Err(format!(
                        "the configuration of {:?} has merge_queue = \"label\" without a queue_label",
                        r.name
                    ));
                }
                // Handing a pull request to a person must not queue it.
                Some(l)
                    if l.eq_ignore_ascii_case(
                        file.label
                            .as_deref()
                            .unwrap_or(&Config::default().label)
                            .trim(),
                    ) =>
                {
                    return Err(format!(
                        "the queue_label of {:?} is the label of a hand-off to a person",
                        r.name
                    ));
                }
                Some(_) if !label_queue => {
                    return Err(format!(
                        "the configuration of {:?} has a queue_label without merge_queue = \"label\"",
                        r.name
                    ));
                }
                _ => {}
            }
            if r.not_queued_secs.is_some_and(|s| s < 0) {
                return Err(format!(
                    "the configuration of {:?} has a negative not_queued_secs",
                    r.name
                ));
            }
            if r.quiet_secs.is_some_and(|s| s < 0) {
                return Err(format!(
                    "the configuration of {:?} has a negative quiet_secs",
                    r.name
                ));
            }
            if r.infrastructure_fast_failure_secs.is_some_and(|s| s < 0) {
                return Err(format!(
                    "the configuration of {:?} has a negative infrastructure_fast_failure_secs",
                    r.name
                ));
            }
        }
        Ok(file)
    }

    /// Whether the file says anything about `repo`.
    pub fn names(&self, repo: &str) -> bool {
        self.repository(repo).is_some()
    }

    /// The kind and the section of the forge a repository names: a `[[forge]]` of that name, or
    /// the default GitHub or Gitea (no section).
    pub fn resolve(&self, forge: &str) -> Option<(ForgeKind, Option<&ForgeSection>)> {
        let forge = forge.trim();
        if let Some(s) = self
            .forges
            .iter()
            .find(|s| s.name.trim().eq_ignore_ascii_case(forge))
        {
            return Some((s.kind, Some(s)));
        }
        match forge.to_ascii_lowercase().as_str() {
            "github" => Some((ForgeKind::GitHub, None)),
            "gitea" => Some((ForgeKind::Gitea, None)),
            _ => None,
        }
    }

    /// The kind of a repository's forge (valid once the file is parsed).
    pub fn kind_of(&self, r: &Repository) -> ForgeKind {
        self.resolve(&r.forge).map_or(ForgeKind::GitHub, |(k, _)| k)
    }

    fn check_forges(&self) -> Result<(), String> {
        for (i, f) in self.forges.iter().enumerate() {
            let name = f.name.trim();
            if name.is_empty() {
                return Err("a [[forge]] has an empty name".into());
            }
            if self.forges[..i]
                .iter()
                .any(|o| o.name.trim().eq_ignore_ascii_case(name))
            {
                return Err(format!("the configuration names the forge {name:?} twice"));
            }
            let own_kind = match name.to_ascii_lowercase().as_str() {
                "github" => Some(ForgeKind::GitHub),
                "gitea" => Some(ForgeKind::Gitea),
                _ => None,
            };
            if own_kind.is_some_and(|k| k != f.kind) {
                return Err(format!(
                    "the forge {name:?} is of kind {:?}: that name belongs to the other kind",
                    f.kind
                ));
            }
            let blank = |v: &Option<String>| v.as_deref().is_some_and(|s| s.trim().is_empty());
            if blank(&f.url) || blank(&f.token_file) || blank(&f.account) {
                return Err(format!(
                    "the forge {name:?} has an empty url, token_file or account"
                ));
            }
            let any_blank = |v: &[String]| v.iter().any(|s| s.trim().is_empty());
            if any_blank(&f.owners) || any_blank(&f.include) || any_blank(&f.exclude) {
                return Err(format!(
                    "the forge {name:?} has an empty entry in owners, include or exclude"
                ));
            }
            if f.discover.is_some() && f.app.is_none() {
                return Err(format!(
                    "the forge {name:?} discovers installations, which needs an app"
                ));
            }
            if f.app.is_some() && !f.owners.is_empty() {
                return Err(format!(
                    "the forge {name:?} has an app and owners; an app's repositories are \
                     those of its installations (discover = \"installations\")"
                ));
            }
            if f.app.is_some() && f.kind != ForgeKind::GitHub {
                return Err(format!(
                    "the forge {name:?} has an app, which only GitHub has"
                ));
            }
            if f.app.is_some() && f.token_file.is_some() {
                return Err(format!(
                    "the forge {name:?} has both an app and a token_file"
                ));
            }
        }
        Ok(())
    }

    /// What the file says about `repo`: the entry of that name, else the first entry whose name
    /// is a pattern (`*`) matching it.
    pub(crate) fn repository(&self, repo: &str) -> Option<&Repository> {
        self.repositories
            .iter()
            .find(|r| r.name.trim().eq_ignore_ascii_case(repo))
            .or_else(|| {
                let repo = repo.to_lowercase();
                self.repositories.iter().find(|r| {
                    r.name.contains('*')
                        && crate::mainline::glob(&r.name.trim().to_lowercase(), &repo)
                })
            })
    }

    /// The repair without a model of `repo` served on the forge named `forge`, when its entry
    /// has a `[repository.repair]`.
    pub fn repair_for_on(
        &self,
        repo: &str,
        forge: &str,
    ) -> Option<crate::repair_decide::RepairConfig> {
        let r = self.repository(repo)?;
        let mut config = r.repair.as_ref()?.config(&r.name).ok()?;
        config.on_gitea = self.resolve(forge).map(|(k, _)| k) == Some(ForgeKind::Gitea);
        if let (Some(m), Some(access)) = (&mut config.model, &self.model) {
            m.access = access.clone();
        }
        Some(config)
    }

    /// [`File::repair_for_on`] on the forge the repository's entry names.
    pub fn repair_for(&self, repo: &str) -> Option<crate::repair_decide::RepairConfig> {
        let forge = self.repository(repo)?.forge.clone();
        self.repair_for_on(repo, &forge)
    }

    /// The configuration of one repository: the defaults with what the file says about it.
    pub fn for_repository(&self, repo: &str) -> Config {
        let kind = self.repository(repo).map(|r| self.kind_of(r));
        self.build(repo, kind)
    }

    /// The configuration of a repository served on the forge named `forge` (a discovered one
    /// has no entry that says where it lives).
    pub fn for_repository_on(&self, repo: &str, forge: &str) -> Config {
        let kind = self.resolve(forge).map_or(ForgeKind::GitHub, |(k, _)| k);
        self.build(repo, Some(kind))
    }

    fn build(&self, repo: &str, kind: Option<ForgeKind>) -> Config {
        let mut config = Config::default();
        if let Some(kind) = kind {
            config.queue_enabled = MergeQueue::default_for(kind) != MergeQueue::None;
        }
        if let Some(label) = &self.label {
            config.label = label.clone();
        }
        if let Some(method) = &self.merge_method {
            config.merge_method = method.clone();
        }
        if let Some(bots) = &self.review_bots {
            config.rules.review_bots = bots.clone();
        }
        let named = self.repository(repo);
        let defaults = Rules::default();
        let pick = |own: Option<&Vec<String>>, top: &Option<Vec<String>>, default: &[String]| {
            own.or(top.as_ref())
                .cloned()
                .unwrap_or_else(|| default.to_vec())
        };
        let titles = pick(
            named.and_then(|r| r.release_titles.as_ref()),
            &self.release_titles,
            &defaults.not_ready_prefixes[OWN..],
        );
        let labels = pick(
            named.and_then(|r| r.release_labels.as_ref()),
            &self.release_labels,
            &defaults.skip_labels[OWN..],
        );
        config.rules.set_release(&titles, &labels);
        config.coordination = self.coordination_for(repo);
        if let Some(c) = &self.chappe {
            let project = project_of(repo, named.and_then(|r| r.chappe_project.as_deref()));
            config.notify = valid_project(&project).then(|| NotifyTo {
                project,
                repo: named
                    .filter(|r| !r.name.contains('*'))
                    .map_or(repo, |r| r.name.trim())
                    .to_string(),
            });
            if let Some(secs) = c.wait_secs {
                config.author_wait_secs = secs;
            }
            config.offer_secs = Some(c.offer_secs.unwrap_or(3600)).filter(|&s| s > 0);
            config.handover_after_secs = Some(c.handover_after_secs.unwrap_or(14_400))
                .filter(|&s| s > 0 && config.offer_secs.is_some());
        }
        if let Some(w) = &self.webhook {
            // A webhook has no projects: the repository stands for it.
            config.notify = Some(NotifyTo {
                project: repo.to_string(),
                repo: repo.to_string(),
            });
            if let Some(secs) = w.wait_secs {
                config.author_wait_secs = secs;
            }
        }
        if let Some(r) = named {
            config.direct_pushes = DirectPushRules {
                authors: r.direct_push_authors.clone(),
                subjects: r.direct_push_subjects.clone(),
            };
            if let Some(method) = &r.merge_method {
                config.merge_method = method.clone();
            }
            if let Some(bots) = &r.review_bots {
                config.rules.review_bots = bots.clone();
            }
            config.rules.review_marker = r.review_marker.clone();
            config
                .rules
                .not_ready_prefixes
                .extend(r.skip_title_prefixes.iter().cloned());
            if let Some(secs) = r.quiet_secs {
                config.act_after_secs = secs;
            }
            config.not_queued_after_secs = r.not_queued_secs;
            // A queue of the wrong kind (a pattern entry matching another forge) is ignored.
            if let Some(q) = r.merge_queue
                && kind.is_none_or(|k| q.fits(k))
            {
                config.queue_enabled = q != MergeQueue::None;
                config.queue_label = r.queue_label.as_deref().map(|l| l.trim().to_string());
            }
            let infra = &mut config.infrastructure;
            if let Some(secs) = r.infrastructure_fast_failure_secs {
                infra.fast_failure_secs = secs;
            }
            infra.jobs = r.infrastructure_jobs.clone();
            infra
                .log_patterns
                .extend(r.infrastructure_log_patterns.iter().cloned());
        }
        config
    }
}

#[cfg(test)]
#[path = "config_test.rs"]
mod tests;
