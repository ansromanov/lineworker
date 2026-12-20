//! Durable once-per-head state for model repair proposals.

use crate::model::Time;
use crate::repair::Task;
use crate::store::Store;

pub fn key(task: &Task, repo: &str) -> Option<String> {
    task.proposal
        .then(|| format!("main_red_proposal:{repo}:{}", task.head))
}

pub fn already_attempted(key: Option<&str>, now: Time, store: &dyn Store) -> Result<bool, String> {
    key.map(|key| store.used(key, now.saturating_sub(24 * 3600)))
        .unwrap_or(Ok(0))
        .map(|uses| uses > 0)
}

pub fn record(key: Option<&str>, at: Time, store: &dyn Store) -> Result<(), String> {
    key.map(|key| store.record(key, at)).unwrap_or(Ok(()))
}
