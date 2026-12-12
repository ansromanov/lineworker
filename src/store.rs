//! State that pull request comments cannot hold: counters (budgets) and usage across runs.
//! See docs/adr/0001-planner-executor-state.md.
//!
//! The no-model actions consult no budget, so a run only records what it did; the limit of
//! model repairs across every repository (`[model] repairs_per_day`) reads it back.
//! [`MemoryStore`] lives for one process; [`FileStore`] survives runs and restarts.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::model::Time;

const DAY: Time = 24 * 3600;

pub trait Store {
    /// Records one use of `key` at `at`.
    fn record(&self, key: &str, at: Time) -> Result<(), String>;
    /// How many uses of `key` were recorded at or after `since`; an error when the store
    /// cannot be read, so that a limit fails closed.
    fn used(&self, key: &str, since: Time) -> Result<usize, String>;
}

/// A store that remembers nothing: the default while no budget exists.
pub struct NoStore;

impl Store for NoStore {
    fn record(&self, _key: &str, _at: Time) -> Result<(), String> {
        Ok(())
    }
    fn used(&self, _key: &str, _since: Time) -> Result<usize, String> {
        Ok(0)
    }
}

/// A store in memory, for tests and for one process.
#[derive(Default)]
pub struct MemoryStore(RefCell<Vec<(String, Time)>>);

impl Store for MemoryStore {
    fn record(&self, key: &str, at: Time) -> Result<(), String> {
        self.0.borrow_mut().push((key.to_string(), at));
        Ok(())
    }
    fn used(&self, key: &str, since: Time) -> Result<usize, String> {
        Ok(count(&self.0.borrow(), key, since))
    }
}

fn count(uses: &[(String, Time)], key: &str, since: Time) -> usize {
    uses.iter()
        .filter(|(k, at)| k == key && *at >= since)
        .count()
}

/// A store in a file (`[model] store_file`): one `key<TAB>time` line per use. Every record
/// rewrites the file through a temporary one beside it (mode 0600, synced, then renamed), and
/// keeps only the uses of the last 24 hours, so the file stays small. A missing file is an
/// empty store; a line that cannot be read (a torn or edited one) is left out; a file that
/// cannot be read at all is an error, so a limit fails closed. One process per file: two
/// lineworkers writing it at once can lose a use.
pub struct FileStore {
    path: PathBuf,
}

impl FileStore {
    pub fn new(path: &str) -> FileStore {
        FileStore { path: path.into() }
    }

    fn load(&self) -> Result<Vec<(String, Time)>, String> {
        let bytes = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => {
                return Err(format!(
                    "cannot read the store {}: {e}",
                    self.path.display()
                ));
            }
        };
        Ok(String::from_utf8_lossy(&bytes)
            .lines()
            .filter_map(|l| {
                let (k, t) = l.split_once('\t')?;
                Some((k.to_string(), t.trim().parse().ok()?))
            })
            .filter(|(k, _): &(String, Time)| !k.is_empty())
            .collect())
    }
}

impl Store for FileStore {
    fn record(&self, key: &str, at: Time) -> Result<(), String> {
        if key.is_empty() || key.contains(['\t', '\n', '\r']) {
            return Err(format!(
                "a store key may not hold a tab or a newline: {key:?}"
            ));
        }
        let mut uses = self.load()?;
        uses.retain(|(_, t)| at - *t < DAY);
        uses.push((key.to_string(), at));
        let text: String = uses.iter().map(|(k, t)| format!("{k}\t{t}\n")).collect();
        let tmp = self.path.with_extension("tmp");
        let fail = |e: std::io::Error| format!("cannot write the store {}: {e}", tmp.display());
        write_private(&tmp, text.as_bytes()).map_err(fail)?;
        std::fs::rename(&tmp, &self.path)
            .map_err(|e| format!("cannot write the store {}: {e}", self.path.display()))
    }
    fn used(&self, key: &str, since: Time) -> Result<usize, String> {
        Ok(count(&self.load()?, key, since))
    }
}

/// Writes `bytes` to `path`, readable by its owner only, and syncs it to the disk.
fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    file.write_all(bytes)?;
    file.sync_all()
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
#[path = "store_test.rs"]
mod file_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_are_counted_per_key_from_a_time_on() {
        let s = MemoryStore::default();
        s.record("a", 10).unwrap();
        s.record("a", 20).unwrap();
        s.record("b", 20).unwrap();
        assert_eq!(s.used("a", 0), Ok(2));
        assert_eq!(s.used("a", 15), Ok(1));
        assert_eq!(s.used("c", 0), Ok(0));
        NoStore.record("a", 1).unwrap();
        assert_eq!(NoStore.used("a", 0), Ok(0));
    }

    #[test]
    fn a_problem_is_reported_the_first_time_only() {
        let r = Reported::new();
        assert!(r.first("acme/shop: no label"));
        assert!(!r.first("acme/shop: no label"));
        assert!(r.first("acme/other: no label"));
    }
}
