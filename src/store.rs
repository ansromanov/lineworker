//! State that pull request comments cannot hold: counters (budgets) and usage across runs.
//! See docs/adr/0001-planner-executor-state.md.
//!
//! The no-model actions consult no budget, so a run only records what it did; the first
//! feature that needs a limit (model repairs) reads it back. [`MemoryStore`] lives for one
//! process; a store that survives runs (a file, a Kubernetes Lease) is a later step.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::Mutex;

use crate::model::Time;

pub trait Store {
    /// Records one use of `key` at `at`.
    fn record(&self, key: &str, at: Time);
    /// How many uses of `key` were recorded at or after `since`.
    fn used(&self, key: &str, since: Time) -> usize;
}

/// A store that remembers nothing: the default while no budget exists.
pub struct NoStore;

impl Store for NoStore {
    fn record(&self, _key: &str, _at: Time) {}
    fn used(&self, _key: &str, _since: Time) -> usize {
        0
    }
}

/// A store in memory, for tests and for one process.
#[derive(Default)]
pub struct MemoryStore(RefCell<Vec<(String, Time)>>);

impl Store for MemoryStore {
    fn record(&self, key: &str, at: Time) {
        self.0.borrow_mut().push((key.to_string(), at));
    }
    fn used(&self, key: &str, since: Time) -> usize {
        self.0
            .borrow()
            .iter()
            .filter(|(k, at)| k == key && *at >= since)
            .count()
    }
}

/// Problems already reported, so that one is said once: a label the configuration lacks is
/// reported the first time, not on every pass (see [`crate::act::execute`]).
#[derive(Default)]
pub struct Reported(Mutex<BTreeSet<String>>);

impl Reported {
    pub const fn new() -> Reported {
        Reported(Mutex::new(BTreeSet::new()))
    }

    /// Whether `problem` is reported here for the first time; it is remembered.
    pub fn first(&self, problem: &str) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(problem.to_string())
    }
}

static REPORTED: Reported = Reported::new();

/// The problems this process reported.
pub fn reported() -> &'static Reported {
    &REPORTED
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_are_counted_per_key_from_a_time_on() {
        let s = MemoryStore::default();
        s.record("a", 10);
        s.record("a", 20);
        s.record("b", 20);
        assert_eq!(s.used("a", 0), 2);
        assert_eq!(s.used("a", 15), 1);
        assert_eq!(s.used("c", 0), 0);
        NoStore.record("a", 1);
        assert_eq!(NoStore.used("a", 0), 0);
    }

    #[test]
    fn a_problem_is_reported_the_first_time_only() {
        let r = Reported::new();
        assert!(r.first("acme/shop: no label"));
        assert!(!r.first("acme/shop: no label"));
        assert!(r.first("acme/other: no label"));
    }
}
