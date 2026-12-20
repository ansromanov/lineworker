use std::sync::{Mutex, OnceLock};

/// The owner digest interval in seconds. Unset uses one hour.
pub fn period(configured: Option<i64>) -> i64 {
    configured.unwrap_or(3_600)
}

/// One pull request that reached the owner stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub repo: String,
    pub number: u64,
    pub class: String,
    pub session: String,
    pub repair: String,
    pub link: String,
}

/// Keep one current owner-stage entry per repository and pull request.
pub fn dedupe(entries: impl IntoIterator<Item = Entry>) -> Vec<Entry> {
    let mut unique = std::collections::BTreeMap::new();
    for entry in entries {
        unique.insert((entry.repo.clone(), entry.number), entry);
    }
    unique.into_values().collect()
}

/// Assemble a plain-text owner digest.
pub fn render(entries: impl IntoIterator<Item = Entry>) -> String {
    let entries = dedupe(entries);
    let mut text = String::from("lineworker owner digest");
    for entry in entries {
        text.push_str(&format!(
            "\n{}#{} ({}): {}; {} — {}",
            entry.repo, entry.number, entry.class, entry.session, entry.repair, entry.link
        ));
    }
    text
}

/// Whether `every` seconds have elapsed since the last successful digest.
pub fn due(every: i64, last: i64, now: i64) -> bool {
    now.saturating_sub(last) >= every
}

/// Entries waiting for the next successful owner digest. This queue lives for this process.
#[derive(Default)]
pub struct Pending {
    entries: Vec<Entry>,
}

impl Pending {
    pub fn record(&mut self, entry: Entry) {
        self.entries = dedupe(self.entries.drain(..).chain([entry]));
    }

    pub fn snapshot(&self) -> Vec<Entry> {
        self.entries.clone()
    }

    pub fn acknowledge(&mut self, sent: &[Entry]) {
        self.entries.retain(|entry| !sent.contains(entry));
    }
}

fn global() -> &'static Mutex<Pending> {
    static PENDING: OnceLock<Mutex<Pending>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(Pending::default()))
}

/// Add an owner-stage pull request to the process-local queue.
pub fn record(entry: Entry) {
    global()
        .lock()
        .expect("owner digest queue poisoned")
        .record(entry);
}

/// Entries to send. Keep them queued until the transport confirms delivery.
pub fn snapshot() -> Vec<Entry> {
    global()
        .lock()
        .expect("owner digest queue poisoned")
        .snapshot()
}

/// Remove entries after the transport confirms delivery.
pub fn acknowledge(entries: &[Entry]) {
    global()
        .lock()
        .expect("owner digest queue poisoned")
        .acknowledge(entries);
}

#[cfg(test)]
mod tests {
    use super::{Entry, Pending, due, period, render};

    fn entry(repo: &str, number: u64, class: &str, why: &str, link: &str) -> Entry {
        Entry {
            repo: repo.into(),
            number,
            class: class.into(),
            session: "branch session wait expired".into(),
            repair: why.into(),
            link: link.into(),
        }
    }

    #[test]
    fn digest_lists_every_owner_stage_pull_and_deduplicates_repeated_entries() {
        let first = entry("acme/api", 17, "red", "repair failed", "https://example/17");
        let second = entry(
            "acme/web",
            23,
            "conflict",
            "repair unavailable",
            "https://example/23",
        );

        let text = render([first.clone(), first, second]);

        assert!(text.contains(
            "acme/api#17 (red): branch session wait expired; repair failed — https://example/17"
        ));
        assert!(text.contains("acme/web#23 (conflict): branch session wait expired; repair unavailable — https://example/23"));
        assert_eq!(text.matches("acme/api#17").count(), 1);
    }

    #[test]
    fn interval_gate_waits_until_one_full_period_and_retries_from_last_success() {
        assert!(!due(3_600, 1_000, 4_599));
        assert!(due(3_600, 1_000, 4_600));
        assert!(!due(3_600, 5_000, 4_999));
    }

    #[test]
    fn digest_interval_defaults_to_an_hour_and_accepts_configuration() {
        assert_eq!(period(None), 3_600);
        assert_eq!(period(Some(7_200)), 7_200);
    }

    #[test]
    fn pending_entries_are_deduped_until_successful_acknowledgement() {
        let first = entry("acme/api", 17, "red", "repair failed", "https://example/17");
        let other = entry(
            "acme/web",
            23,
            "conflict",
            "repair unavailable",
            "https://example/23",
        );
        let mut pending = Pending::default();
        pending.record(first.clone());
        pending.record(first.clone());
        pending.record(other.clone());

        assert_eq!(pending.snapshot(), vec![first.clone(), other.clone()]);
        pending.acknowledge(std::slice::from_ref(&first));
        assert_eq!(pending.snapshot(), vec![other]);
    }
}
