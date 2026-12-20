//! The small sections of the configuration file that name an account, an app or a notifier.

use serde::Deserialize;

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
    /// How long a pull request nobody works on is offered to the project's developers before
    /// the hand-over (default 3600; 0 hands it over at once).
    pub offer_secs: Option<i64>,
    /// How long an offered pull request has no new push before the hand-over (default 14400;
    /// 0 adds no wait beyond the `offer_secs` grace).
    pub handover_after_secs: Option<i64>,
    /// Send one digest to the owner this often, in seconds (default 3600 for a webhook, 72000 for chappe, which takes one digest per 20 hours; an hour to a week).
    /// It includes pull requests that reached the owner stage since the last successful digest.
    pub digest_secs: Option<i64>,
}

/// The `[webhook]` section: where hand-overs are POSTed.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WebhookSection {
    /// A file holding the URL (it often holds a secret, so it is not in this file).
    pub url_file: String,
    /// How long to leave a pull request alone after a hand-over notice.
    pub wait_secs: Option<i64>,
    /// POST one plain-text digest this often, in seconds (default 3600 for a webhook, 72000 for chappe, which takes one digest per 20 hours; an hour to a week). It
    /// includes pull requests that reached the owner stage since the last successful digest.
    pub digest_secs: Option<i64>,
}

/// The `[owner_digest]` section. Without it nothing is collected or sent to the owner: a pull
/// request that needs a person only gets the label.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct OwnerDigestSection {
    /// Collect owner-stage pull requests and send the digest through the notifier (default off).
    pub enabled: Option<bool>,
    /// Reserved for the pinned-issue transport, a later slice; ignored with a warning.
    pub issue: Option<u64>,
    /// An extra push channel to the owner (default off); reserved, nothing uses it yet.
    pub notify: Option<bool>,
}

/// Whether `secs` is a digest period: an hour to a week.
pub(crate) fn digest_period_check(section: &str, secs: Option<i64>) -> Result<(), String> {
    if secs.is_none_or(|s| (3_600..=604_800).contains(&s)) {
        return Ok(());
    }
    Err(format!(
        "the {section} section's digest_secs is from 3600 (an hour) to 604800 (a week)"
    ))
}

/// The chappe project the digest comes from: that of the first repository named without a `*`.
pub fn digest_project(repositories: &[crate::config::Repository]) -> Option<String> {
    let r = repositories.iter().find(|r| !r.name.contains('*'))?;
    Some(project_of(&r.name, r.chappe_project.as_deref()))
}

/// Whether chappe would take `name` as a project: lowercase letters, digits and `-`, at most
/// 32 characters.
pub(crate) fn valid_project(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The chappe project of `repo`: the one configured, or the repository's name in lowercase.
pub(crate) fn project_of(repo: &str, configured: Option<&str>) -> String {
    configured.map(str::to_string).unwrap_or_else(|| {
        repo.trim()
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_lowercase()
    })
}
