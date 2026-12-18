//! Whether lineworker may start a repair with a model now, given who else may be working on the
//! pull request: **ask, then claim, then repair** (this module is the first step; the claim and
//! the re-read of the head are the executor's, see `docs/design.md`).
//!
//! The decision is a pure function of the pull request (its records and the author's session
//! the notifier knows), the time and the configuration. Nothing here is a constant of the
//! behaviour: every duration is a configuration key (`repair_ask_secs`, `repair_offer_secs`,
//! `repair_idle_secs`, per repository over a global default) and the policy is
//! `repair_coordination`.

use serde::Deserialize;

use crate::classify::Class;
use crate::model::{OfferWent, PullRequest, Time};

/// The default time a told session has to answer before the repair may start.
pub const DEFAULT_ASK_SECS: Time = 900;
/// The default time an offer to the project's developers stays open before the repair starts.
pub const DEFAULT_OFFER_SECS: Time = 900;
/// The default time a pull request must be idle (no push, comment or review) when nobody can be
/// asked: hours, not minutes.
pub const DEFAULT_IDLE_SECS: Time = 4 * 3600;
/// The longest any of the durations may be: a week.
pub const MAX_SECS: Time = 7 * 24 * 3600;

/// `repair_coordination`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// No coordination beyond today's: repair as soon as the pull request is quiet and no
    /// session works on its branch.
    #[default]
    Off,
    /// Ask a session that works on the branch, offer to the project's developers otherwise, and
    /// repair only when nobody takes it; when nobody can be asked, the idle rule.
    Ask,
    /// Never ask: repair only a pull request idle for `repair_idle_secs`.
    IdleOnly,
}

/// The keys as written, in the file's top level (the default) or in a `[[repository]]` (its
/// override); an unset key takes the level below.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keys {
    pub mode: Option<Mode>,
    pub ask_secs: Option<Time>,
    pub offer_secs: Option<Time>,
    pub idle_secs: Option<Time>,
}

/// The coordination of one repository, with the defaults filled in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Coordination {
    pub mode: Mode,
    pub ask_secs: Time,
    pub offer_secs: Time,
    pub idle_secs: Time,
}

impl Default for Coordination {
    fn default() -> Coordination {
        Keys::default().over(&Keys::default())
    }
}

impl Keys {
    /// These keys over `base` (the global default) over the built-in defaults.
    pub fn over(&self, base: &Keys) -> Coordination {
        Coordination {
            mode: self.mode.or(base.mode).unwrap_or_default(),
            ask_secs: self.ask_secs.or(base.ask_secs).unwrap_or(DEFAULT_ASK_SECS),
            offer_secs: self
                .offer_secs
                .or(base.offer_secs)
                .unwrap_or(DEFAULT_OFFER_SECS),
            idle_secs: self
                .idle_secs
                .or(base.idle_secs)
                .unwrap_or(DEFAULT_IDLE_SECS),
        }
    }

    /// An error naming `repo` (the file for the top level) when a duration is negative or above
    /// [`MAX_SECS`]; zero is allowed (no wait).
    pub fn check(&self, repo: &str) -> Result<(), String> {
        for (key, v) in [
            ("repair_ask_secs", self.ask_secs),
            ("repair_offer_secs", self.offer_secs),
            ("repair_idle_secs", self.idle_secs),
        ] {
            if v.is_some_and(|s| !(0..=MAX_SECS).contains(&s)) {
                return Err(format!("{key} of {repo} is from 0 to {MAX_SECS} (a week)"));
            }
        }
        Ok(())
    }
}

/// Why a repair waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Waiting {
    /// A session was told and has `repair_ask_secs` to answer.
    Asked,
    /// The offer to the developers has `repair_offer_secs` to be taken.
    Offered,
    /// Nobody can be asked: the pull request must be idle for `repair_idle_secs`.
    Idle,
}

/// What the coordination allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    /// Start the repair (claim first).
    Repair,
    /// A session works on the branch: no repair, however long it takes.
    Live,
    /// Not yet; look again at `until`.
    Wait { until: Time, why: Waiting },
    /// Offer the pull request to the project's developers now (the repair waits `until`).
    Offer { until: Time },
}

/// The latest sign of life on `pr`: its head's push, a comment of its author, a review thread.
pub fn idle_since(pr: &PullRequest) -> Time {
    let threads = pr.review_threads.iter().filter_map(|t| t.created_at);
    [pr.head_pushed_at]
        .into_iter()
        .chain(pr.last_author_comment_at)
        .chain(threads)
        .max()
        .unwrap_or(pr.head_pushed_at)
}

/// Whether a repair of `class` of `pr` may start at `now`. `offers` says whether the notifier
/// can offer a pull request to the developers (chappe configured with an offer time); without
/// it, and when the notifier could not be read, the idle rule alone applies.
pub fn coordinate(
    pr: &PullRequest,
    class: Class,
    c: &Coordination,
    offers: bool,
    now: Time,
) -> Gate {
    let idle = || {
        let until = idle_since(pr) + c.idle_secs;
        if now >= until {
            Gate::Repair
        } else {
            Gate::Wait {
                until,
                why: Waiting::Idle,
            }
        }
    };
    // The notice about this head, not an older one.
    let told = pr
        .history
        .notified_author_at
        .filter(|at| *at >= pr.head_pushed_at);
    let asked = |at: Time| (now < at + c.ask_secs).then_some(at + c.ask_secs);
    if pr.author_session.is_some() {
        return match (c.mode, told.and_then(asked)) {
            (Mode::Ask, Some(until)) => Gate::Wait {
                until,
                why: Waiting::Asked,
            },
            _ => Gate::Live,
        };
    }
    match c.mode {
        Mode::Off => Gate::Repair,
        Mode::IdleOnly => idle(),
        Mode::Ask => {
            if let Some(at) = told {
                return match asked(at) {
                    Some(until) => Gate::Wait {
                        until,
                        why: Waiting::Asked,
                    },
                    None => Gate::Repair,
                };
            }
            if !offers {
                return idle();
            }
            let mine: Vec<_> = pr
                .history
                .offered
                .iter()
                .filter(|o| o.head == pr.head && o.class == class.slug())
                .collect();
            let Some(first) = mine.iter().map(|o| o.at).min() else {
                return Gate::Offer {
                    until: now + c.offer_secs,
                };
            };
            if mine.iter().any(|o| o.went == OfferWent::Owner) {
                // chappe had no developer to give it to.
                Gate::Repair
            } else if mine.iter().any(|o| o.went == OfferWent::Nobody) {
                idle()
            } else if now < first + c.offer_secs {
                Gate::Wait {
                    until: first + c.offer_secs,
                    why: Waiting::Offered,
                }
            } else {
                Gate::Repair
            }
        }
    }
}

impl crate::config::File {
    /// The top level's keys, the default of every repository.
    fn coordination_keys(&self) -> Keys {
        Keys {
            mode: self.repair_coordination,
            ask_secs: self.repair_ask_secs,
            offer_secs: self.repair_offer_secs,
            idle_secs: self.repair_idle_secs,
        }
    }

    /// The coordination of a model repair of `repo`: its entry's keys over the file's.
    pub fn coordination_for(&self, repo: &str) -> Coordination {
        let own = self.repository(repo).map_or_else(Keys::default, |r| Keys {
            mode: r.repair_coordination,
            ask_secs: r.repair_ask_secs,
            offer_secs: r.repair_offer_secs,
            idle_secs: r.repair_idle_secs,
        });
        own.over(&self.coordination_keys())
    }

    /// Refuses a duration out of range, in the file or in a repository's entry.
    pub(crate) fn check_coordination(&self) -> Result<(), String> {
        self.coordination_keys().check("the file")?;
        for r in &self.repositories {
            Keys {
                mode: None,
                ask_secs: r.repair_ask_secs,
                offer_secs: r.repair_offer_secs,
                idle_secs: r.repair_idle_secs,
            }
            .check(&format!("{:?}", r.name))?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "repair_coord_test.rs"]
mod tests;
