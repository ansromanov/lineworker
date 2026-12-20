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
    /// The tokens model repairs may spend within 24 hours across every repository, read from the
    /// repair log; unset: no such limit. One run can overshoot: its spend is known when it returns.
    pub tokens_per_day: Option<u64>,
    /// The same for the cost the model reports (list-price dollars); unset: no such limit.
    pub cost_usd_per_day: Option<Usd>,
    /// With a subscription: no model run starts when the five-hour window is at or above this
    /// share of its limit (0 < x <= 1), so the owner's own sessions keep room; unset: no such
    /// guard. See [`crate::model_share`].
    pub subscription_max_share_5h: Option<Share>,
    /// The same for the weekly window.
    pub subscription_max_share_week: Option<Share>,
    /// The file of the state store ([`crate::store::FileStore`]); the daily limits need it.
    pub store_file: Option<String>,
}

/// An amount of dollars as whole millionths, so that the section stays comparable (`Eq`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usd(pub u64);

impl<'de> Deserialize<'de> for Usd {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Usd, D::Error> {
        let v = f64::deserialize(d)?;
        if v.is_finite() && v > 0.0 {
            Ok(Usd((v * 1e6).round() as u64))
        } else {
            Err(serde::de::Error::custom(
                "cost_usd_per_day must be above 0; remove it to turn the limit off",
            ))
        }
    }
}

/// A share of a limit, 0 < x <= 1, as whole millionths so that the section stays comparable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Share(pub u32);

impl<'de> Deserialize<'de> for Share {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Share, D::Error> {
        let v = f64::deserialize(d)?;
        if v.is_finite() && v > 0.0 && v <= 1.0 {
            Ok(Share((v * 1e6).round().max(1.0) as u32))
        } else {
            Err(serde::de::Error::custom(
                "a subscription share is above 0 and at most 1; remove it to turn the guard off",
            ))
        }
    }
}

impl ModelSection {
    /// The mistakes a configuration can have, checked at start.
    pub fn check(&self) -> Result<(), String> {
        if self.repairs_per_day == Some(0) {
            return Err("repairs_per_day = 0; remove it to turn the limit off".into());
        }
        if self.tokens_per_day == Some(0) {
            return Err("tokens_per_day = 0; remove it to turn the limit off".into());
        }
        if self
            .store_file
            .as_deref()
            .is_some_and(|f| f.trim().is_empty())
        {
            return Err("store_file is empty".into());
        }
        let daily = self.repairs_per_day.is_some()
            || self.tokens_per_day.is_some()
            || self.cost_usd_per_day.is_some();
        if daily && self.store_file.is_none() {
            return Err(
                "repairs_per_day, tokens_per_day and cost_usd_per_day need store_file: a daily \
                 limit must survive a restart"
                    .into(),
            );
        }
        match self.auth {
            Auth::ApiKey => {
                if self.personal_use
                    || !self.subscription_authors.is_empty()
                    || self.token_file.is_some()
                    || self.subscription_max_share_5h.is_some()
                    || self.subscription_max_share_week.is_some()
                {
                    return Err("personal_use, subscription_authors, token_file and the \
                         subscription_max_share_* keys belong to auth = \"subscription\""
                        .into());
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

    /// The shares of the subscription's windows that must stay free.
    pub fn shares(&self) -> (Option<Share>, Option<Share>) {
        (
            self.subscription_max_share_5h,
            self.subscription_max_share_week,
        )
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
    fn the_token_and_cost_limits_need_a_store_file_and_are_never_zero() {
        let m = model("tokens_per_day = 500000\ncost_usd_per_day = 2.5\nstore_file = \"/s\"\n")
            .unwrap();
        assert_eq!(
            (m.tokens_per_day, m.cost_usd_per_day),
            (Some(500_000), Some(Usd(2_500_000)))
        );
        assert_eq!(
            model("cost_usd_per_day = 3\nstore_file = \"/s\"\n")
                .unwrap()
                .cost_usd_per_day,
            Some(Usd(3_000_000))
        );
        for bad in ["tokens_per_day = 5\n", "cost_usd_per_day = 1.0\n"] {
            assert!(model(bad).unwrap_err().contains("store_file"), "{bad}");
        }
        let e = model("tokens_per_day = 0\nstore_file = \"/s\"\n").unwrap_err();
        assert!(e.contains("tokens_per_day = 0"), "{e}");
        for bad in ["0", "-1.5"] {
            let e = model(&format!("cost_usd_per_day = {bad}\nstore_file = \"/s\"\n")).unwrap_err();
            assert!(e.contains("cost_usd_per_day"), "{e}");
        }
        let none = model("").unwrap();
        assert_eq!((none.tokens_per_day, none.cost_usd_per_day), (None, None));
    }

    #[test]
    fn the_shares_are_above_zero_and_at_most_one_and_belong_to_a_subscription() {
        let sub = "auth = \"subscription\"\npersonal_use = true\nsubscription_authors = [\"me\"]\n";
        let m = model(&format!(
            "{sub}subscription_max_share_5h = 0.8\nsubscription_max_share_week = 1\n"
        ))
        .unwrap();
        assert_eq!(m.shares(), (Some(Share(800_000)), Some(Share(1_000_000))));
        assert_eq!(model(sub).unwrap().shares(), (None, None));
        for bad in ["0", "1.01", "-0.5"] {
            let e = model(&format!("{sub}subscription_max_share_5h = {bad}\n")).unwrap_err();
            assert!(e.contains("share"), "{bad}: {e}");
        }
        for key in ["subscription_max_share_5h", "subscription_max_share_week"] {
            let e = model(&format!("{key} = 0.5\n")).unwrap_err();
            assert!(e.contains("subscription_max_share_"), "{e}");
        }
    }

    #[test]
    fn subscription_settings_with_an_api_key_are_a_mistake() {
        assert!(model("personal_use = true\n").is_err());
        assert!(model("subscription_authors = [\"me\"]\n").is_err());
        assert!(model("api_key_file = \"/k\"\n").is_ok());
        assert!(model("auth = \"password\"\n").is_err());
    }
}
