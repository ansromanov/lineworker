//! Finding the repositories to serve: the ones the configuration names, and those a forge's
//! owners have.
//!
//! A `[[forge]]` with `owners` serves every repository of those owners except archived
//! repositories, forks and mirrors (each can be switched on), narrowed by `include` and
//! `exclude` patterns (`*` is any text, compared without case). A `[[repository]]` whose name
//! is a pattern is not a repository but settings for every repository it matches. The decisions
//! are pure: the lists come from a [`Lister`], so tests use a fake.

use crate::config::{File, ForgeSection};
use crate::mainline::glob;

/// A repository as a forge lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// `owner/name`.
    pub name: String,
    pub archived: bool,
    pub fork: bool,
    pub mirror: bool,
}

/// Lists the repositories of an owner; the network stays behind this.
pub trait Lister {
    /// The repositories a GitHub App is installed on.
    fn installed(&self) -> Result<Vec<Found>, String> {
        Err("this forge has no installations".into())
    }
    fn repositories(&self, owner: &str) -> Result<Vec<Found>, String>;
}

/// Gives the lister of a forge section.
pub type ListerFor<'a> = &'a dyn Fn(&ForgeSection) -> Result<Box<dyn Lister>, String>;

/// A repository to serve and the forge it lives on (the name of a `[[forge]]`, or `github` or
/// `gitea`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub name: String,
    pub forge: String,
}

/// Whether `pattern` matches `name`, without case.
fn matches(pattern: &str, name: &str) -> bool {
    glob(&pattern.trim().to_lowercase(), &name.to_lowercase())
}

/// The names of the repositories of `found` that `section` serves.
pub fn select(found: &[Found], section: &ForgeSection) -> Vec<String> {
    found
        .iter()
        .filter(|f| {
            (section.include_archived || !f.archived)
                && (section.include_forks || !f.fork)
                && (section.include_mirrors || !f.mirror)
                && (section.include.is_empty()
                    || section.include.iter().any(|p| matches(p, &f.name)))
                && !section.exclude.iter().any(|p| matches(p, &f.name))
        })
        .map(|f| f.name.clone())
        .collect()
}

/// Adds the repositories `names` of forge `forge` that `out` does not have yet.
fn add(out: &mut Vec<Target>, names: Vec<String>, forge: &str) {
    for name in names {
        if !out.iter().any(|t| t.name.eq_ignore_ascii_case(&name)) {
            out.push(Target {
                name,
                forge: forge.to_string(),
            });
        }
    }
}

/// What to serve: the repositories the file names (those whose name is not a pattern), then
/// those the forges' owners have, each once. `lister` gives the lister of a forge section; a
/// failure to list an owner is returned with the others' repositories still served.
pub fn targets(file: &File, lister: ListerFor) -> (Vec<Target>, Vec<String>) {
    let mut out: Vec<Target> = file
        .repositories
        .iter()
        .filter(|r| !r.name.contains('*'))
        .map(|r| Target {
            name: r.name.trim().to_string(),
            forge: r.forge.clone(),
        })
        .collect();
    let mut errors = Vec::new();
    for section in file
        .forges
        .iter()
        .filter(|s| !s.owners.is_empty() || s.discover.is_some())
    {
        let lister = match lister(section) {
            Ok(l) => l,
            Err(e) => {
                errors.push(format!("forge {}: {e}", section.name));
                continue;
            }
        };
        if section.discover.is_some() {
            match lister.installed() {
                Ok(found) => add(&mut out, select(&found, section), &section.name),
                Err(e) => errors.push(format!("forge {}: installations: {e}", section.name)),
            }
        }
        for owner in &section.owners {
            match lister.repositories(owner.trim()) {
                Ok(found) => add(&mut out, select(&found, section), &section.name),
                Err(e) => errors.push(format!("forge {}: owner {owner}: {e}", section.name)),
            }
        }
    }
    (out, errors)
}

#[cfg(test)]
#[path = "discover_test.rs"]
mod tests;
