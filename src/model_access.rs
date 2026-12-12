//! How a model step is paid for, and whose pull requests may use it.
//!
//! The default is an API key. A Claude subscription is an explicit personal mode: it must be
//! declared `personal_use = true` and names the authors whose pull requests may go through it,
//! so a deployment serving other people's pull requests never routes them through a
//! subscription (a subscription is for individual use). The repair with a model
//! (`src/model_repair.rs`) asks [`ModelSection::permits`]; the configuration is checked at start.

use serde::Deserialize;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Auth {
    /// `ANTHROPIC_API_KEY`, or the key in `api_key_file`.
    #[default]
    ApiKey,
    /// A subscription token (`claude setup-token`), for the owner's own pull requests.
    Subscription,
}

/// The `[model]` section.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ModelSection {
    #[serde(default)]
    pub auth: Auth,
    /// A file with the API key, so it never appears in an argument or the environment of a
    /// listing; without it `ANTHROPIC_API_KEY` is read.
    pub api_key_file: Option<String>,
    /// Required for `auth = "subscription"`: the owner states that only their own pull requests
    /// go through it.
    #[serde(default)]
    pub personal_use: bool,
    /// With a subscription: the authors (logins) whose pull requests may use it.
    #[serde(default)]
    pub subscription_authors: Vec<String>,
    /// With a subscription: a file with the token of `claude setup-token`; without it
    /// `CLAUDE_CODE_OAUTH_TOKEN` is read.
    pub token_file: Option<String>,
    /// Model repairs within 24 hours across every repository and forge, counted in
    /// `store_file` (closed pull requests included); unset: no such limit.
    pub repairs_per_day: Option<usize>,
    /// The file of the state store ([`crate::store::FileStore`]); `repairs_per_day` needs it.
    pub store_file: Option<String>,
}

impl ModelSection {
    /// The mistakes a configuration can have, checked at start.
    pub fn check(&self) -> Result<(), String> {
        if self.repairs_per_day == Some(0) {
            return Err("repairs_per_day = 0; remove it to turn the limit off".into());
        }
        if self
            .store_file
            .as_deref()
            .is_some_and(|f| f.trim().is_empty())
        {
            return Err("store_file is empty".into());
        }
        if self.repairs_per_day.is_some() && self.store_file.is_none() {
            return Err(
                "repairs_per_day needs store_file: a daily limit must survive a \
                        restart"
                    .into(),
            );
        }
        match self.auth {
            Auth::ApiKey => {
                if self.personal_use
                    || !self.subscription_authors.is_empty()
                    || self.token_file.is_some()
                {
                    return Err(
                        "personal_use, subscription_authors and token_file belong to auth = \
                         \"subscription\""
                            .into(),
                    );
                }
            }
            Auth::Subscription => {
                if !self.personal_use {
                    return Err(
                        "auth = \"subscription\" needs personal_use = true: a subscription is for \
                         individual use, so say that only your own pull requests use it (the \
                         default, auth = \"api_key\", has no such limit)"
                            .into(),
                    );
                }
                if self
                    .subscription_authors
                    .iter()
                    .all(|a| a.trim().is_empty())
                {
                    return Err(
                        "auth = \"subscription\" needs subscription_authors: the logins whose \
                         pull requests may use it"
                            .into(),
                    );
                }
                if self.api_key_file.is_some() {
                    return Err("api_key_file belongs to auth = \"api_key\"".into());
                }
            }
        }
        Ok(())
    }

    /// Whether the model may work on a pull request by `author`.
    pub fn permits(&self, author: &str) -> bool {
        match self.auth {
            Auth::ApiKey => true,
            Auth::Subscription => {
                let author = author.trim();
                !author.is_empty()
                    && self
                        .subscription_authors
                        .iter()
                        .any(|a| a.trim().eq_ignore_ascii_case(author))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::File;

    fn model(toml: &str) -> Result<ModelSection, String> {
        File::parse(&format!("[model]\n{toml}")).map(|f| f.model.expect("a model section"))
    }

    #[test]
    fn an_api_key_is_the_default_and_serves_every_author() {
        let m = model("").unwrap();
        assert_eq!(m.auth, Auth::ApiKey);
        assert!(m.permits("anyone") && m.permits(""));
        assert!(File::parse("").unwrap().model.is_none());
    }

    #[test]
    fn a_subscription_must_say_it_is_personal_and_name_its_authors() {
        let e = model("auth = \"subscription\"\n").unwrap_err();
        assert!(e.contains("personal_use"), "{e}");
        let e = model("auth = \"subscription\"\npersonal_use = true\n").unwrap_err();
        assert!(e.contains("subscription_authors"), "{e}");
        let e =
            model("auth = \"subscription\"\npersonal_use = true\nsubscription_authors = [\" \"]\n")
                .unwrap_err();
        assert!(e.contains("subscription_authors"), "{e}");
        assert!(
            model("auth = \"subscription\"\npersonal_use = true\nsubscription_authors = [\"me\"]\napi_key_file = \"k\"\n")
                .unwrap_err()
                .contains("api_key_file")
        );
    }

    #[test]
    fn a_subscription_serves_only_the_listed_authors_without_case() {
        let m = model(
            "auth = \"subscription\"\npersonal_use = true\nsubscription_authors = [\"Me\"]\n",
        )
        .unwrap();
        assert!(m.permits("me") && m.permits(" ME "));
        assert!(!m.permits("someone-else") && !m.permits(""));
    }

    #[test]
    fn a_limit_across_repositories_needs_a_store_file_and_is_never_zero() {
        let m = model("repairs_per_day = 20\nstore_file = \"/var/lib/lw/store.tsv\"\n").unwrap();
        assert_eq!(m.repairs_per_day, Some(20));
        assert_eq!(m.store_file.as_deref(), Some("/var/lib/lw/store.tsv"));
        let e = model("repairs_per_day = 20\n").unwrap_err();
        assert!(e.contains("store_file"), "{e}");
        let e = model("repairs_per_day = 0\nstore_file = \"/s\"\n").unwrap_err();
        assert!(e.contains("repairs_per_day = 0"), "{e}");
        assert!(model("store_file = \" \"\n").unwrap_err().contains("empty"));
        assert!(
            model("store_file = \"/s\"\n").is_ok(),
            "a store alone records usage"
        );
        assert_eq!(model("").unwrap().repairs_per_day, None);
    }

    #[test]
    fn subscription_settings_with_an_api_key_are_a_mistake() {
        assert!(model("personal_use = true\n").is_err());
        assert!(model("subscription_authors = [\"me\"]\n").is_err());
        assert!(model("api_key_file = \"/k\"\n").is_ok());
        assert!(model("auth = \"password\"\n").is_err());
    }
}
