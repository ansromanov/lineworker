use crate::mainline::{MainCommit, MergedPull};
use crate::model::Time;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Disabled,
    Green,
    RerunInfrastructure,
    NoCause,
    Notify { pull: u64 },
    WaitForFix,
    WaitForQuietWindow,
    ProposeRepair { pull: u64 },
}

pub struct Facts<'a> {
    pub enabled: bool,
    pub conclusion: Option<&'a str>,
    pub head_sha: &'a str,
    pub red_since: Time,
    pub commits: &'a [MainCommit],
    pub merged_pulls: &'a [MergedPull],
    pub infrastructure_failure: bool,
    pub infra_rerun_done: bool,
    pub fix_pull_open: bool,
    pub proposal_branch_missing: bool,
    pub notified_head: Option<&'a str>,
    pub notice_at: Option<Time>,
    pub now: Time,
    pub wait_secs: Time,
}

pub fn decide(facts: &Facts<'_>) -> Action {
    if !facts.enabled {
        return Action::Disabled;
    }
    if facts.conclusion != Some("failure") {
        return Action::Green;
    }
    let Some(cause) = crate::mainline::likely_cause(
        facts.head_sha,
        facts.red_since,
        None,
        facts.commits,
        facts.merged_pulls,
    ) else {
        return Action::NoCause;
    };
    if facts.infrastructure_failure && !facts.infra_rerun_done {
        return Action::RerunInfrastructure;
    }
    if facts.notified_head != Some(facts.head_sha) {
        return Action::Notify { pull: cause.number };
    }
    if facts.fix_pull_open {
        return Action::WaitForFix;
    }
    if !facts.proposal_branch_missing {
        return Action::WaitForFix;
    }
    if facts
        .now
        .saturating_sub(facts.notice_at.unwrap_or(facts.red_since))
        < facts.wait_secs
    {
        return Action::WaitForQuietWindow;
    }
    Action::ProposeRepair { pull: cause.number }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mainline::MergedPull;

    #[test]
    fn main_red_waits_for_one_infra_rerun_before_branch_notice() {
        let merged = [MergedPull {
            number: 7,
            merge_commit: "head".into(),
            head_branch: "fix/7".into(),
            merged_at: 10,
        }];
        let base = Facts {
            enabled: true,
            conclusion: Some("failure"),
            head_sha: "head",
            red_since: 10,
            commits: &[],
            merged_pulls: &merged,
            infrastructure_failure: true,
            infra_rerun_done: false,
            fix_pull_open: false,
            proposal_branch_missing: true,
            notified_head: None,
            notice_at: None,
            now: 100,
            wait_secs: 50,
        };
        assert_eq!(decide(&base), Action::RerunInfrastructure);
        let rerun = Facts {
            infra_rerun_done: true,
            ..base
        };
        assert_eq!(decide(&rerun), Action::Notify { pull: 7 });
    }

    #[test]
    fn proposal_waits_for_notice_grace_and_no_open_fix_pull() {
        let merged = [MergedPull {
            number: 7,
            merge_commit: "head".into(),
            head_branch: "fix/7".into(),
            merged_at: 10,
        }];
        let base = Facts {
            enabled: true,
            conclusion: Some("failure"),
            head_sha: "head",
            red_since: 10,
            commits: &[],
            merged_pulls: &merged,
            infrastructure_failure: false,
            infra_rerun_done: false,
            fix_pull_open: false,
            proposal_branch_missing: true,
            notified_head: Some("head"),
            notice_at: Some(100),
            now: 149,
            wait_secs: 50,
        };
        assert_eq!(decide(&base), Action::WaitForQuietWindow);
        let waited = Facts { now: 150, ..base };
        assert_eq!(decide(&waited), Action::ProposeRepair { pull: 7 });
        let fix_open = Facts {
            fix_pull_open: true,
            ..waited
        };
        assert_eq!(decide(&fix_open), Action::WaitForFix);
        let branch_already_exists = Facts {
            proposal_branch_missing: false,
            ..waited
        };
        assert_eq!(decide(&branch_already_exists), Action::WaitForFix);
    }

    #[test]
    fn infrastructure_is_not_rerun_without_an_identified_merged_pull() {
        let facts = Facts {
            enabled: true,
            conclusion: Some("failure"),
            head_sha: "head",
            red_since: 10,
            commits: &[],
            merged_pulls: &[],
            infrastructure_failure: true,
            infra_rerun_done: false,
            fix_pull_open: false,
            proposal_branch_missing: true,
            notified_head: None,
            notice_at: None,
            now: 100,
            wait_secs: 50,
        };
        assert_eq!(decide(&facts), Action::NoCause);
    }
}
