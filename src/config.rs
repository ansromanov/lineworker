//! The configuration file (TOML), given with `--config FILE`. Without one every repository
//! gets the defaults.
//!
//! ```toml
//! [[repository]]
//! name = "acme/deploy"
//! # Direct pushes to the default branch that are not bypass merges: accounts, commit author
//! # names or e-mail addresses, and patterns of the whole subject (`*` is any text).
//! direct_push_authors = ["fluxcdbot"]
//! direct_push_subjects = ["chore(*): update image to *"]
//! ```

use serde::Deserialize;

use crate::decide::Config;
use crate::mainline::DirectPushRules;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct File {
    #[serde(default, rename = "repository")]
    pub repositories: Vec<Repository>,
}

/// What one repository changes from the defaults.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Repository {
    /// `owner/name`, compared without case.
    pub name: String,
    #[serde(default)]
    pub direct_push_authors: Vec<String>,
    #[serde(default)]
    pub direct_push_subjects: Vec<String>,
}

impl File {
    pub fn parse(text: &str) -> Result<File, String> {
        let file: File = toml::from_str(text).map_err(|e| format!("the configuration: {e}"))?;
        for (i, r) in file.repositories.iter().enumerate() {
            if file.repositories[..i]
                .iter()
                .any(|o| o.name.trim().eq_ignore_ascii_case(r.name.trim()))
            {
                return Err(format!("the configuration names {:?} twice", r.name));
            }
            let blank = |v: &Vec<String>| v.iter().any(|p| p.trim().is_empty());
            if blank(&r.direct_push_authors) || blank(&r.direct_push_subjects) {
                return Err(format!(
                    "the configuration of {:?} has an empty author or subject",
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

    fn repository(&self, repo: &str) -> Option<&Repository> {
        self.repositories
            .iter()
            .find(|r| r.name.trim().eq_ignore_ascii_case(repo))
    }

    /// The configuration of one repository: the defaults with what the file says about it.
    pub fn for_repository(&self, repo: &str) -> Config {
        let mut config = Config::default();
        if let Some(r) = self.repository(repo) {
            config.direct_pushes = DirectPushRules {
                authors: r.direct_push_authors.clone(),
                subjects: r.direct_push_subjects.clone(),
            };
        }
        config
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn a_misspelt_key_is_an_error_not_a_silent_default() {
        let err = File::parse("[[repository]]\nname = \"a/b\"\ndirect_push_author = [\"x\"]\n")
            .unwrap_err();
        assert!(err.contains("direct_push_author"), "{err}");
        assert!(File::parse("[[repository]]\n").is_err());
        let twice = "[[repository]]\nname = \"a/b\"\n[[repository]]\nname = \"A/B \"\n";
        assert!(File::parse(twice).unwrap_err().contains("twice"));
        let blank = "[[repository]]\nname = \"a/b\"\ndirect_push_authors = [\"\"]\n";
        assert!(File::parse(blank).unwrap_err().contains("empty"));
    }
}
