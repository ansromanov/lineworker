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
//! # Title prefixes of pull requests lineworker leaves alone, added to "WIP:", "Draft:" and
//! # those of release pull requests.
//! skip_title_prefixes = ["deploy:"]
//! merge_method = "merge"   # this repository only
//! # The queue lineworker queues into: `none`, `forge` (GitHub's own; the default on GitHub)
//! # or `gitea-mq` (Gitea only; the default on Gitea is `none`).
//! merge_queue = "forge"
//! # Review bots whose unresolved threads block a pull request (default none: set it here for
//! # every repository, or per repository), and the
//! # text an author's comment holds once it reviewed its pull request (not checked by default).
//! review_bots = ["kilo-code-bot"]
//! review_marker = "<!-- code-review: done -->"
//! # The chappe project of the repository, when chappe is configured (default: the repository's
//! # name in lowercase).
//! chappe_project = "deploy"
//!
//! # Optional: tell the author's working session through chappe first and wait `wait_secs`
//! # (default 600, at most a day) before acting. The token is read from `token_file`; without this section
//! # the notifier is `none`.
//! [chappe]
//! url = "https://chappe.example.com"
//! token_file = "/etc/lineworker/chappe-token"
//! wait_secs = 600
//! ```

use serde::Deserialize;

use crate::decide::{Config, NotifyTo};
use crate::mainline::DirectPushRules;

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
    #[serde(default, rename = "repository")]
    pub repositories: Vec<Repository>,
    /// Forge servers repositories can name; without any, `github` and `gitea` are the
    /// environment's.
    #[serde(default, rename = "forge")]
    pub forges: Vec<ForgeSection>,
    /// The chappe notifier; `None` is the notifier `none`.
    pub chappe: Option<ChappeSection>,
    /// How lineworker authenticates to GitHub when the environment's token is not enough.
    pub github: Option<GithubSection>,
    /// The Gitea server's settings (its URL and token come from the environment).
    pub gitea: Option<GiteaSection>,
}

/// The `[github]` section.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GithubSection {
    /// Act as a GitHub App; it wins over `GITHUB_TOKEN` when both are set.
    pub app: Option<AppSection>,
    /// The account the token acts as, for a token that cannot read `/user`: only its markers
    /// are trusted. Without it and without a readable account a repository is refused.
    pub account: Option<String>,
}

/// The `[gitea]` section.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GiteaSection {
    /// The account the token acts as; see [`GithubSection::account`].
    pub account: Option<String>,
}

/// A GitHub App installed on every owner whose repositories lineworker serves.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AppSection {
    pub app_id: u64,
    /// A PEM file with the app's private key, so the key never appears in an argument.
    pub private_key_file: String,
}

/// Where chappe is and how lineworker authenticates to it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ChappeSection {
    /// The service, for example `https://chappe.example.com`.
    pub url: String,
    /// A file holding the token, so the token never appears in an argument or this file.
    pub token_file: String,
    /// How long to leave a pull request alone after telling its author's working session.
    pub wait_secs: Option<i64>,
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
            (MergeQueue::None, _)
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
    /// default for GitHub) or `gitea-mq` (Gitea only; Gitea's default is `none`).
    pub merge_queue: Option<MergeQueue>,
    #[serde(default)]
    pub direct_push_authors: Vec<String>,
    #[serde(default)]
    pub direct_push_subjects: Vec<String>,
    pub infrastructure_fast_failure_secs: Option<i64>,
    /// How long a pull request stays in one class, with no push or comment of its author, before
    /// lineworker acts (default 600). Longer where nobody tells lineworker who works on a branch.
    pub quiet_secs: Option<i64>,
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
    pub review_marker: Option<String>,
    /// The chappe project of the repository; default its name in lowercase.
    pub chappe_project: Option<String>,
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
        file.check_forges()?;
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
            if c.wait_secs.is_some_and(|s| !(0..=86_400).contains(&s)) {
                return Err(
                    "the chappe section's wait_secs is from 0 to 86400 (a day), so that the \
                     time a notice gives is clear"
                        .into(),
                );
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
            if file.chappe.is_some() && !valid_project(&project) {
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
            let Some((kind, _)) = file.resolve(&r.forge) else {
                return Err(format!(
                    "{:?} names the forge {:?}, which is neither `github`, `gitea` nor a [[forge]]",
                    r.name, r.forge
                ));
            };
            if let Some(q) = r.merge_queue
                && !q.fits(kind)
            {
                return Err(format!(
                    "the merge_queue of {:?} does not fit its forge ({kind:?}): use `forge` on GitHub and `gitea-mq` on Gitea, or `none`",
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

    fn repository(&self, repo: &str) -> Option<&Repository> {
        self.repositories
            .iter()
            .find(|r| r.name.trim().eq_ignore_ascii_case(repo))
    }

    /// The configuration of one repository: the defaults with what the file says about it.
    pub fn for_repository(&self, repo: &str) -> Config {
        let mut config = Config::default();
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
        if let Some(c) = &self.chappe {
            let project = project_of(repo, named.and_then(|r| r.chappe_project.as_deref()));
            config.notify = valid_project(&project).then(|| NotifyTo {
                project,
                repo: named.map_or(repo, |r| r.name.trim()).to_string(),
            });
            if let Some(secs) = c.wait_secs {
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
            config.queue_enabled = r
                .merge_queue
                .unwrap_or_else(|| MergeQueue::default_for(self.kind_of(r)))
                != MergeQueue::None;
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
mod tests {
    use super::*;

    #[test]
    fn a_github_app_is_read_from_the_github_section() {
        let file = File::parse(
            r#"
            [github.app]
            app_id = 123456
            private_key_file = "/secrets/key.pem"

            [[repository]]
            name = "acme/deploy"
            "#,
        )
        .unwrap();
        let app = file.github.unwrap().app.unwrap();
        assert_eq!(app.app_id, 123456);
        assert_eq!(app.private_key_file, "/secrets/key.pem");
        assert_eq!(File::parse("").unwrap().github, None);
    }

    #[test]
    fn the_account_of_each_forge_is_named_in_its_section() {
        let file = File::parse("[github]\naccount = \"bot\"\n[gitea]\naccount = \"lineworker\"\n")
            .unwrap();
        assert_eq!(file.github.unwrap().account.as_deref(), Some("bot"));
        assert_eq!(file.gitea.unwrap().account.as_deref(), Some("lineworker"));
        assert!(File::parse("[gitea]\nacount = \"x\"\n").is_err());
    }

    #[test]
    fn a_misspelt_github_app_key_is_an_error() {
        let e = File::parse("[github.app]\napp_id = 1\nprivate_key = \"x\"\n").unwrap_err();
        assert!(e.contains("private_key"), "{e}");
        assert!(File::parse("[github.app]\napp_id = 1\n").is_err());
    }

    #[test]
    fn a_repository_gets_its_own_direct_push_rules() {
        let file = File::parse(
            r#"
            [[repository]]
            name = "Acme/Deploy"
            direct_push_authors = ["fluxcdbot"]
            direct_push_subjects = ["chore(*): update image to *"]

            [[repository]]
            name = "acme/shop"
            "#,
        )
        .unwrap();
        let deploy = file.for_repository("acme/deploy");
        assert_eq!(deploy.direct_pushes.authors, vec!["fluxcdbot".to_string()]);
        assert_eq!(
            deploy.direct_pushes.subjects,
            vec!["chore(*): update image to *".to_string()]
        );
        assert_eq!(
            file.for_repository("acme/shop").direct_pushes,
            DirectPushRules::default()
        );
        assert_eq!(file.for_repository("other/repo"), Config::default());
        assert!(file.names("acme/deploy") && !file.names("other/repo"));
        assert_eq!(File::parse("").unwrap(), File::default());
    }

    #[test]
    fn act_mode_settings_apply_to_every_repository() {
        let file = File::parse(
            r#"
            label = "needs a human"
            merge_method = "rebase"
            [[repository]]
            name = "acme/shop"
            forge = "gitea"
            merge_method = "merge"
            [[repository]]
            name = "acme/web"
            skip_title_prefixes = ["deploy:"]
            review_bots = ["review-bot"]
            review_marker = "<!-- code-review: done -->"
            "#,
        )
        .unwrap();
        let config = file.for_repository("acme/web");
        assert_eq!(
            (config.label.as_str(), config.merge_method.as_str()),
            ("needs a human", "rebase")
        );
        assert!(
            config
                .rules
                .not_ready_prefixes
                .contains(&"deploy:".to_string())
        );
        assert!(
            config
                .rules
                .not_ready_prefixes
                .contains(&"wip:".to_string())
        );
        assert_eq!(file.for_repository("acme/shop").merge_method, "merge");
        assert_eq!(config.rules.review_bots, vec!["review-bot".to_string()]);
        assert_eq!(
            config.rules.review_marker.as_deref(),
            Some("<!-- code-review: done -->")
        );
        assert_eq!(
            file.for_repository("acme/shop").rules.review_bots,
            Vec::<String>::new()
        );
        assert!(File::parse("[[repository]]\nname = \"a/b\"\nreview_marker = \" \"\n").is_err());
        let forges: Vec<_> = file.repositories.iter().map(|r| file.kind_of(r)).collect();
        assert_eq!(forges, vec![ForgeKind::Gitea, ForgeKind::GitHub]);
        assert_eq!(Config::default().label, "lineworker: needs a person");
        assert!(File::parse("merge_method = \"fast\"\n").is_err());
        assert!(File::parse("[[repository]]\nname = \"a/b\"\nmerge_method = \"x\"\n").is_err());
        assert!(File::parse("label = \" \"\n").is_err());
        assert!(File::parse("[[repository]]\nname = \"a/b\"\nforge = \"gitlab\"\n").is_err());
    }

    #[test]
    fn a_misspelt_key_is_an_error_not_a_silent_default() {
        let err = File::parse("[[repository]]\nname = \"a/b\"\ndirect_push_author = [\"x\"]\n")
            .unwrap_err();
        assert!(err.contains("direct_push_author"), "{err}");
        assert!(File::parse("[[repository]]\n").is_err());
        let twice = "[[repository]]\nname = \"a/b\"\n[[repository]]\nname = \"A/B \"\n";
        assert!(File::parse(twice).unwrap_err().contains("twice"));
        let blank = "[[repository]]\nname = \"a/b\"\ndirect_push_authors = [\"\"]\n";
        assert!(File::parse(blank).unwrap_err().contains("empty"));
        let negative = "[[repository]]\nname = \"a/b\"\ninfrastructure_fast_failure_secs = -1\n";
        assert!(File::parse(negative).unwrap_err().contains("negative"));
    }

    #[test]
    fn repositories_name_the_forge_server_they_live_on() {
        let file = File::parse(
            r#"
            [[forge]]
            name = "home"
            kind = "gitea"
            url = "https://git.example.com"
            token_file = "/etc/lineworker/home-token"
            account = "lineworker"
            [[forge]]
            name = "work"
            kind = "gitea"
            url = "https://git.work.example"
            [[forge]]
            name = "ghe"
            kind = "github"
            url = "https://ghe.example/api/v3"
            [forge.app]
            app_id = 7
            private_key_file = "/k.pem"

            [[repository]]
            name = "a/b"
            forge = "home"
            [[repository]]
            name = "a/c"
            forge = "work"
            [[repository]]
            name = "a/d"
            forge = "ghe"
            [[repository]]
            name = "a/e"
            [[repository]]
            name = "a/f"
            forge = "gitea"
            "#,
        )
        .unwrap();
        let kinds: Vec<_> = file.repositories.iter().map(|r| file.kind_of(r)).collect();
        use ForgeKind::*;
        assert_eq!(kinds, vec![Gitea, Gitea, GitHub, GitHub, Gitea]);
        let (_, home) = file.resolve("HOME").unwrap();
        assert_eq!(home.unwrap().account.as_deref(), Some("lineworker"));
        // `github` and `gitea` without a section are the environment's.
        assert!(file.resolve("gitea").unwrap().1.is_none());
        assert!(file.resolve("nowhere").is_none());
        // The queue default follows the kind of the named server.
        assert!(!file.for_repository("a/b").queue_enabled);
        assert!(file.for_repository("a/d").queue_enabled);
    }

    #[test]
    fn a_forge_section_is_checked() {
        let repo = "[[repository]]\nname = \"a/b\"\nforge = \"nowhere\"\n";
        assert!(File::parse(repo).unwrap_err().contains("nowhere"));
        let twice = "[[forge]]\nname = \"h\"\nkind = \"gitea\"\n[[forge]]\nname = \"H\"\nkind = \"gitea\"\n";
        assert!(File::parse(twice).unwrap_err().contains("twice"));
        let steals = "[[forge]]\nname = \"gitea\"\nkind = \"github\"\n";
        assert!(File::parse(steals).unwrap_err().contains("other kind"));
        let app = "[[forge]]\nname = \"h\"\nkind = \"gitea\"\n[forge.app]\napp_id = 1\nprivate_key_file = \"k\"\n";
        assert!(File::parse(app).unwrap_err().contains("only GitHub"));
        let both = "[[forge]]\nname = \"h\"\nkind = \"github\"\ntoken_file = \"t\"\n[forge.app]\napp_id = 1\nprivate_key_file = \"k\"\n";
        assert!(File::parse(both).unwrap_err().contains("both"));
        let blank = "[[forge]]\nname = \"h\"\nkind = \"gitea\"\nurl = \" \"\n";
        assert!(File::parse(blank).unwrap_err().contains("empty"));
        assert!(File::parse("[[forge]]\nname = \"h\"\nkind = \"gitea\"\ntoken = \"x\"\n").is_err());
        // A named merge queue must fit the kind of the named server.
        let queue = "[[forge]]\nname = \"h\"\nkind = \"gitea\"\n[[repository]]\nname = \"a/b\"\nforge = \"h\"\nmerge_queue = \"forge\"\n";
        assert!(File::parse(queue).unwrap_err().contains("merge_queue"));
    }

    #[test]
    fn the_merge_queue_is_forge_native_on_github_and_none_on_gitea_unless_named() {
        let file = File::parse(
            r#"
            [[repository]]
            name = "a/gh"
            [[repository]]
            name = "a/gh-off"
            merge_queue = "none"
            [[repository]]
            name = "a/gt"
            forge = "gitea"
            [[repository]]
            name = "a/gt-mq"
            forge = "gitea"
            merge_queue = "gitea-mq"
            "#,
        )
        .unwrap();
        let on = |r: &str| file.for_repository(r).queue_enabled;
        assert!(on("a/gh") && !on("a/gh-off") && !on("a/gt") && on("a/gt-mq"));
        // A repository the file does not name keeps the defaults (a scan without a file).
        assert!(Config::default().queue_enabled);
    }

    #[test]
    fn a_queue_of_another_forge_is_an_error() {
        let gh = "[[repository]]\nname = \"a/b\"\nmerge_queue = \"gitea-mq\"\n";
        assert!(File::parse(gh).unwrap_err().contains("merge_queue"));
        let gt = "[[repository]]\nname = \"a/b\"\nforge = \"gitea\"\nmerge_queue = \"forge\"\n";
        assert!(File::parse(gt).unwrap_err().contains("merge_queue"));
        assert!(
            File::parse("[[repository]]\nname = \"a/b\"\nmerge_queue = \"mystery\"\n").is_err()
        );
    }

    #[test]
    fn no_review_bot_is_assumed_and_one_default_can_be_set_for_all() {
        let none = File::parse("[[repository]]\nname = \"a/b\"\n").unwrap();
        assert!(none.for_repository("a/b").rules.review_bots.is_empty());
        assert!(
            File::parse("review_bots = [\"\"]\n")
                .unwrap_err()
                .contains("review_bots")
        );
        assert!(Config::default().rules.review_bots.is_empty());
        let file = File::parse(
            "review_bots = [\"bot-a\"]\n[[repository]]\nname = \"a/b\"\n[[repository]]\nname = \"a/c\"\nreview_bots = []\n[[repository]]\nname = \"a/d\"\nreview_bots = [\"bot-d\"]\n",
        )
        .unwrap();
        assert_eq!(file.for_repository("a/b").rules.review_bots, vec!["bot-a"]);
        assert!(file.for_repository("a/c").rules.review_bots.is_empty());
        assert_eq!(file.for_repository("a/d").rules.review_bots, vec!["bot-d"]);
    }

    #[test]
    fn a_failing_repository_fails_the_run_by_default() {
        assert_eq!(File::default().fail_on_repository_error, None);
        let file = File::parse("fail_on_repository_error = false\n").unwrap();
        assert_eq!(file.fail_on_repository_error, Some(false));
    }

    #[test]
    fn the_quiet_time_is_a_per_repository_key_defaulting_to_ten_minutes() {
        let file = File::parse(
            "[[repository]]\nname = \"a/b\"\nquiet_secs = 1800\n[[repository]]\nname = \"a/c\"\n",
        )
        .unwrap();
        assert_eq!(file.for_repository("a/b").act_after_secs, 1800);
        assert_eq!(file.for_repository("a/c").act_after_secs, 600);
        assert_eq!(file.for_repository("x/y").act_after_secs, 600);
        let negative = "[[repository]]\nname = \"a/b\"\nquiet_secs = -1\n";
        assert!(File::parse(negative).unwrap_err().contains("quiet_secs"));
    }

    #[test]
    fn a_repository_adds_to_what_tells_an_infrastructure_failure() {
        let file = File::parse(
            r#"
            [[repository]]
            name = "acme/shop"
            infrastructure_fast_failure_secs = 1
            infrastructure_jobs = ["*setup*"]
            infrastructure_log_patterns = ["registry unavailable"]
            "#,
        )
        .unwrap();
        let infra = file.for_repository("acme/shop").infrastructure;
        assert_eq!(infra.fast_failure_secs, 1);
        assert_eq!(infra.jobs, vec!["*setup*".to_string()]);
        assert!(infra.names("Registry Unavailable") && infra.names("remote not found"));
    }

    #[test]
    fn a_chappe_section_turns_the_notifier_on() {
        let file = File::parse(
            r#"
            [chappe]
            url = "https://chappe.example.com"
            token_file = "/etc/lineworker/chappe-token"
            wait_secs = 900
            [[repository]]
            name = "Acme/Shop_Front"
            chappe_project = "shop"
            [[repository]]
            name = "acme/deploy"
            "#,
        )
        .unwrap();
        let chappe = file.chappe.as_ref().unwrap();
        assert_eq!(chappe.url, "https://chappe.example.com");
        assert_eq!(chappe.token_file, "/etc/lineworker/chappe-token");
        let shop = file.for_repository("acme/shop_front");
        assert_eq!(
            shop.notify,
            Some(NotifyTo {
                project: "shop".into(),
                repo: "Acme/Shop_Front".into()
            })
        );
        assert_eq!(shop.author_wait_secs, 900);
        // The project is the repository's name in lowercase unless it says otherwise.
        let deploy = file.for_repository("acme/deploy");
        assert_eq!(deploy.notify.unwrap().project, "deploy");
        // A repository the file does not name is told about too.
        assert_eq!(
            file.for_repository("acme/web").notify.unwrap().project,
            "web"
        );
        // Without the section the notifier is `none`.
        let none = File::parse("[[repository]]\nname = \"acme/shop\"\n").unwrap();
        assert_eq!(none.for_repository("acme/shop").notify, None);
        assert_eq!(Config::default().notify, None);
    }

    #[test]
    fn a_bad_chappe_section_is_an_error() {
        let section = "[chappe]\nurl = \"https://c.example\"\ntoken_file = \"/t\"\n";
        // The token is a file, never a value in the configuration.
        let token = format!("{section}token = \"abc\"\n");
        assert!(File::parse(&token).unwrap_err().contains("token"));
        assert!(File::parse("[chappe]\nurl = \"https://c.example\"\n").is_err());
        let blank = "[chappe]\nurl = \"https://c.example\"\ntoken_file = \" \"\n";
        assert!(File::parse(blank).unwrap_err().contains("token_file"));
        let ftp = "[chappe]\nurl = \"ftp://c.example\"\ntoken_file = \"/t\"\n";
        assert!(File::parse(ftp).unwrap_err().contains("url"));
        let long = format!("{section}wait_secs = 86401\n");
        assert!(File::parse(&long).unwrap_err().contains("wait_secs"));
        let negative = format!("{section}wait_secs = -5\n");
        assert!(File::parse(&negative).unwrap_err().contains("wait_secs"));
        assert!(File::parse(&format!("{section}wait_secs = 86400\n")).is_ok());
        // A project chappe would refuse is said at once.
        let bad = format!("{section}[[repository]]\nname = \"acme/Shop.Front\"\n");
        assert!(
            File::parse(&bad).unwrap_err().contains("chappe_project"),
            "{bad}"
        );
        let bad = format!("{section}[[repository]]\nname = \"a/b\"\nchappe_project = \"B C\"\n");
        assert!(File::parse(&bad).unwrap_err().contains("chappe_project"));
        // Without a chappe section a project means nothing and is refused.
        let lone = "[[repository]]\nname = \"a/b\"\nchappe_project = \"b\"\n";
        assert!(File::parse(lone).unwrap_err().contains("[chappe]"));
    }
}
