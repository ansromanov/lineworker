use std::sync::{Mutex, OnceLock};

/// The owner digest interval in seconds. Unset uses `default`: one hour for a webhook, and
/// chappe's own limit of one digest per 20 hours for chappe.
pub fn period(configured: Option<i64>, default: i64) -> i64 {
    configured.unwrap_or(default)
}

/// How often the owner digest goes out: never unless `[owner_digest] enabled`, then by the
/// notifier's `digest_secs` (chappe, or the webhook).
pub fn every(file: &crate::config::File) -> Option<i64> {
    if file.owner_digest.as_ref()?.enabled != Some(true) {
        return None;
    }
    match (&file.chappe, &file.webhook) {
        (Some(c), _) => Some(period(c.digest_secs, CHAPPE_PERIOD)),
        (_, Some(w)) => Some(period(w.digest_secs, 3_600)),
        _ => None,
    }
}

/// The default digest interval for chappe: it takes one digest per bot per 20 hours.
pub const CHAPPE_PERIOD: i64 = 72_000;

/// Whether a digest error is chappe's once-per-20-hours limit; the retry then waits a period.
pub fn rate_limited(error: &str) -> bool {
    error.contains("HTTP 429")
}

/// The leading entries whose rendered digest fits in `limit` characters (at least one, so a
/// single long entry cannot block the queue). The rest stay pending for the next digest.
pub fn fit(entries: Vec<Entry>, limit: usize) -> Vec<Entry> {
    let entries = dedupe(entries);
    let mut take = 1.min(entries.len());
    while take < entries.len() && render(entries[..=take].to_vec()).chars().count() <= limit {
        take += 1;
    }
    entries.into_iter().take(take).collect()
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

/// The digest text within `limit` characters. An entry that alone is too long keeps its
/// `repo#number` and link and has the middle cut with an ellipsis, so it is always sent.
pub fn render_within(entries: &[Entry], limit: usize) -> String {
    let text = render(entries.iter().cloned());
    if text.chars().count() <= limit || entries.len() != 1 {
        return text;
    }
    let e = &entries[0];
    let head = format!(
        "lineworker owner digest\n{}#{} ({}): ",
        e.repo, e.number, e.class
    );
    let tail = format!(" — {}", e.link);
    let room = limit.saturating_sub(head.chars().count() + tail.chars().count());
    let body = crate::chappe::shorten(&format!("{}; {}", e.session, e.repair), room);
    format!("{head}{body}{tail}")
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
    use super::{
        CHAPPE_PERIOD, Entry, Pending, due, fit, period, rate_limited, render, render_within,
    };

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
    fn digest_interval_takes_the_default_and_accepts_configuration() {
        assert_eq!(period(None, 3_600), 3_600);
        assert_eq!(period(None, CHAPPE_PERIOD), 72_000);
        assert_eq!(period(Some(7_200), CHAPPE_PERIOD), 7_200);
    }

    #[test]
    fn a_chappe_429_is_a_rate_limit() {
        assert!(rate_limited(
            "chappe digest: chappe: POST /v1/messages: HTTP 429 budget: one digest per 20 h"
        ));
        assert!(!rate_limited("chappe digest: HTTP 500"));
    }

    #[test]
    fn fit_keeps_the_entries_that_fit_and_leaves_the_rest_pending() {
        let long = |n| entry("acme/api", n, "red", &"x".repeat(150), "https://example/1");
        let all = vec![long(1), long(2), long(3), long(4)];
        let sent = fit(all.clone(), 500);
        assert!(sent.len() < all.len() && !sent.is_empty());
        assert!(render(sent.clone()).chars().count() <= 500);
        let mut pending = Pending::default();
        for e in all {
            pending.record(e);
        }
        pending.acknowledge(&sent);
        assert!(!pending.snapshot().is_empty());
        let huge = entry("a/b", 9, "red", &"y".repeat(900), "https://example/9");
        assert_eq!(fit(vec![huge.clone()], 500), vec![huge]);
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

    #[test]
    fn a_single_oversize_entry_is_sent_truncated_and_keeps_its_name_and_link() {
        let huge = entry("a/b", 9, "red", &"y".repeat(900), "https://example/9");
        let sent = fit(vec![huge.clone()], 500);
        let text = render_within(&sent, 500);
        assert!(text.chars().count() <= 500, "{}", text.chars().count());
        assert!(text.contains("a/b#9") && text.ends_with("— https://example/9"));
        assert!(text.contains('…'));
        let mut pending = Pending::default();
        pending.record(huge);
        pending.acknowledge(&sent);
        assert!(pending.snapshot().is_empty());
        let fits = vec![entry("a/b", 1, "red", "short", "https://example/1")];
        assert_eq!(render_within(&fits, 500), render(fits.clone()));
    }
}
